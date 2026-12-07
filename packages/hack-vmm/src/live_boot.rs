//! Live `hack-vmm` microVM rootfs staging, worker execution, and end-to-end
//! `hack-vm-protocol` v2 readiness/EROFS probe orchestration.
//!
//! # Architecture
//!
//! Because `krun_start_enter(ctx_id)` takes over the calling process until the
//! guest exits, [`LiveBootRunner`] spawns the current `hack-vmm` executable in
//! `--internal-vmm-worker` mode under a dedicated [`ChildGuard`] RAII handle:
//!
//! 1. The worker loads `libkrun` via [`DlopenKrunApi`] and validates boot
//!    readiness before touching any socket path, then acquires exclusive
//!    [`UnixSocketClaim`] locks to reject live listeners and remove only
//!    confirmed-stale Unix sockets, applies [`UmaskGuard`], configures an
//!    RAII-guarded [`crate::config::KrunContext`] with [`VmmLauncher`],
//!    optionally attaches a console log file, and calls `krun_start_enter`.
//! 2. The parent prepends `libkrun`'s parent directory to `DYLD_LIBRARY_PATH`
//!    (macOS) or `LD_LIBRARY_PATH` (Linux) so sibling libkrunfw is
//!    discovered automatically without hardcoding host library paths.
//! 3. Because `libkrun` binds and accepts connections on the bridged host Unix
//!    socket *before* Linux finishes booting and before PID 1 `hack-vm-agent`
//!    listens on `AF_VSOCK` port 5000, the parent retries both
//!    `UnixStream::connect` and `Session::negotiate` + `Request::Facts` in a
//!    tight bounded loop while watching for early worker exit.
//! 4. Once ready, [`probe_session`] exercises `CAP_MEMORY` (`MemoryStats`),
//!    optional `CAP_BOOTSTRAP` (`MountDisk` + `--read-file` verification for an
//!    attached EROFS `virtio-blk` image), and graceful `CAP_POWER` (`Shutdown`).
//!
//! Host unit tests exercise rootfs staging, RAII child reaping, and full
//! `probe_session` roundtrips against an in-process `hack-vm-agent` over local
//! Unix sockets without ever spawning a hypervisor.

use crate::{
    VmmError,
    config::{UmaskGuard, VmConfig, VmmLauncher, VsockBridge, evaluate_boot_readiness},
    control_client::probe_unix_socket_live,
    krun::{DlopenKrunApi, KrunApi},
};
use hack_vm_protocol::{
    CAP_BOOTSTRAP, CAP_CONTAINER, CAP_MEMORY, CAP_POWER, CAP_SOCKETS, ContainerSummary,
    Error as ProtoError, Handle, Request, Response, Stream,
    client::{ContainerExecSpec, ContainerRunSpec, ContainerStartSpec, GuestClient, Session},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    env,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream},
    os::fd::AsFd,
    os::unix::{
        fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Default timeout waiting for a newly spawned microVM to complete `Hello` + `Facts`.
pub const DEFAULT_BOOT_TIMEOUT: Duration = Duration::from_secs(15);
/// Default grace period waiting for a microVM worker to exit after `Shutdown`.
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// Default polling cadence while waiting for vsock readiness or short guest commands.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(5);
/// Default guest virtio-blk device path for the first attached EROFS disk.
pub const DEFAULT_EROFS_DEVICE: &str = "/dev/vda";
/// Default filesystem type for EROFS block verification.
pub const DEFAULT_EROFS_FSTYPE: &str = "erofs";
/// Default working directory inside a container executed via `run-container`.
pub const DEFAULT_CONTAINER_WORKDIR: &str = "/";
/// Default maximum output bytes captured per stream for `ContainerRun`.
pub const DEFAULT_CONTAINER_MAX_OUTPUT_BYTES: u32 = 32_768;
/// Default guest agent control-plane vsock port preferred when selecting the control bridge.
pub const DEFAULT_CONTROL_VSOCK_PORT: u32 = 5000;
/// Default `AF_VSOCK` port used by `bench-stack` for host-to-guest HTTP forwarding.
pub const DEFAULT_STACK_VSOCK_PORT: u32 = 8080;
/// Default guest loopback TCP port served by the `bench-stack` web container.
pub const DEFAULT_STACK_GUEST_PORT: u16 = 8080;
/// Default number of HTTP requests measured by `bench-stack`.
pub const DEFAULT_STACK_HTTP_REQUESTS: u32 = 20;
/// Default number of `ContainerExec` probes measured by `bench-stack`.
pub const DEFAULT_STACK_EXEC_PROBES: u32 = 10;
/// Expected health-check response body returned by the default `bench-stack` web container.
pub const DEFAULT_STACK_WEB_BODY: &str = "ok-hack-vmm-51\n";

/// Maximum `hack-vm-agent` binary size accepted when staging a minimal rootfs (64 MiB).
const MAX_STAGE_AGENT_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum `VmConfig` JSON size read by the worker (1 MiB).
const MAX_WORKER_CONFIG_BYTES: u64 = 1024 * 1024;
/// Maximum diagnostic stderr bytes retained from the VMM worker process.
const MAX_WORKER_STDERR_BYTES: usize = 16 * 1024;
/// Maximum preview characters included in [`ErofsVerifyReport::preview`].
const MAX_PREVIEW_CHARS: usize = 256;
/// Maximum bytes read from an optional `libkrun` control socket `STATUS` probe.
const MAX_CONTROL_STATUS_BYTES: usize = 512;
/// Maximum bytes read when copying `hack-vm-agent` into a staged rootfs.
const STAGE_DIRECTORIES: &[&str] = &[
    "proc", "sys", "dev", "run", "tmp", "mnt", "etc", "storage", "sbin",
];

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Summary returned by [`stage_minimal_rootfs`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageRootfsReport {
    /// Host path to the staged minimal guest rootfs directory.
    pub root_dir: PathBuf,
    /// Host path to the staged PID 1 executable (`<root_dir>/init`).
    pub init_path: PathBuf,
    /// Byte size of the staged `hack-vm-agent` binary.
    pub agent_bytes: u64,
    /// True when the staged binary starts with the ELF magic header (`\x7fELF`).
    pub is_elf: bool,
    /// True when an owner token file was written into the staged rootfs.
    pub has_owner_token: bool,
    /// Guest top-level directories created inside `root_dir`.
    pub directories: Vec<String>,
}

/// Stage a minimal virtiofs root directory containing static `hack-vm-agent` at `/init`
/// plus required Linux mount-point directories (`/proc`, `/sys`, `/dev`, `/run`, `/tmp`,
/// `/mnt`, `/etc`, `/storage`, `/sbin`).
///
/// The agent binary is written via a sibling temporary file and atomically renamed into
/// place with `0o755` permissions so concurrent observers never see a half-written `/init`.
pub fn stage_minimal_rootfs(
    agent_path: &Path,
    out_dir: &Path,
    owner_token: Option<&str>,
) -> Result<StageRootfsReport, VmmError> {
    let meta = fs::metadata(agent_path).map_err(|source| VmmError::Io {
        context: "stat agent binary for rootfs staging",
        source,
    })?;
    if !meta.is_file() {
        return Err(VmmError::invalid_input(
            "agent",
            "agent path must point to a regular file",
        ));
    }
    let agent_len = meta.len();
    if agent_len == 0 || agent_len > MAX_STAGE_AGENT_BYTES {
        return Err(VmmError::invalid_input(
            "agent",
            format!(
                "agent binary size {agent_len} must be between 1 and {MAX_STAGE_AGENT_BYTES} bytes"
            ),
        ));
    }

    if let Some(token) = owner_token
        && (token.trim().is_empty() || token.len() > 256 || token.contains('\0'))
    {
        return Err(VmmError::invalid_input(
            "owner_token",
            "owner token must be 1..=256 non-empty bytes without NUL",
        ));
    }

    fs::create_dir_all(out_dir).map_err(|source| VmmError::Io {
        context: "creating staged rootfs directory",
        source,
    })?;

    let mut created_dirs = Vec::with_capacity(STAGE_DIRECTORIES.len());
    for &dir in STAGE_DIRECTORIES {
        let target = out_dir.join(dir);
        fs::create_dir_all(&target).map_err(|source| VmmError::Io {
            context: "creating staged rootfs mountpoint directory",
            source,
        })?;
        let mode = if dir == "tmp" { 0o1777 } else { 0o755 };
        fs::set_permissions(&target, fs::Permissions::from_mode(mode)).map_err(|source| {
            VmmError::Io {
                context: "setting staged rootfs directory permissions",
                source,
            }
        })?;
        created_dirs.push(format!("/{dir}"));
    }

    let mut src = File::open(agent_path).map_err(|source| VmmError::Io {
        context: "opening agent binary for rootfs staging",
        source,
    })?;
    let mut magic = [0u8; 4];
    let magic_read = src.read(&mut magic).map_err(|source| VmmError::Io {
        context: "reading agent binary header",
        source,
    })?;
    let is_elf = magic_read == 4 && magic == [0x7f, b'E', b'L', b'F'];

    let init_path = out_dir.join("init");
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = out_dir.join(format!(".init.tmp.{}.{seq}", std::process::id()));
    let copy_result = (|| -> Result<u64, VmmError> {
        let mut dst = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o755)
            .open(&tmp_path)
            .map_err(|source| VmmError::Io {
                context: "creating temporary staged /init file",
                source,
            })?;
        dst.write_all(&magic[..magic_read])
            .map_err(|source| VmmError::Io {
                context: "writing staged /init header",
                source,
            })?;
        let mut limited = src.take(MAX_STAGE_AGENT_BYTES.saturating_sub(magic_read as u64));
        let copied = io::copy(&mut limited, &mut dst).map_err(|source| VmmError::Io {
            context: "copying agent binary into staged /init",
            source,
        })?;
        dst.sync_all().map_err(|source| VmmError::Io {
            context: "syncing staged /init",
            source,
        })?;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755)).map_err(|source| {
            VmmError::Io {
                context: "setting staged /init permissions",
                source,
            }
        })?;
        fs::rename(&tmp_path, &init_path).map_err(|source| VmmError::Io {
            context: "atomically installing staged /init",
            source,
        })?;
        Ok(copied.saturating_add(magic_read as u64))
    })();
    if copy_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    let written_bytes = copy_result?;

    if let Some(token) = owner_token {
        write_atomic_secret_file(
            &out_dir.join(crate::initramfs::INITRAMFS_OWNER_TOKEN_ENTRY),
            token,
        )?;
    }

    Ok(StageRootfsReport {
        root_dir: out_dir.to_path_buf(),
        init_path,
        agent_bytes: written_bytes,
        is_elf,
        has_owner_token: owner_token.is_some(),
        directories: created_dirs,
    })
}

fn write_atomic_secret_file(target: &Path, content: &str) -> Result<(), VmmError> {
    let Some(parent) = target.parent() else {
        return Err(VmmError::invalid_input(
            "owner_token",
            "secret target path has no parent directory",
        ));
    };
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".owner.tmp.{}.{seq}", std::process::id()));
    let res = (|| -> Result<(), VmmError> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|source| VmmError::Io {
                context: "creating temporary owner token file",
                source,
            })?;
        file.write_all(content.as_bytes())
            .map_err(|source| VmmError::Io {
                context: "writing owner token file",
                source,
            })?;
        file.sync_all().map_err(|source| VmmError::Io {
            context: "syncing owner token file",
            source,
        })?;
        fs::rename(&tmp, target).map_err(|source| VmmError::Io {
            context: "installing owner token file",
            source,
        })?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

/// RAII exclusive ownership claim for a host Unix domain socket pathname.
///
/// Holds a non-blocking exclusive advisory `flock(2)` on a sibling `<socket>.lock`
/// file (opened with `O_NOFOLLOW` and mode `0o600`) for the lifetime of the worker.
/// The lock file is intentionally NOT unlinked on drop to avoid the POSIX
/// `flock` unlink race where a concurrent process locks a newly created inode.
#[derive(Debug)]
pub struct UnixSocketClaim {
    lock_file: File,
    socket_path: PathBuf,
    lock_path: PathBuf,
    recorded: bool,
}

impl UnixSocketClaim {
    /// Return the claimed Unix socket pathname.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Return the sibling advisory lockfile pathname.
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    /// Bind this ownership lockfile to the exact Unix socket instance currently
    /// present at [`Self::socket_path`] (`dev`, `ino`, `uid`, `ctime`, `ctime_nsec`),
    /// ONLY after proving via kernel-authenticated peer credentials on a live
    /// connection to that exact pathname (`LOCAL_PEERPID` on macOS, `SO_PEERCRED`
    /// on Linux) that the listening socket currently bound to that vnode belongs
    /// to THIS process (and that the pathname's inode identity did not change
    /// across the verification).
    ///
    /// Returns `Ok(true)` once this process's bound socket identity has been
    /// persisted, or `Ok(false)` if this process does not own the socket instance
    /// currently bound at [`Self::socket_path`] (including when an older local FD
    /// was unlinked and another process bound a replacement at the same pathname).
    pub fn record_bound_socket(&mut self) -> Result<bool, VmmError> {
        use std::os::unix::fs::MetadataExt as _;

        if self.recorded {
            return Ok(true);
        }
        let meta_before = match fs::symlink_metadata(&self.socket_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(source) => {
                return Err(VmmError::Io {
                    context: "inspecting bound Unix socket for ownership recording",
                    source,
                });
            }
        };
        if !meta_before.file_type().is_socket() {
            return Err(VmmError::invalid_input(
                "socket_path",
                format!(
                    "cannot record ownership for non-socket path '{}'",
                    self.socket_path.display()
                ),
            ));
        }
        // SAFETY: `geteuid` is always safe and side-effect free.
        let current_uid = unsafe { libc::geteuid() };
        if meta_before.uid() != current_uid {
            return Ok(false);
        }
        let record_before = SocketOwnershipRecord::from_metadata(&meta_before);

        // Connect to the exact pathname and verify via kernel peer credentials
        // that the listener bound to that vnode is THIS process. Hold the probe
        // socket open while re-checking `symlink_metadata` so any concurrent
        // unlink+rebind across the probe is rejected.
        let Some(_verified_probe) = connect_and_verify_peer_is_self(&self.socket_path) else {
            return Ok(false);
        };
        let meta_after = match fs::symlink_metadata(&self.socket_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(source) => {
                return Err(VmmError::Io {
                    context: "re-verifying bound Unix socket identity after peer-credential check",
                    source,
                });
            }
        };
        if !meta_after.file_type().is_socket()
            || SocketOwnershipRecord::from_metadata(&meta_after) != record_before
        {
            return Ok(false);
        }

        write_lock_ownership_record(&mut self.lock_file, record_before)?;
        self.recorded = true;
        Ok(true)
    }
}

#[cfg(target_os = "macos")]
fn connected_unix_peer_is_self(fd: std::os::fd::RawFd) -> bool {
    let mut peer_pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: `fd` is a connected AF_UNIX socket owned by the caller; `peer_pid`
    // is valid output storage for `LOCAL_PEERPID`.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut peer_pid as *mut libc::pid_t).cast(),
            &mut len,
        )
    };
    // SAFETY: `getpid` is always safe.
    let self_pid = unsafe { libc::getpid() };
    rc == 0 && len as usize == std::mem::size_of::<libc::pid_t>() && peer_pid == self_pid
}

#[cfg(target_os = "linux")]
fn connected_unix_peer_is_self(fd: std::os::fd::RawFd) -> bool {
    // SAFETY: Zeroed `ucred` is valid output storage for `SO_PEERCRED`.
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `fd` is a connected AF_UNIX socket owned by the caller.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    // SAFETY: `getpid` and `geteuid` are always safe.
    let self_pid = unsafe { libc::getpid() };
    let self_uid = unsafe { libc::geteuid() };
    rc == 0
        && len as usize == std::mem::size_of::<libc::ucred>()
        && cred.pid == self_pid
        && cred.uid == self_uid
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn connected_unix_peer_is_self(_fd: std::os::fd::RawFd) -> bool {
    false
}

fn connect_and_verify_peer_is_self(target: &Path) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::{FromRawFd, OwnedFd};

    let path_bytes = target.as_os_str().as_encoded_bytes();
    // SAFETY: Zeroed `sockaddr_un` is valid before populating fields.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if path_bytes.is_empty() || path_bytes.contains(&0) || path_bytes.len() >= addr.sun_path.len() {
        return None;
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (idx, &b) in path_bytes.iter().enumerate() {
        addr.sun_path[idx] = b as libc::c_char;
    }
    let addr_len = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + path_bytes.len() + 1)
        as libc::socklen_t;

    // SAFETY: Creating a fresh AF_UNIX stream socket and wrapping it immediately
    // in `OwnedFd` guarantees no descriptor leak on any return path.
    let raw_fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if raw_fd < 0 {
        return None;
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let fd_flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
    if fd_flags < 0
        || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) } < 0
    {
        return None;
    }
    let fl_flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if fl_flags < 0
        || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, fl_flags | libc::O_NONBLOCK) } < 0
    {
        return None;
    }

    // Non-blocking connect resolves the exact current pathname vnode in the kernel.
    // Any failure (including `ECONNREFUSED`/`EAGAIN` on a saturated listener or
    // `EINPROGRESS`) fails closed without recording ownership.
    let rc = unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
            addr_len,
        )
    };
    if rc != 0 {
        return None;
    }
    if !connected_unix_peer_is_self(fd.as_raw_fd()) {
        return None;
    }
    Some(fd)
}

fn socket_lock_path(path: &Path) -> Result<PathBuf, VmmError> {
    let file_name = path.file_name().ok_or_else(|| {
        VmmError::invalid_input(
            "socket_path",
            format!(
                "Unix socket path '{}' must include a file name",
                path.display()
            ),
        )
    })?;
    let mut lock_name = OsString::from(".");
    lock_name.push(file_name);
    lock_name.push(".lock");
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Ok(parent.join(lock_name))
}

fn acquire_nonblocking_flock(file: &File, socket_path: &Path) -> Result<(), VmmError> {
    loop {
        // SAFETY: `file` is a valid open file descriptor owned by the caller.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(code) if code == libc::EINTR => continue,
            Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN => {
                return Err(VmmError::invalid_input(
                    "socket_path",
                    format!(
                        "Unix socket '{}' is currently claimed by another live worker",
                        socket_path.display()
                    ),
                ));
            }
            _ => {
                return Err(VmmError::Io {
                    context: "acquiring exclusive advisory lock for Unix socket",
                    source: err,
                });
            }
        }
    }
}

const SOCKET_LOCK_OWNERSHIP_PREFIX: &str = "hack-vmm-socket-lock-v2";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SocketOwnershipRecord {
    dev: u64,
    ino: u64,
    uid: u32,
    ctime: i64,
    ctime_nsec: i64,
}

impl SocketOwnershipRecord {
    fn from_metadata(meta: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            uid: meta.uid(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        }
    }

    fn encode(self) -> String {
        format!(
            "{SOCKET_LOCK_OWNERSHIP_PREFIX} dev={} ino={} uid={} ctime={} ctime_nsec={}\n",
            self.dev, self.ino, self.uid, self.ctime, self.ctime_nsec
        )
    }

    fn parse(text: &str) -> Option<Self> {
        let line = text.lines().next()?.trim();
        let mut parts = line.split_ascii_whitespace();
        if parts.next()? != SOCKET_LOCK_OWNERSHIP_PREFIX {
            return None;
        }
        let dev = parts.next()?.strip_prefix("dev=")?.parse::<u64>().ok()?;
        let ino = parts.next()?.strip_prefix("ino=")?.parse::<u64>().ok()?;
        let uid = parts.next()?.strip_prefix("uid=")?.parse::<u32>().ok()?;
        let ctime = parts.next()?.strip_prefix("ctime=")?.parse::<i64>().ok()?;
        let ctime_nsec = parts
            .next()?
            .strip_prefix("ctime_nsec=")?
            .parse::<i64>()
            .ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            dev,
            ino,
            uid,
            ctime,
            ctime_nsec,
        })
    }
}

fn read_lock_ownership_record(file: &mut File) -> Result<Option<SocketOwnershipRecord>, VmmError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|source| VmmError::Io {
            context: "seeking Unix socket ownership lockfile",
            source,
        })?;
    let mut buf = [0u8; 256];
    let n = file.read(&mut buf).map_err(|source| VmmError::Io {
        context: "reading Unix socket ownership lockfile",
        source,
    })?;
    let Ok(text) = std::str::from_utf8(&buf[..n]) else {
        return Ok(None);
    };
    Ok(SocketOwnershipRecord::parse(text))
}

fn clear_lock_ownership_record(file: &mut File) -> Result<(), VmmError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|source| VmmError::Io {
            context: "seeking Unix socket ownership lockfile for clear",
            source,
        })?;
    file.set_len(0).map_err(|source| VmmError::Io {
        context: "truncating Unix socket ownership lockfile",
        source,
    })?;
    file.flush().map_err(|source| VmmError::Io {
        context: "flushing cleared Unix socket ownership lockfile",
        source,
    })?;
    Ok(())
}

fn write_lock_ownership_record(
    file: &mut File,
    record: SocketOwnershipRecord,
) -> Result<(), VmmError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|source| VmmError::Io {
            context: "seeking Unix socket ownership lockfile for write",
            source,
        })?;
    file.set_len(0).map_err(|source| VmmError::Io {
        context: "truncating Unix socket ownership lockfile",
        source,
    })?;
    file.write_all(record.encode().as_bytes())
        .map_err(|source| VmmError::Io {
            context: "writing Unix socket ownership record",
            source,
        })?;
    file.flush().map_err(|source| VmmError::Io {
        context: "flushing Unix socket ownership record",
        source,
    })?;
    Ok(())
}

/// Exclusively claim ownership of `path`'s Unix socket namespace, verify that
/// any existing socket at `path` matches the exact socket instance identity
/// (`dev`, `ino`, `uid`, `ctime`, `ctime_nsec`) previously recorded by `hack-vmm`
/// in its sibling lockfile and has no live listener, and unlink only that
/// confirmed-stale instance while holding the lock.
///
/// Refuses to touch non-socket paths, paths already claimed by another live
/// worker, sockets with an active listener, or any pre-existing/replacement
/// socket whose instance identity was not recorded by `hack-vmm` (which on
/// macOS/XNU may return `ECONNREFUSED` even when live with a full accept queue).
pub fn claim_unix_socket(path: &Path) -> Result<UnixSocketClaim, VmmError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| VmmError::Io {
            context: "creating parent directory for Unix socket",
            source,
        })?;
    }

    let lock_path = socket_lock_path(path)?;
    let mut lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
        .map_err(|source| VmmError::Io {
            context: "opening Unix socket ownership lockfile",
            source,
        })?;

    acquire_nonblocking_flock(&lock_file, path)?;
    let recorded_identity = read_lock_ownership_record(&mut lock_file)?;

    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() {
                return Err(VmmError::invalid_input(
                    "socket_path",
                    format!(
                        "refusing to remove non-socket path '{}' before starting VMM",
                        path.display()
                    ),
                ));
            }
            let current_identity = SocketOwnershipRecord::from_metadata(&meta);
            if recorded_identity != Some(current_identity) {
                return Err(VmmError::invalid_input(
                    "socket_path",
                    format!(
                        "refusing to remove existing Unix socket '{}' without matching hack-vmm socket instance ownership proof",
                        path.display()
                    ),
                ));
            }
            match probe_unix_socket_live(path) {
                Ok(true) => {
                    return Err(VmmError::invalid_input(
                        "socket_path",
                        format!(
                            "refusing to remove active Unix socket '{}' with a live listener",
                            path.display()
                        ),
                    ));
                }
                Ok(false) => {
                    if let Err(source) = fs::remove_file(path)
                        && source.kind() != io::ErrorKind::NotFound
                    {
                        return Err(VmmError::Io {
                            context: "removing stale Unix socket",
                            source,
                        });
                    }
                    clear_lock_ownership_record(&mut lock_file)?;
                }
                Err(source) => {
                    return Err(VmmError::Io {
                        context: "probing Unix socket liveness before cleanup",
                        source,
                    });
                }
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            // Clear any stale ownership record from a previous socket instance before
            // a new socket is bound so an aborted launch never leaves a dangling proof.
            if recorded_identity.is_some() {
                clear_lock_ownership_record(&mut lock_file)?;
            }
        }
        Err(source) => {
            return Err(VmmError::Io {
                context: "inspecting Unix socket path",
                source,
            });
        }
    }

    Ok(UnixSocketClaim {
        lock_file,
        socket_path: path.to_path_buf(),
        lock_path,
        recorded: false,
    })
}

/// Remove a stale `hack-vmm`-owned Unix domain socket file if present after
/// acquiring its exclusive ownership lock, verifying prior ownership proof,
/// and confirming no live listener is bound.
///
/// Refuses non-socket paths, unowned pre-existing sockets, locked namespaces,
/// and sockets with active listeners.
pub fn remove_stale_unix_socket(path: &Path) -> Result<(), VmmError> {
    let _claim = claim_unix_socket(path)?;
    Ok(())
}

fn claim_worker_sockets(cfg: &VmConfig) -> Result<Vec<UnixSocketClaim>, VmmError> {
    let mut paths = BTreeSet::new();
    for bridge in &cfg.vsock_bridges {
        if bridge.listen && !paths.insert(bridge.host_socket_path.clone()) {
            return Err(VmmError::invalid_input(
                "socket_path",
                format!(
                    "duplicate listening Unix socket path '{}'",
                    bridge.host_socket_path.display()
                ),
            ));
        }
    }
    if let Some(control_socket) = &cfg.control_socket
        && !paths.insert(control_socket.clone())
    {
        return Err(VmmError::invalid_input(
            "socket_path",
            format!(
                "control socket '{}' collides with a vsock bridge socket path",
                control_socket.display()
            ),
        ));
    }

    let mut claims = Vec::with_capacity(paths.len());
    for path in paths {
        claims.push(claim_unix_socket(&path)?);
    }
    Ok(claims)
}

fn read_bounded_config(config_path: &Path) -> Result<VmConfig, VmmError> {
    let file = File::open(config_path).map_err(|source| VmmError::Io {
        context: "opening worker VmConfig file",
        source,
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_WORKER_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| VmmError::Io {
            context: "reading worker VmConfig file",
            source,
        })?;
    if bytes.len() as u64 > MAX_WORKER_CONFIG_BYTES {
        return Err(VmmError::invalid_input(
            "config",
            format!("config file exceeds {MAX_WORKER_CONFIG_BYTES} bytes"),
        ));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| VmmError::invalid_input("config", "config file must be valid UTF-8"))?;
    let cfg: VmConfig = serde_json::from_str(&text).map_err(|err| VmmError::Json {
        context: "parsing worker VmConfig JSON",
        reason: err.to_string(),
    })?;
    cfg.validate()?;
    Ok(cfg)
}

fn attach_worker_console(api: &dyn KrunApi, ctx_id: u32, log_path: &Path) -> Result<(), VmmError> {
    if let Some(parent) = log_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| VmmError::Io {
            context: "creating console log parent directory",
            source,
        })?;
    }
    let devnull = OpenOptions::new()
        .read(true)
        .open("/dev/null")
        .map_err(|source| VmmError::Io {
            context: "opening /dev/null for guest console input",
            source,
        })?;
    let log_file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(log_path)
        .map_err(|source| VmmError::Io {
            context: "opening guest console log file",
            source,
        })?;
    if api.supports_virtio_console_default() {
        api.add_virtio_console_default(
            ctx_id,
            Some(devnull.as_fd()),
            Some(log_file.as_fd()),
            Some(log_file.as_fd()),
        )?;
    } else if api.supports_serial_console_default() {
        api.add_serial_console_default(ctx_id, Some(devnull.as_fd()), Some(log_file.as_fd()))?;
    }
    Ok(())
}

fn run_configured_worker(
    api: &dyn KrunApi,
    cfg: &VmConfig,
    console_log_override: Option<&Path>,
    socket_claims: Option<&Arc<Mutex<Vec<UnixSocketClaim>>>>,
) -> Result<(), VmmError> {
    // Keep the RAII `KrunContext` guard armed across console setup and
    // `krun_start_enter` so any failure frees `ctx_id` (and releases all
    // retained console descriptors) automatically.
    let ctx = VmmLauncher::new().configure_context(api, cfg)?;

    let effective_console = console_log_override.or(cfg.console_log.as_deref());
    if let Some(log_path) = effective_console {
        attach_worker_console(api, ctx.ctx_id(), log_path)?;
    }

    // Start the process-ownership recorder ONLY once context and console setup
    // succeed (immediately before `krun_start_enter`), and stop it as soon as
    // `krun_start_enter` returns without any post-return recording. Because
    // `record_bound_socket` verifies that THIS process owns a listening AF_UNIX
    // socket bound to `socket_path`, a competing listener bound by another
    // process can never be claimed or recorded.
    let stop_recorder = Arc::new(AtomicBool::new(false));
    let recorder_handle = socket_claims.and_then(|claims| {
        let recorder_claims = Arc::clone(claims);
        let recorder_stop = Arc::clone(&stop_recorder);
        thread::Builder::new()
            .name("hack-vmm-socket-recorder".to_owned())
            .spawn(move || {
                while !recorder_stop.load(Ordering::Acquire) {
                    let mut all_recorded = true;
                    if let Ok(mut guard) = recorder_claims.lock() {
                        for claim in guard.iter_mut() {
                            if !claim.recorded {
                                match claim.record_bound_socket() {
                                    Ok(true) => {}
                                    Ok(false) | Err(_) => all_recorded = false,
                                }
                            }
                        }
                    }
                    if all_recorded {
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            })
            .ok()
    });

    let start_result = api.krun_start_enter(ctx.ctx_id());
    stop_recorder.store(true, Ordering::Release);
    if let Some(handle) = recorder_handle {
        let _ = handle.join();
    }

    if let Err(err) = start_result {
        if let Some(detail) = api.get_last_error() {
            return Err(VmmError::supervisor(
                "krun_start_enter",
                format!("{err}: {detail}"),
            ));
        }
        return Err(err);
    }
    Ok(())
}

/// Execute the dedicated single-VM worker process: load and validate `libkrun`,
/// exclusively claim the worker's Unix socket namespace, configure an
/// RAII-guarded context, optionally bind a guest console log file, and enter
/// `krun_start_enter`.
pub fn run_vmm_worker(
    config_path: &Path,
    libkrun_path: &Path,
    console_log_override: Option<&Path>,
) -> Result<(), VmmError> {
    let cfg = read_bounded_config(config_path)?;
    crate::preflight::check_kvm(Path::new("/dev/kvm"))?;

    // Load and validate `libkrun` BEFORE claiming or cleaning any sockets so a
    // misconfigured or failing launch never touches another worker's paths.
    let api = DlopenKrunApi::load(libkrun_path)?;
    let readiness = evaluate_boot_readiness(&cfg, api.inspect_symbols(), config_path, false)?;
    if !readiness.ready {
        let missing: Vec<String> = readiness
            .features
            .iter()
            .filter(|f| !f.satisfied)
            .map(|f| format!("{} ({})", f.feature, f.symbol))
            .collect();
        return Err(VmmError::invalid_input(
            "libkrun",
            format!(
                "loaded libkrun is missing symbols required by enabled config features: {}",
                missing.join(", ")
            ),
        ));
    }

    // Hold exclusive socket ownership claims across context setup and
    // `krun_start_enter` for the entire lifetime of the worker.
    let socket_claims = Arc::new(Mutex::new(claim_worker_sockets(&cfg)?));
    let _umask = UmaskGuard::apply(cfg.share_umask);
    run_configured_worker(&api, &cfg, console_log_override, Some(&socket_claims))
}

/// Specification for mounting and reading a file from an attached EROFS virtio-blk disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErofsVerifySpec {
    /// Guest block device path (e.g. `"/dev/vda"`).
    pub device: String,
    /// Guest mount point directory (e.g. `"/mnt/erofs"`).
    pub mount_point: String,
    /// Relative path inside the EROFS filesystem to read (e.g. `"hello.txt"`).
    pub rel_path: String,
    /// Filesystem type passed to `Request::MountDisk` (default `"erofs"`).
    pub fstype: String,
}

impl ErofsVerifySpec {
    /// Construct a read-only EROFS verification spec with default device `/dev/vda`.
    pub fn new(mount_point: impl Into<String>, rel_path: impl Into<String>) -> Self {
        Self {
            device: DEFAULT_EROFS_DEVICE.to_owned(),
            mount_point: mount_point.into(),
            rel_path: rel_path.into(),
            fstype: DEFAULT_EROFS_FSTYPE.to_owned(),
        }
    }

    /// Override the guest block device path (e.g. `"/dev/vdb"`).
    pub fn with_device(mut self, device: impl Into<String>) -> Self {
        self.device = device.into();
        self
    }

    /// Compute and validate the absolute guest path `<mount_point>/<rel_path>`.
    pub fn full_guest_path(&self) -> Result<String, VmmError> {
        let mount = self.mount_point.trim();
        if !mount.starts_with('/') || mount == "/" || mount.contains("..") || mount.contains('\0') {
            return Err(VmmError::invalid_input(
                "verify_erofs.mount_point",
                "mount point must be a non-root absolute path without '..' or NUL",
            ));
        }
        let rel = self.rel_path.trim().trim_start_matches('/');
        if rel.is_empty()
            || rel.contains('\0')
            || rel.split('/').any(|seg| seg.is_empty() || seg == "..")
        {
            return Err(VmmError::invalid_input(
                "verify_erofs.rel_path",
                "relative path must be non-empty without '..' segments or NUL",
            ));
        }
        Ok(format!("{}/{rel}", mount.trim_end_matches('/')))
    }
}

/// Options controlling [`LiveBootRunner::run_probe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveBootOptions {
    /// Path to the validated [`VmConfig`] JSON file.
    pub config_path: PathBuf,
    /// Path to `libkrun.dylib` / `libkrun.so`.
    pub libkrun_path: PathBuf,
    /// Maximum wall-clock duration to wait for `Hello` + `Facts` readiness.
    pub timeout: Duration,
    /// Maximum wall-clock duration to wait for worker exit after `Shutdown`.
    pub shutdown_timeout: Duration,
    /// Optional console log override passed to the worker.
    pub console_log: Option<PathBuf>,
    /// Optional EROFS block mount + file read verification.
    pub verify_erofs: Option<ErofsVerifySpec>,
    /// When true, request graceful guest `Shutdown` and reap the worker cleanly.
    pub probe_and_exit: bool,
}

impl LiveBootOptions {
    /// Construct default probe-and-exit options for a config and `libkrun` path.
    pub fn probe_and_exit(
        config_path: impl Into<PathBuf>,
        libkrun_path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            config_path: config_path.into(),
            libkrun_path: libkrun_path.into(),
            timeout: DEFAULT_BOOT_TIMEOUT,
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
            console_log: None,
            verify_erofs: None,
            probe_and_exit: true,
        }
    }
}

/// Serializable summary of `Response::Facts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestFactsSummary {
    pub arch: String,
    pub kernel: String,
    pub agent_version: String,
    pub unix_ms: u64,
    pub boot: String,
    pub incarnation: String,
}

/// Serializable summary of `Response::MemoryStats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryStatsSummary {
    pub total_kib: u64,
    pub available_kib: u64,
    pub free_kib: u64,
    pub buffers_kib: u64,
    pub cached_kib: u64,
    pub reclaimable_kib: u64,
    pub psi_some_avg10_x100: u32,
    pub psi_full_avg10_x100: u32,
}

/// Result of mounting and reading a verification file from an EROFS block device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErofsVerifyReport {
    pub device: String,
    pub mount_point: String,
    pub fstype: String,
    pub guest_path: String,
    pub mount_detail: String,
    pub mount_ms: f64,
    pub read_ms: f64,
    pub exit_code: i32,
    pub bytes_read: usize,
    pub preview: String,
}

/// Structured timing and health report emitted by [`LiveBootRunner::run_probe`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveBootReport {
    pub ready: bool,
    pub config_path: String,
    pub libkrun_path: String,
    pub vsock_socket_path: String,
    pub vsock_port: u32,
    pub protocol_version: u16,
    pub negotiated_capabilities: u64,
    pub connect_attempts: u32,
    pub spawn_to_hello_ms: f64,
    pub spawn_to_ready_ms: f64,
    pub memory_stats_ms: Option<f64>,
    pub total_ms: f64,
    pub shutdown_to_exit_ms: Option<f64>,
    pub worker_exit_code: Option<i32>,
    pub facts: GuestFactsSummary,
    pub memory_stats: Option<MemoryStatsSummary>,
    pub control_socket_status: Option<String>,
    pub erofs_verify: Option<ErofsVerifyReport>,
}

/// Outcome of probing an already-connected `hack-vm-protocol` [`Session`].
#[derive(Debug, Clone, PartialEq)]
pub struct SessionProbeOutcome {
    pub memory_stats: Option<MemoryStatsSummary>,
    pub memory_stats_ms: Option<f64>,
    pub erofs_verify: Option<ErofsVerifyReport>,
    pub shutdown_requested: bool,
}

/// RAII wrapper around a spawned worker [`Child`] guaranteeing the subprocess is
/// reaped (with `SIGTERM` -> `SIGKILL` escalation) if dropped early.
pub struct ChildGuard {
    child: Child,
    reaped: bool,
}

impl ChildGuard {
    /// Wrap a newly spawned [`Child`].
    pub const fn new(child: Child) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    /// Return the OS process identifier of the child.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Non-blocking check for whether the child has already exited.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.reaped {
            return Ok(None);
        }
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.reaped = true;
        }
        Ok(status)
    }

    /// Wait up to `timeout` for normal exit, then escalate to `SIGTERM` and
    /// finally `SIGKILL`, always reaping the OS process.
    pub fn wait_graceful(&mut self, timeout: Duration) -> io::Result<ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait()? {
                self.reaped = true;
                return Ok(status);
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(DEFAULT_POLL_INTERVAL);
        }

        send_sigterm(self.child.id());
        let term_deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if let Some(status) = self.child.try_wait()? {
                self.reaped = true;
                return Ok(status);
            }
            if Instant::now() >= term_deadline {
                break;
            }
            thread::sleep(DEFAULT_POLL_INTERVAL);
        }

        let _ = self.child.kill();
        let status = self.child.wait()?;
        self.reaped = true;
        Ok(status)
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.reaped {
            return;
        }
        if let Ok(Some(_)) = self.child.try_wait() {
            self.reaped = true;
            return;
        }
        send_sigterm(self.child.id());
        let deadline = Instant::now() + Duration::from_millis(200);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                self.reaped = true;
                return;
            }
            thread::sleep(DEFAULT_POLL_INTERVAL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.reaped = true;
    }
}

fn send_sigterm(pid: u32) {
    if let Ok(raw_pid) = i32::try_from(pid)
        && raw_pid > 0
    {
        // SAFETY: `raw_pid` is a strictly positive PID belonging to our still-unreaped
        // child process; `kill(pid, SIGTERM)` is a standard POSIX syscall with no pointer args.
        unsafe {
            let _ = libc::kill(raw_pid, libc::SIGTERM);
        }
    }
}

fn library_path_env_var() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "DYLD_LIBRARY_PATH"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "LD_LIBRARY_PATH"
    }
}

/// Prepend `libkrun_path`'s parent directory to the platform dynamic loader search
/// path so sibling libkrunfw (`libkrunfw.5.dylib` or `libkrunfw.so.5`) is resolved.
pub fn build_library_search_path(
    libkrun_path: &Path,
    existing: Option<&OsString>,
) -> Option<OsString> {
    let parent = libkrun_path.parent()?;
    if parent.as_os_str().is_empty() {
        return existing.cloned();
    }
    let mut joined = OsString::from(parent.as_os_str());
    if let Some(prev) = existing
        && !prev.is_empty()
    {
        joined.push(":");
        joined.push(prev);
    }
    Some(joined)
}

fn duration_ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 1000.0 * 1000.0).round() / 1000.0
}

fn bounded_preview(bytes: &[u8]) -> String {
    let lossy = String::from_utf8_lossy(bytes);
    let trimmed = lossy.trim();
    let mut out = String::new();
    for ch in trimmed.chars().take(MAX_PREVIEW_CHARS) {
        out.push(ch);
    }
    out
}

/// Probe an already-negotiated `hack-vm-protocol` [`Session`] by querying
/// `MemoryStats` (`CAP_MEMORY`), optionally mounting and reading an EROFS disk
/// (`CAP_BOOTSTRAP` + `--read-file`), and optionally requesting graceful `Shutdown`
/// (`CAP_POWER`).
pub fn probe_session(
    session: &mut Session<'_>,
    agent_exec_path: &str,
    verify_erofs: Option<&ErofsVerifySpec>,
    request_shutdown: bool,
) -> Result<SessionProbeOutcome, VmmError> {
    let (memory_stats, memory_stats_ms) = if session.has_capability(CAP_MEMORY) {
        let t0 = Instant::now();
        let stats = session
            .memory_stats()
            .map_err(|source| VmmError::Protocol {
                context: "querying guest MemoryStats",
                source,
            })?;
        let elapsed = duration_ms(t0.elapsed());
        (
            Some(MemoryStatsSummary {
                total_kib: stats.total_kib,
                available_kib: stats.available_kib,
                free_kib: stats.free_kib,
                buffers_kib: stats.buffers_kib,
                cached_kib: stats.cached_kib,
                reclaimable_kib: stats.reclaimable_kib,
                psi_some_avg10_x100: stats.psi_some_avg10_x100,
                psi_full_avg10_x100: stats.psi_full_avg10_x100,
            }),
            Some(elapsed),
        )
    } else {
        (None, None)
    };

    let erofs_verify = if let Some(spec) = verify_erofs {
        if !session.has_capability(CAP_BOOTSTRAP) {
            return Err(VmmError::MissingCapability {
                required: CAP_BOOTSTRAP,
                negotiated: session.capabilities,
            });
        }
        let full_guest_path = spec.full_guest_path()?;
        let mount_t0 = Instant::now();
        let mount_detail = session
            .mount_disk(&spec.device, &spec.mount_point, &spec.fstype, true)
            .map_err(|source| VmmError::Protocol {
                context: "mounting EROFS disk in guest",
                source,
            })?;
        let mount_ms = duration_ms(mount_t0.elapsed());

        let read_t0 = Instant::now();
        let (exit_code, stdout, stderr) = run_guest_command(
            session,
            vec![
                agent_exec_path.to_owned(),
                "--read-file".to_owned(),
                full_guest_path.clone(),
            ],
            Duration::from_secs(5),
        )?;
        let read_ms = duration_ms(read_t0.elapsed());
        if exit_code != 0 {
            let err_preview = bounded_preview(&stderr);
            return Err(VmmError::supervisor(
                "verify_erofs",
                format!(
                    "guest '{}' --read-file '{}' exited with code {exit_code}: {err_preview}",
                    agent_exec_path, full_guest_path
                ),
            ));
        }

        Some(ErofsVerifyReport {
            device: spec.device.clone(),
            mount_point: spec.mount_point.clone(),
            fstype: spec.fstype.clone(),
            guest_path: full_guest_path,
            mount_detail,
            mount_ms,
            read_ms,
            exit_code,
            bytes_read: stdout.len(),
            preview: bounded_preview(&stdout),
        })
    } else {
        None
    };

    let shutdown_requested = if request_shutdown && session.has_capability(CAP_POWER) {
        session
            .shutdown(true)
            .map_err(|source| VmmError::Protocol {
                context: "requesting graceful guest shutdown",
                source,
            })?;
        true
    } else {
        false
    };

    Ok(SessionProbeOutcome {
        memory_stats,
        memory_stats_ms,
        erofs_verify,
        shutdown_requested,
    })
}

fn run_guest_command(
    session: &mut Session<'_>,
    argv: Vec<String>,
    timeout: Duration,
) -> Result<(i32, Vec<u8>, Vec<u8>), VmmError> {
    let handle = Handle {
        boot: session.boot.clone(),
        incarnation: session.incarnation.clone(),
        id: format!("{:032x}", 1u128),
    };
    let deadline = Instant::now() + timeout;
    let mut state = session
        .execute(&Request::Start {
            handle: handle.clone(),
            argv,
            env: Vec::new(),
            cwd: "/".to_owned(),
            stdin: Vec::new(),
        })
        .map_err(|source| VmmError::Protocol {
            context: "starting guest verification command",
            source,
        })?;

    let exit_code = loop {
        match state {
            Response::Running {} | Response::Ack {} => {
                if Instant::now() >= deadline {
                    let _ = session.execute(&Request::Release { handle });
                    return Err(VmmError::supervisor(
                        "run_guest_command",
                        "timed out waiting for guest command completion",
                    ));
                }
                thread::sleep(DEFAULT_POLL_INTERVAL);
                state = session
                    .execute(&Request::Inspect {
                        handle: handle.clone(),
                    })
                    .map_err(|source| VmmError::Protocol {
                        context: "inspecting guest verification command",
                        source,
                    })?;
            }
            Response::Exited { code } => break code,
            Response::Signaled { signal } => {
                let _ = session.execute(&Request::Release { handle });
                return Err(VmmError::supervisor(
                    "run_guest_command",
                    format!("guest command terminated by signal {signal}"),
                ));
            }
            Response::SpawnFailed {} => {
                let _ = session.execute(&Request::Release { handle });
                return Err(VmmError::supervisor(
                    "run_guest_command",
                    "guest command failed to spawn",
                ));
            }
            other => {
                let _ = session.execute(&Request::Release { handle });
                return Err(VmmError::supervisor(
                    "run_guest_command",
                    format!("unexpected Start/Inspect response: {other:?}"),
                ));
            }
        }
    };

    let stdout = collect_stream(session, &handle, Stream::Stdout)?;
    let stderr = collect_stream(session, &handle, Stream::Stderr)?;
    let _ = session.execute(&Request::Release { handle });
    Ok((exit_code, stdout, stderr))
}

fn collect_stream(
    session: &mut Session<'_>,
    handle: &Handle,
    stream: Stream,
) -> Result<Vec<u8>, VmmError> {
    let mut out = Vec::new();
    let mut offset = 0u64;
    const MAX_COLLECT_BYTES: usize = 64 * 1024;
    loop {
        match session
            .execute(&Request::Output {
                handle: handle.clone(),
                stream,
                offset,
            })
            .map_err(|source| VmmError::Protocol {
                context: "reading guest command output",
                source,
            })? {
            Response::Output { bytes, eof, .. } => {
                let remaining = MAX_COLLECT_BYTES.saturating_sub(out.len());
                let take_len = bytes.len().min(remaining);
                out.extend_from_slice(&bytes[..take_len]);
                offset = offset.saturating_add(bytes.len() as u64);
                if eof || bytes.is_empty() || out.len() >= MAX_COLLECT_BYTES {
                    return Ok(out);
                }
            }
            other => {
                return Err(VmmError::supervisor(
                    "collect_stream",
                    format!("unexpected Output response: {other:?}"),
                ));
            }
        }
    }
}

fn probe_control_socket_status(socket_path: &Path) -> Option<String> {
    let mut stream = UnixStream::connect(socket_path).ok()?;
    let timeout = Some(Duration::from_millis(250));
    let _ = stream.set_read_timeout(timeout);
    let _ = stream.set_write_timeout(timeout);
    stream.write_all(b"STATUS\n").ok()?;
    let mut buf = [0u8; MAX_CONTROL_STATUS_BYTES];
    let n = stream.read(&mut buf).ok()?;
    if n == 0 {
        return None;
    }
    let text = String::from_utf8_lossy(&buf[..n]).trim().to_owned();
    if text.is_empty() { None } else { Some(text) }
}

fn spawn_bounded_stderr_drain(
    stderr: Option<std::process::ChildStderr>,
) -> (Arc<Mutex<Vec<u8>>>, Option<JoinHandle<()>>) {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let Some(mut pipe) = stderr else {
        return (buffer, None);
    };
    let shared = Arc::clone(&buffer);
    let handle = thread::spawn(move || {
        let mut chunk = [0u8; 1024];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut locked = shared
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if locked.len() < MAX_WORKER_STDERR_BYTES {
                        let keep = n.min(MAX_WORKER_STDERR_BYTES - locked.len());
                        locked.extend_from_slice(&chunk[..keep]);
                    }
                }
            }
        }
    });
    (buffer, Some(handle))
}

fn read_captured_stderr(buffer: &Arc<Mutex<Vec<u8>>>) -> String {
    let locked = buffer
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    String::from_utf8_lossy(&locked).trim().to_owned()
}

/// Orchestrates spawning a dedicated `--internal-vmm-worker` subprocess, connecting
/// to its bridged vsock Unix socket with retry, executing the v2 probe sequence,
/// and reaping the worker cleanly.
/// On Linux, the spawning thread must outlive the worker: PR_SET_PDEATHSIG
/// follows that thread, not merely the launcher process. Do not launch from
/// a short-lived thread or an expiring spawn_blocking pool thread.
#[derive(Debug, Default, Clone, Copy)]
pub struct LiveBootRunner;

fn select_control_bridge(cfg: &VmConfig) -> Result<&VsockBridge, VmmError> {
    cfg.vsock_bridges
        .iter()
        .find(|bridge| bridge.port == DEFAULT_CONTROL_VSOCK_PORT)
        .or_else(|| cfg.vsock_bridges.first())
        .ok_or_else(|| {
            VmmError::invalid_input(
                "vsock_bridges",
                "at least one vsock bridge is required for live boot control plane",
            )
        })
}

/// Bind a Linux worker's lifetime to the launcher even if the launcher is killed.
/// The post-fork hook uses only async-signal-safe scalar syscalls, performs no
/// heap allocation on either success or error paths, retains no borrowed data,
/// and checks the parent after prctl to close the pre-exec race.
#[cfg(target_os = "linux")]
fn bind_worker_to_parent(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: `getpid(2)` is an async-signal-safe POSIX syscall with no pointer arguments.
    let parent = unsafe { libc::getpid() };
    // SAFETY: The `pre_exec` closure captures only the scalar `parent` PID and
    // invokes only async-signal-safe syscalls (`prctl(PR_SET_PDEATHSIG)` and
    // `getppid`) with scalar arguments, returning only allocation-free raw OS
    // errors (`last_os_error` / `from_raw_os_error`) so it never allocates or
    // takes allocator locks after `fork`.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGKILL as libc::c_ulong,
                0_usize,
                0_usize,
                0_usize,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}

#[cfg(not(target_os = "linux"))]
fn bind_worker_to_parent(_command: &mut Command) {}

fn map_worker_spawn_error(source: io::Error) -> VmmError {
    #[cfg(target_os = "linux")]
    if source.raw_os_error() == Some(libc::ESRCH) {
        return VmmError::Io {
            context: "spawning --internal-vmm-worker subprocess (VMM launcher exited before worker exec)",
            source,
        };
    }
    VmmError::Io {
        context: "spawning --internal-vmm-worker subprocess",
        source,
    }
}

impl LiveBootRunner {
    /// Construct a new [`LiveBootRunner`].
    pub const fn new() -> Self {
        Self
    }

    /// Spawn a live microVM worker, wait for `Hello` + `Facts`, run optional
    /// `MemoryStats` and EROFS disk verification, and cleanly power down when
    /// `options.probe_and_exit` is set.
    pub fn run_probe(&self, options: &LiveBootOptions) -> Result<LiveBootReport, VmmError> {
        let cfg = read_bounded_config(&options.config_path)?;
        let bridge = select_control_bridge(&cfg)?;
        if let Some(erofs) = &options.verify_erofs {
            let _ = erofs.full_guest_path()?;
        }

        let exe = env::current_exe().map_err(|source| VmmError::Io {
            context: "resolving current hack-vmm executable",
            source,
        })?;

        let mut cmd = Command::new(exe);
        bind_worker_to_parent(&mut cmd);
        cmd.arg("--internal-vmm-worker")
            .arg("--config")
            .arg(&options.config_path)
            .arg("--libkrun")
            .arg(&options.libkrun_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(console_log) = &options.console_log {
            cmd.arg("--console-log").arg(console_log);
        }
        let env_key = library_path_env_var();
        let existing_env = env::var_os(env_key);
        if let Some(lib_path_val) =
            build_library_search_path(&options.libkrun_path, existing_env.as_ref())
        {
            cmd.env(env_key, lib_path_val);
        }

        let spawn_started = Instant::now();
        let mut raw_child = cmd.spawn().map_err(map_worker_spawn_error)?;
        let (stderr_buf, stderr_thread) = spawn_bounded_stderr_drain(raw_child.stderr.take());
        let mut child = ChildGuard::new(raw_child);

        let deadline = spawn_started + options.timeout;
        let mut attempts: u32 = 0;

        let (
            protocol_version,
            negotiated_capabilities,
            spawn_to_hello_ms,
            spawn_to_ready_ms,
            facts,
            probe_outcome,
            control_socket_status,
        ) = loop {
            if let Some(status) = child.try_wait().map_err(|source| VmmError::Io {
                context: "checking VMM worker exit status",
                source,
            })? {
                if let Some(handle) = stderr_thread {
                    let _ = handle.join();
                }
                let detail = read_captured_stderr(&stderr_buf);
                let suffix = if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                };
                return Err(VmmError::supervisor(
                    "live_boot",
                    format!(
                        "VMM worker exited early ({status}) before guest agent became ready{suffix}"
                    ),
                ));
            }

            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                drop(child);
                if let Some(handle) = stderr_thread {
                    let _ = handle.join();
                }
                let detail = read_captured_stderr(&stderr_buf);
                let suffix = if detail.is_empty() {
                    String::new()
                } else {
                    format!(" (worker stderr: {detail})")
                };
                return Err(VmmError::supervisor(
                    "live_boot",
                    format!(
                        "timed out after {}ms waiting for guest agent on '{}' (attempts={attempts}){suffix}",
                        options.timeout.as_millis(),
                        bridge.host_socket_path.display()
                    ),
                ));
            };

            attempts = attempts.saturating_add(1);
            let stream = match UnixStream::connect(&bridge.host_socket_path) {
                Ok(stream) => stream,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound
                            | io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    thread::sleep(DEFAULT_POLL_INTERVAL.min(remaining));
                    continue;
                }
                Err(source) => {
                    return Err(VmmError::Io {
                        context: "connecting to bridged vsock Unix socket",
                        source,
                    });
                }
            };

            let attempt_timeout = remaining.min(Duration::from_secs(1));
            let mut session = match Session::negotiate(&stream, attempt_timeout) {
                Ok(session) => session,
                Err(
                    ProtoError::Closed
                    | ProtoError::Refused
                    | ProtoError::Truncated
                    | ProtoError::Io
                    | ProtoError::Deadline,
                ) => {
                    // libkrun begins listening on the host UDS before Linux/PID 1 agent
                    // opens AF_VSOCK port 5000; early connections EOF immediately.
                    drop(stream);
                    thread::sleep(DEFAULT_POLL_INTERVAL.min(remaining));
                    continue;
                }
                Err(source) => {
                    return Err(VmmError::Protocol {
                        context: "negotiating hack-vm-protocol session",
                        source,
                    });
                }
            };
            let hello_ms = duration_ms(spawn_started.elapsed());

            let facts_resp = match session.execute(&Request::Facts {}) {
                Ok(resp) => resp,
                Err(
                    ProtoError::Closed
                    | ProtoError::Refused
                    | ProtoError::Truncated
                    | ProtoError::Io,
                ) => {
                    drop(stream);
                    thread::sleep(DEFAULT_POLL_INTERVAL.min(remaining));
                    continue;
                }
                Err(source) => {
                    return Err(VmmError::Protocol {
                        context: "fetching guest Facts",
                        source,
                    });
                }
            };
            let ready_ms = duration_ms(spawn_started.elapsed());

            let facts = match facts_resp {
                Response::Facts {
                    arch,
                    kernel,
                    agent_version,
                    unix_ms,
                    boot,
                    incarnation,
                } if boot == session.boot && incarnation == session.incarnation => {
                    GuestFactsSummary {
                        arch,
                        kernel,
                        agent_version,
                        unix_ms,
                        boot,
                        incarnation,
                    }
                }
                other => {
                    return Err(VmmError::supervisor(
                        "live_boot",
                        format!("unexpected or mismatched Facts response: {other:?}"),
                    ));
                }
            };

            let control_status = cfg
                .control_socket
                .as_deref()
                .and_then(probe_control_socket_status);

            let outcome = probe_session(
                &mut session,
                &cfg.agent_launch.exec_path,
                options.verify_erofs.as_ref(),
                options.probe_and_exit,
            )?;

            let proto_ver = session.version;
            let proto_caps = session.capabilities;
            drop(stream);
            break (
                proto_ver,
                proto_caps,
                hello_ms,
                ready_ms,
                facts,
                outcome,
                control_status,
            );
        };

        let (shutdown_to_exit_ms, worker_exit_code) = if options.probe_and_exit {
            let shutdown_t0 = Instant::now();
            let status = child
                .wait_graceful(options.shutdown_timeout)
                .map_err(|source| VmmError::Io {
                    context: "waiting for VMM worker exit after shutdown",
                    source,
                })?;
            let exit_ms = duration_ms(shutdown_t0.elapsed());
            (Some(exit_ms), status.code())
        } else {
            let status = child
                .wait_graceful(options.shutdown_timeout)
                .map_err(|source| VmmError::Io {
                    context: "waiting for VMM worker exit",
                    source,
                })?;
            (None, status.code())
        };

        if let Some(handle) = stderr_thread {
            let _ = handle.join();
        }

        Ok(LiveBootReport {
            ready: true,
            config_path: options.config_path.display().to_string(),
            libkrun_path: options.libkrun_path.display().to_string(),
            vsock_socket_path: bridge.host_socket_path.display().to_string(),
            vsock_port: bridge.port,
            protocol_version,
            negotiated_capabilities,
            connect_attempts: attempts,
            spawn_to_hello_ms,
            spawn_to_ready_ms,
            memory_stats_ms: probe_outcome.memory_stats_ms,
            total_ms: duration_ms(spawn_started.elapsed()),
            shutdown_to_exit_ms,
            worker_exit_code,
            facts,
            memory_stats: probe_outcome.memory_stats,
            control_socket_status,
            erofs_verify: probe_outcome.erofs_verify,
        })
    }

    /// Boot a live microVM, execute an isolated OCI container directly on EROFS + OverlayFS
    /// via `CAP_CONTAINER`, optionally execute `options.warm_repeat` warm repeats in the same
    /// VM and `MemoryTrim`, sample host RSS / `phys_footprint` before and after, and shut down
    /// cleanly.
    pub fn run_container(
        &self,
        options: &LiveContainerOptions,
    ) -> Result<LiveContainerReport, VmmError> {
        options.validate()?;
        let cfg = read_bounded_config(&options.config_path)?;
        let bridge = select_control_bridge(&cfg)?;

        let exe = env::current_exe().map_err(|source| VmmError::Io {
            context: "resolving current hack-vmm executable",
            source,
        })?;

        let mut cmd = Command::new(exe);
        bind_worker_to_parent(&mut cmd);
        cmd.arg("--internal-vmm-worker")
            .arg("--config")
            .arg(&options.config_path)
            .arg("--libkrun")
            .arg(&options.libkrun_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(console_log) = &options.console_log {
            cmd.arg("--console-log").arg(console_log);
        }
        let env_key = library_path_env_var();
        let existing_env = env::var_os(env_key);
        if let Some(lib_path_val) =
            build_library_search_path(&options.libkrun_path, existing_env.as_ref())
        {
            cmd.env(env_key, lib_path_val);
        }

        let spawn_started = Instant::now();
        let mut raw_child = cmd.spawn().map_err(map_worker_spawn_error)?;
        let (stderr_buf, stderr_thread) = spawn_bounded_stderr_drain(raw_child.stderr.take());
        let mut child = ChildGuard::new(raw_child);
        let worker_pid = child.pid();

        let deadline = spawn_started + options.timeout;
        let mut attempts: u32 = 0;

        let (
            protocol_version,
            negotiated_capabilities,
            spawn_to_hello_ms,
            spawn_to_ready_ms,
            cold_vm_plus_container_ms,
            facts,
            outcome,
        ) = loop {
            if let Some(status) = child.try_wait().map_err(|source| VmmError::Io {
                context: "checking VMM worker exit status",
                source,
            })? {
                if let Some(handle) = stderr_thread {
                    let _ = handle.join();
                }
                let detail = read_captured_stderr(&stderr_buf);
                let suffix = if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                };
                return Err(VmmError::supervisor(
                    "run_container",
                    format!(
                        "VMM worker exited early ({status}) before guest agent became ready{suffix}"
                    ),
                ));
            }

            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                drop(child);
                if let Some(handle) = stderr_thread {
                    let _ = handle.join();
                }
                let detail = read_captured_stderr(&stderr_buf);
                let suffix = if detail.is_empty() {
                    String::new()
                } else {
                    format!(" (worker stderr: {detail})")
                };
                return Err(VmmError::supervisor(
                    "run_container",
                    format!(
                        "timed out after {}ms waiting for guest agent on '{}' (attempts={attempts}){suffix}",
                        options.timeout.as_millis(),
                        bridge.host_socket_path.display()
                    ),
                ));
            };

            attempts = attempts.saturating_add(1);
            let stream = match UnixStream::connect(&bridge.host_socket_path) {
                Ok(stream) => stream,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound
                            | io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    thread::sleep(DEFAULT_POLL_INTERVAL.min(remaining));
                    continue;
                }
                Err(source) => {
                    return Err(VmmError::Io {
                        context: "connecting to bridged vsock Unix socket",
                        source,
                    });
                }
            };

            let attempt_timeout = remaining.min(Duration::from_secs(1));
            let mut session = match Session::negotiate(&stream, attempt_timeout) {
                Ok(session) => session,
                Err(
                    ProtoError::Closed
                    | ProtoError::Refused
                    | ProtoError::Truncated
                    | ProtoError::Io
                    | ProtoError::Deadline,
                ) => {
                    drop(stream);
                    thread::sleep(DEFAULT_POLL_INTERVAL.min(remaining));
                    continue;
                }
                Err(source) => {
                    return Err(VmmError::Protocol {
                        context: "negotiating hack-vm-protocol session",
                        source,
                    });
                }
            };
            let hello_ms = duration_ms(spawn_started.elapsed());

            let facts_resp = match session.execute(&Request::Facts {}) {
                Ok(resp) => resp,
                Err(
                    ProtoError::Closed
                    | ProtoError::Refused
                    | ProtoError::Truncated
                    | ProtoError::Io,
                ) => {
                    drop(stream);
                    thread::sleep(DEFAULT_POLL_INTERVAL.min(remaining));
                    continue;
                }
                Err(source) => {
                    return Err(VmmError::Protocol {
                        context: "fetching guest Facts",
                        source,
                    });
                }
            };
            let ready_ms = duration_ms(spawn_started.elapsed());

            let facts = match facts_resp {
                Response::Facts {
                    arch,
                    kernel,
                    agent_version,
                    unix_ms,
                    boot,
                    incarnation,
                } if boot == session.boot && incarnation == session.incarnation => {
                    GuestFactsSummary {
                        arch,
                        kernel,
                        agent_version,
                        unix_ms,
                        boot,
                        incarnation,
                    }
                }
                other => {
                    return Err(VmmError::supervisor(
                        "run_container",
                        format!("unexpected or mismatched Facts response: {other:?}"),
                    ));
                }
            };

            // Give ContainerRun RPCs the full configured timeout plus transport headroom.
            session.set_timeout(options.timeout.saturating_add(Duration::from_secs(5)));

            let mut cold_done_ms = None;
            let outcome = run_container_session_inner(
                &mut session,
                options,
                Some(worker_pid),
                true,
                Some(&mut || {
                    cold_done_ms = Some(duration_ms(spawn_started.elapsed()));
                }),
            )?;
            let cold_total_ms =
                cold_done_ms.unwrap_or_else(|| duration_ms(spawn_started.elapsed()));

            let proto_ver = session.version;
            let proto_caps = session.capabilities;
            drop(stream);
            break (
                proto_ver,
                proto_caps,
                hello_ms,
                ready_ms,
                cold_total_ms,
                facts,
                outcome,
            );
        };

        let shutdown_t0 = Instant::now();
        let status = child
            .wait_graceful(options.shutdown_timeout)
            .map_err(|source| VmmError::Io {
                context: "waiting for VMM worker exit after shutdown",
                source,
            })?;
        let shutdown_to_exit_ms = Some(duration_ms(shutdown_t0.elapsed()));

        if let Some(handle) = stderr_thread {
            let _ = handle.join();
        }

        Ok(LiveContainerReport {
            ready: true,
            config_path: options.config_path.display().to_string(),
            libkrun_path: options.libkrun_path.display().to_string(),
            vsock_socket_path: bridge.host_socket_path.display().to_string(),
            vsock_port: bridge.port,
            protocol_version,
            negotiated_capabilities,
            connect_attempts: attempts,
            spawn_to_hello_ms,
            spawn_to_ready_ms,
            cold_vm_plus_container_ms,
            total_ms: duration_ms(spawn_started.elapsed()),
            shutdown_to_exit_ms,
            worker_exit_code: status.code(),
            facts,
            cold_run: outcome.cold_run,
            warm_runs: outcome.warm_runs,
            warm_summary: outcome.warm_summary,
            memory_stats_before: outcome.memory_stats_before,
            memory_stats_after_run: outcome.memory_stats_after_run,
            memory_stats_after_trim: outcome.memory_stats_after_trim,
            memory_trim: outcome.memory_trim,
            host_footprint_before: outcome.host_footprint_before,
            host_footprint_after_run: outcome.host_footprint_after_run,
            host_footprint_after_trim: outcome.host_footprint_after_trim,
        })
    }

    /// Boot a live microVM, start persistent `web` and `worker` containers on EROFS + OverlayFS,
    /// bridge host TCP `127.0.0.1:0` over `AF_VSOCK` to guest `127.0.0.1:<guest_port>`, benchmark
    /// HTTP health latency, `setns` `ContainerExec` probes, and cgroup v2 freeze/thaw, sample
    /// host RSS / `phys_footprint` and guest memory stats, stop all services cleanly, and power off.
    pub fn bench_stack(&self, options: &BenchStackOptions) -> Result<BenchStackReport, VmmError> {
        options.validate()?;
        let cfg = read_bounded_config(&options.config_path)?;
        let control_bridge = select_control_bridge(&cfg)?;
        let forward_bridge = cfg
            .vsock_bridges
            .iter()
            .find(|bridge| bridge.port == options.vsock_port)
            .ok_or_else(|| {
                VmmError::invalid_input(
                    "vsock_port",
                    format!(
                        "no vsock_bridge configured for port {} in '{}'",
                        options.vsock_port,
                        options.config_path.display()
                    ),
                )
            })?;

        let exe = env::current_exe().map_err(|source| VmmError::Io {
            context: "resolving current hack-vmm executable",
            source,
        })?;

        let mut cmd = Command::new(exe);
        bind_worker_to_parent(&mut cmd);
        cmd.arg("--internal-vmm-worker")
            .arg("--config")
            .arg(&options.config_path)
            .arg("--libkrun")
            .arg(&options.libkrun_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        if let Some(console_log) = &options.console_log {
            cmd.arg("--console-log").arg(console_log);
        }
        let env_key = library_path_env_var();
        let existing_env = env::var_os(env_key);
        if let Some(lib_path_val) =
            build_library_search_path(&options.libkrun_path, existing_env.as_ref())
        {
            cmd.env(env_key, lib_path_val);
        }

        let spawn_started = Instant::now();
        let mut raw_child = cmd.spawn().map_err(map_worker_spawn_error)?;
        let (stderr_buf, stderr_thread) = spawn_bounded_stderr_drain(raw_child.stderr.take());
        let mut child = ChildGuard::new(raw_child);
        let worker_pid = child.pid();

        let deadline = spawn_started + options.timeout;
        let mut attempts: u32 = 0;

        let (
            protocol_version,
            negotiated_capabilities,
            spawn_to_hello_ms,
            spawn_to_ready_ms,
            facts,
            outcome,
        ) = loop {
            if let Some(status) = child.try_wait().map_err(|source| VmmError::Io {
                context: "checking VMM worker exit status",
                source,
            })? {
                if let Some(handle) = stderr_thread {
                    let _ = handle.join();
                }
                let detail = read_captured_stderr(&stderr_buf);
                let suffix = if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                };
                return Err(VmmError::supervisor(
                    "bench_stack",
                    format!(
                        "VMM worker exited early ({status}) before guest agent became ready{suffix}"
                    ),
                ));
            }

            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                drop(child);
                if let Some(handle) = stderr_thread {
                    let _ = handle.join();
                }
                let detail = read_captured_stderr(&stderr_buf);
                let suffix = if detail.is_empty() {
                    String::new()
                } else {
                    format!(" (worker stderr: {detail})")
                };
                return Err(VmmError::supervisor(
                    "bench_stack",
                    format!(
                        "timed out after {}ms waiting for guest agent on '{}' (attempts={attempts}){suffix}",
                        options.timeout.as_millis(),
                        control_bridge.host_socket_path.display()
                    ),
                ));
            };

            attempts = attempts.saturating_add(1);
            let stream = match UnixStream::connect(&control_bridge.host_socket_path) {
                Ok(stream) => stream,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound
                            | io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    thread::sleep(DEFAULT_POLL_INTERVAL.min(remaining));
                    continue;
                }
                Err(source) => {
                    return Err(VmmError::Io {
                        context: "connecting to bridged vsock Unix socket",
                        source,
                    });
                }
            };

            let attempt_timeout = remaining.min(Duration::from_secs(1));
            let mut session = match Session::negotiate(&stream, attempt_timeout) {
                Ok(session) => session,
                Err(
                    ProtoError::Closed
                    | ProtoError::Refused
                    | ProtoError::Truncated
                    | ProtoError::Io
                    | ProtoError::Deadline,
                ) => {
                    drop(stream);
                    thread::sleep(DEFAULT_POLL_INTERVAL.min(remaining));
                    continue;
                }
                Err(source) => {
                    return Err(VmmError::Protocol {
                        context: "negotiating hack-vm-protocol session",
                        source,
                    });
                }
            };
            let hello_ms = duration_ms(spawn_started.elapsed());

            let facts_resp = match session.execute(&Request::Facts {}) {
                Ok(resp) => resp,
                Err(
                    ProtoError::Closed
                    | ProtoError::Refused
                    | ProtoError::Truncated
                    | ProtoError::Io,
                ) => {
                    drop(stream);
                    thread::sleep(DEFAULT_POLL_INTERVAL.min(remaining));
                    continue;
                }
                Err(source) => {
                    return Err(VmmError::Protocol {
                        context: "fetching guest Facts",
                        source,
                    });
                }
            };
            let ready_ms = duration_ms(spawn_started.elapsed());

            let facts = match facts_resp {
                Response::Facts {
                    arch,
                    kernel,
                    agent_version,
                    unix_ms,
                    boot,
                    incarnation,
                } if boot == session.boot && incarnation == session.incarnation => {
                    GuestFactsSummary {
                        arch,
                        kernel,
                        agent_version,
                        unix_ms,
                        boot,
                        incarnation,
                    }
                }
                other => {
                    return Err(VmmError::supervisor(
                        "bench_stack",
                        format!("unexpected or mismatched Facts response: {other:?}"),
                    ));
                }
            };

            session.set_timeout(options.timeout.saturating_add(Duration::from_secs(5)));
            let outcome = bench_stack_session(
                &mut session,
                options,
                &forward_bridge.host_socket_path,
                Some(worker_pid),
                true,
            )?;

            let proto_ver = session.version;
            let proto_caps = session.capabilities;
            drop(stream);
            break (proto_ver, proto_caps, hello_ms, ready_ms, facts, outcome);
        };

        let shutdown_t0 = Instant::now();
        let status = child
            .wait_graceful(options.shutdown_timeout)
            .map_err(|source| VmmError::Io {
                context: "waiting for VMM worker exit after shutdown",
                source,
            })?;
        let shutdown_to_exit_ms = Some(duration_ms(shutdown_t0.elapsed()));

        if let Some(handle) = stderr_thread {
            let _ = handle.join();
        }

        Ok(BenchStackReport {
            host_memory_pressure: outcome.host_memory_pressure,
            ready: true,
            config_path: options.config_path.display().to_string(),
            libkrun_path: options.libkrun_path.display().to_string(),
            control_vsock_socket_path: control_bridge.host_socket_path.display().to_string(),
            control_vsock_port: control_bridge.port,
            forward_vsock_socket_path: forward_bridge.host_socket_path.display().to_string(),
            forward_vsock_port: forward_bridge.port,
            guest_port: options.guest_port,
            protocol_version,
            negotiated_capabilities,
            connect_attempts: attempts,
            spawn_to_hello_ms,
            spawn_to_ready_ms,
            total_ms: duration_ms(spawn_started.elapsed()),
            shutdown_to_exit_ms,
            worker_exit_code: status.code(),
            facts,
            web_start: outcome.web_start,
            worker_start: outcome.worker_start,
            ps_running: outcome.ps_running,
            http_ready_ms: outcome.http_ready_ms,
            http_status_code: outcome.http_status_code,
            http_sample_body: outcome.http_sample_body,
            http_latency: outcome.http_latency,
            exec_latency: outcome.exec_latency,
            exec_guest_median_us: outcome.exec_guest_median_us,
            freeze_us: outcome.freeze_us,
            freeze_roundtrip_ms: outcome.freeze_roundtrip_ms,
            ps_frozen: outcome.ps_frozen,
            thaw_us: outcome.thaw_us,
            thaw_roundtrip_ms: outcome.thaw_roundtrip_ms,
            worker_stop: outcome.worker_stop,
            web_stop: outcome.web_stop,
            ps_after_stop_count: outcome.ps_after_stop_count,
            memory_stats_before: outcome.memory_stats_before,
            memory_stats_after_stack: outcome.memory_stats_after_stack,
            memory_stats_after_trim: outcome.memory_stats_after_trim,
            memory_trim: outcome.memory_trim,
            host_footprint_before: outcome.host_footprint_before,
            host_footprint_after_stack: outcome.host_footprint_after_stack,
            host_footprint_after_trim: outcome.host_footprint_after_trim,
            host_idle_cpu: outcome.host_idle_cpu,
        })
    }
}

/// CPU consumed by the VMM worker and benchmark parent over an idle interval.
/// Percent is one logical CPU = 100%; it is not divided by host CPU count.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostIdleCpuSample {
    pub elapsed_ms: f64,
    pub worker_cpu_ms: f64,
    pub parent_cpu_ms: f64,
    pub total_cpu_percent: f64,
}

#[cfg(target_os = "linux")]
fn sample_idle_cpu(worker_pid: Option<u32>) -> Option<HostIdleCpuSample> {
    fn ticks(pid: u32) -> Option<u64> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let (_, fields) = stat.rsplit_once(") ")?;
        let mut fields = fields.split_whitespace();
        let user = fields.nth(11)?.parse::<u64>().ok()?;
        user.checked_add(fields.next()?.parse::<u64>().ok()?)
    }
    let worker = worker_pid?;
    // SAFETY: `sysconf(_SC_CLK_TCK)` is a thread-safe POSIX query taking a scalar constant.
    let frequency = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if frequency <= 0 {
        return None;
    }
    let worker_before = ticks(worker)?;
    let parent_before = ticks(std::process::id())?;
    let started = Instant::now();
    thread::sleep(Duration::from_secs(1));
    let worker_after = ticks(worker)?;
    let parent_after = ticks(std::process::id())?;
    let elapsed_ms = duration_ms(started.elapsed());
    if elapsed_ms <= 0.0 {
        return None;
    }
    let worker_cpu_ms = worker_after.checked_sub(worker_before)? as f64 * 1000.0 / frequency as f64;
    let parent_cpu_ms = parent_after.checked_sub(parent_before)? as f64 * 1000.0 / frequency as f64;
    Some(HostIdleCpuSample {
        elapsed_ms,
        worker_cpu_ms,
        parent_cpu_ms,
        total_cpu_percent: (worker_cpu_ms + parent_cpu_ms) * 100.0 / elapsed_ms,
    })
}

#[cfg(not(target_os = "linux"))]
fn sample_idle_cpu(_worker_pid: Option<u32>) -> Option<HostIdleCpuSample> {
    None
}

/// Host-side process resident and physical memory footprint sample (in KiB).
///
/// On macOS, collected directly via `proc_pid_rusage(pid, RUSAGE_INFO_V4)` with zero
/// subprocess overhead; on Linux, parsed from `/proc/<pid>/status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostFootprintSample {
    /// Sampled host OS process identifier.
    pub pid: u32,
    /// Resident set size in KiB (`ri_resident_size / 1024` on macOS, `VmRSS` on Linux).
    pub rss_kib: u64,
    /// Physical memory footprint in KiB (`ri_phys_footprint / 1024` on macOS, `VmRSS` on Linux).
    pub phys_footprint_kib: u64,
    /// Lifetime peak physical footprint in KiB (`ri_lifetime_max_phys_footprint / 1024` on macOS).
    pub max_phys_footprint_kib: u64,
}

/// Sample host memory footprint (`rss_kib`, `phys_footprint_kib`, `max_phys_footprint_kib`)
/// for `pid` without spawning any subprocesses.
#[cfg(target_os = "macos")]
pub fn sample_process_footprint(pid: u32) -> Option<HostFootprintSample> {
    let raw_pid = i32::try_from(pid).ok()?;
    if raw_pid <= 0 {
        return None;
    }
    // SAFETY: `libc::rusage_info_v4` is a C POD struct valid when zero-initialized.
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a valid writable `rusage_info_v4` buffer matching `RUSAGE_INFO_V4`.
    let rc = unsafe {
        libc::proc_pid_rusage(
            raw_pid,
            libc::RUSAGE_INFO_V4,
            (&mut info as *mut libc::rusage_info_v4).cast(),
        )
    };
    if rc != 0 {
        return None;
    }
    let phys_footprint_kib = info.ri_phys_footprint / 1024;
    Some(HostFootprintSample {
        pid,
        rss_kib: info.ri_resident_size / 1024,
        phys_footprint_kib,
        max_phys_footprint_kib: (info.ri_lifetime_max_phys_footprint / 1024)
            .max(phys_footprint_kib),
    })
}

/// Sample host memory footprint from `/proc/<pid>/status` on Linux hosts.
#[cfg(target_os = "linux")]
pub fn sample_process_footprint(pid: u32) -> Option<HostFootprintSample> {
    if pid == 0 {
        return None;
    }
    let content = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let mut rss_kib = None;
    let mut hwm_kib = None;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss_kib = rest.split_ascii_whitespace().next()?.parse::<u64>().ok();
        } else if let Some(rest) = line.strip_prefix("VmHWM:") {
            hwm_kib = rest.split_ascii_whitespace().next()?.parse::<u64>().ok();
        }
    }
    let rss = rss_kib?;
    Some(HostFootprintSample {
        pid,
        rss_kib: rss,
        phys_footprint_kib: rss,
        max_phys_footprint_kib: hwm_kib.unwrap_or(rss),
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn sample_process_footprint(_pid: u32) -> Option<HostFootprintSample> {
    None
}

/// Options controlling [`LiveBootRunner::run_container`] and [`run_container_session`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveContainerOptions {
    /// Path to the validated [`VmConfig`] JSON file.
    pub config_path: PathBuf,
    /// Path to `libkrun.dylib` / `libkrun.so`.
    pub libkrun_path: PathBuf,
    /// Ordered guest virtio-blk EROFS device paths (`/dev/vd[a-z]`).
    pub erofs_devices: Vec<String>,
    /// Container command and arguments (`argv[0]` required).
    pub argv: Vec<String>,
    /// Optional container environment entries in `KEY=VALUE` format.
    pub env: Vec<String>,
    /// Absolute working directory inside the merged container rootfs.
    pub workdir: String,
    /// Optional cgroup v2 `memory.max` byte limit.
    pub memory_max_bytes: Option<u64>,
    /// Number of additional warm container executions inside the same live microVM.
    pub warm_repeat: u32,
    /// When true, invoke `MemoryTrim` (`drop_caches=true, compact_memory=true`) after runs.
    pub trim_memory: bool,
    /// Optional guest console log file path override.
    pub console_log: Option<PathBuf>,
    /// Timeout for VM boot readiness and per-container execution.
    pub timeout: Duration,
    /// Graceful shutdown wait budget for worker exit.
    pub shutdown_timeout: Duration,
    /// Maximum captured bytes per stdout/stderr stream.
    pub max_output_bytes: u32,
}

impl LiveContainerOptions {
    /// Validate container options before spawning a VMM worker or sending protocol frames.
    pub fn validate(&self) -> Result<(), VmmError> {
        if self.erofs_devices.is_empty() || self.erofs_devices.len() > 32 {
            return Err(VmmError::invalid_input(
                "erofs_devices",
                "at least 1 and at most 32 --erofs-device entries are required",
            ));
        }
        for dev in &self.erofs_devices {
            let bytes = dev.as_bytes();
            if !(bytes.len() == 8 && &bytes[..7] == b"/dev/vd" && bytes[7].is_ascii_lowercase()) {
                return Err(VmmError::invalid_input(
                    "erofs_devices",
                    format!("invalid EROFS block device '{dev}': expected /dev/vd[a-z]"),
                ));
            }
        }
        if self.argv.is_empty() || self.argv[0].is_empty() {
            return Err(VmmError::invalid_input(
                "argv",
                "container command after '--' must be non-empty",
            ));
        }
        if self.argv.len() > 128 || self.argv.iter().any(|a| a.contains('\0')) {
            return Err(VmmError::invalid_input(
                "argv",
                "container argv must have 1..=128 NUL-free entries",
            ));
        }
        if self.env.len() > 128 {
            return Err(VmmError::invalid_input(
                "env",
                "container env must contain at most 128 entries",
            ));
        }
        for entry in &self.env {
            let Some((key, _)) = entry.split_once('=') else {
                return Err(VmmError::invalid_input(
                    "env",
                    format!("invalid env entry '{entry}': expected KEY=VALUE"),
                ));
            };
            if key.is_empty() || key.len() > 255 || entry.contains('\0') {
                return Err(VmmError::invalid_input(
                    "env",
                    format!("invalid env key in '{entry}'"),
                ));
            }
        }
        if !self.workdir.starts_with('/')
            || self.workdir.contains('\0')
            || self.workdir.bytes().any(|b| b.is_ascii_control())
            || self.workdir.split('/').any(|seg| seg == "..")
        {
            return Err(VmmError::invalid_input(
                "workdir",
                "workdir must be an absolute path without '..' or control characters",
            ));
        }
        if self.memory_max_bytes == Some(0) {
            return Err(VmmError::invalid_input(
                "memory_max_bytes",
                "memory_max_bytes must be greater than zero",
            ));
        }
        let timeout_ms = self.timeout.as_millis();
        if timeout_ms == 0 || timeout_ms > 600_000 {
            return Err(VmmError::invalid_input(
                "timeout_ms",
                "timeout must be in 1..=600000 ms",
            ));
        }
        if self.max_output_bytes > hack_vm_protocol::MAX_FRAME as u32 {
            return Err(VmmError::invalid_input(
                "max_output_bytes",
                format!(
                    "max_output_bytes must be <= {}",
                    hack_vm_protocol::MAX_FRAME
                ),
            ));
        }
        Ok(())
    }

    /// Build a validated protocol [`ContainerRunSpec`] for a specific container `id`.
    pub fn build_container_spec(
        &self,
        id: impl Into<String>,
    ) -> Result<ContainerRunSpec, VmmError> {
        self.validate()?;
        let id = id.into();
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(VmmError::invalid_input(
                "id",
                "container id must match [a-zA-Z0-9_-]{1,64}",
            ));
        }
        let timeout_ms = self.timeout.as_millis().clamp(1, 600_000) as u32;
        Ok(ContainerRunSpec {
            id,
            erofs_devices: self.erofs_devices.clone(),
            argv: self.argv.clone(),
            env: self.env.clone(),
            workdir: self.workdir.clone(),
            memory_max_bytes: self.memory_max_bytes,
            timeout_ms,
            max_output_bytes: self.max_output_bytes,
        })
    }
}

/// Serializable report for one isolated `ContainerRun` execution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContainerRunReport {
    pub id: String,
    pub warm: bool,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub erofs_mount_us: u64,
    pub overlay_mount_us: u64,
    pub exec_us: u64,
    pub total_us: u64,
    pub host_roundtrip_ms: f64,
}

/// Aggregate timing summary across `--warm-repeat` executions in the same live VM.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WarmRepeatSummary {
    pub count: usize,
    pub min_total_us: u64,
    pub median_total_us: u64,
    pub max_total_us: u64,
    pub min_host_roundtrip_ms: f64,
    pub median_host_roundtrip_ms: f64,
    pub max_host_roundtrip_ms: f64,
}

/// Serializable report for one `MemoryTrim` RPC.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MemoryTrimReport {
    pub drop_caches: bool,
    pub compact_memory: bool,
    pub before_available_kb: u64,
    pub after_available_kb: u64,
    pub before_cached_kb: u64,
    pub after_cached_kb: u64,
    pub reclaimed_available_kb: u64,
    pub elapsed_us: u64,
    pub host_roundtrip_ms: f64,
}

/// Outcome of running a container (plus optional warm repeats, trim, and shutdown) over
/// an already-negotiated `hack-vm-protocol` [`Session`].
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerSessionOutcome {
    pub memory_stats_before: Option<MemoryStatsSummary>,
    pub memory_stats_after_run: Option<MemoryStatsSummary>,
    pub memory_stats_after_trim: Option<MemoryStatsSummary>,
    pub cold_run: ContainerRunReport,
    pub warm_runs: Vec<ContainerRunReport>,
    pub warm_summary: Option<WarmRepeatSummary>,
    pub memory_trim: Option<MemoryTrimReport>,
    pub host_footprint_before: Option<HostFootprintSample>,
    pub host_footprint_after_run: Option<HostFootprintSample>,
    pub host_footprint_after_trim: Option<HostFootprintSample>,
    pub shutdown_requested: bool,
}

/// Full structured report emitted by `hack-vmm run-container --json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveContainerReport {
    pub ready: bool,
    pub config_path: String,
    pub libkrun_path: String,
    pub vsock_socket_path: String,
    pub vsock_port: u32,
    pub protocol_version: u16,
    pub negotiated_capabilities: u64,
    pub connect_attempts: u32,
    pub spawn_to_hello_ms: f64,
    pub spawn_to_ready_ms: f64,
    pub cold_vm_plus_container_ms: f64,
    pub total_ms: f64,
    pub shutdown_to_exit_ms: Option<f64>,
    pub worker_exit_code: Option<i32>,
    pub facts: GuestFactsSummary,
    pub cold_run: ContainerRunReport,
    pub warm_runs: Vec<ContainerRunReport>,
    pub warm_summary: Option<WarmRepeatSummary>,
    pub memory_stats_before: Option<MemoryStatsSummary>,
    pub memory_stats_after_run: Option<MemoryStatsSummary>,
    pub memory_stats_after_trim: Option<MemoryStatsSummary>,
    pub memory_trim: Option<MemoryTrimReport>,
    pub host_footprint_before: Option<HostFootprintSample>,
    pub host_footprint_after_run: Option<HostFootprintSample>,
    pub host_footprint_after_trim: Option<HostFootprintSample>,
}

fn query_memory_stats_opt(
    session: &mut Session<'_>,
) -> Result<Option<MemoryStatsSummary>, VmmError> {
    if !session.has_capability(CAP_MEMORY) {
        return Ok(None);
    }
    let stats = session
        .memory_stats()
        .map_err(|source| VmmError::Protocol {
            context: "querying guest MemoryStats",
            source,
        })?;
    Ok(Some(MemoryStatsSummary {
        total_kib: stats.total_kib,
        available_kib: stats.available_kib,
        free_kib: stats.free_kib,
        buffers_kib: stats.buffers_kib,
        cached_kib: stats.cached_kib,
        reclaimable_kib: stats.reclaimable_kib,
        psi_some_avg10_x100: stats.psi_some_avg10_x100,
        psi_full_avg10_x100: stats.psi_full_avg10_x100,
    }))
}

/// Execute a single `ContainerRun` RPC over an active `hack-vm-protocol` [`Session`].
pub fn run_container_rpc(
    session: &mut Session<'_>,
    spec: ContainerRunSpec,
    warm: bool,
) -> Result<ContainerRunReport, VmmError> {
    if !session.has_capability(CAP_CONTAINER) {
        return Err(VmmError::MissingCapability {
            required: CAP_CONTAINER,
            negotiated: session.capabilities,
        });
    }
    let t0 = Instant::now();
    let res = session
        .container_run(spec)
        .map_err(|source| VmmError::Protocol {
            context: "executing ContainerRun in guest",
            source,
        })?;
    let host_roundtrip_ms = duration_ms(t0.elapsed());
    Ok(ContainerRunReport {
        id: res.id,
        warm,
        exit_code: res.exit_code,
        stdout: res.stdout,
        stderr: res.stderr,
        erofs_mount_us: res.erofs_mount_us,
        overlay_mount_us: res.overlay_mount_us,
        exec_us: res.exec_us,
        total_us: res.total_us,
        host_roundtrip_ms,
    })
}

/// Execute a single `MemoryTrim` RPC over an active `hack-vm-protocol` [`Session`].
pub fn run_memory_trim_rpc(
    session: &mut Session<'_>,
    drop_caches: bool,
    compact_memory: bool,
) -> Result<MemoryTrimReport, VmmError> {
    if !session.has_capability(CAP_MEMORY) {
        return Err(VmmError::MissingCapability {
            required: CAP_MEMORY,
            negotiated: session.capabilities,
        });
    }
    let t0 = Instant::now();
    let res = session
        .memory_trim(drop_caches, compact_memory)
        .map_err(|source| VmmError::Protocol {
            context: "executing MemoryTrim in guest",
            source,
        })?;
    let host_roundtrip_ms = duration_ms(t0.elapsed());
    Ok(MemoryTrimReport {
        drop_caches,
        compact_memory,
        before_available_kb: res.before_available_kb,
        after_available_kb: res.after_available_kb,
        before_cached_kb: res.before_cached_kb,
        after_cached_kb: res.after_cached_kb,
        reclaimed_available_kb: res
            .after_available_kb
            .saturating_sub(res.before_available_kb),
        elapsed_us: res.elapsed_us,
        host_roundtrip_ms,
    })
}

fn summarize_warm_runs(warm_runs: &[ContainerRunReport]) -> Option<WarmRepeatSummary> {
    if warm_runs.is_empty() {
        return None;
    }
    let mut totals: Vec<u64> = warm_runs.iter().map(|r| r.total_us).collect();
    totals.sort_unstable();
    let mut rtts: Vec<f64> = warm_runs.iter().map(|r| r.host_roundtrip_ms).collect();
    rtts.sort_by(|a, b| a.total_cmp(b));
    let mid = warm_runs.len() / 2;
    Some(WarmRepeatSummary {
        count: warm_runs.len(),
        min_total_us: totals[0],
        median_total_us: totals[mid],
        max_total_us: totals[totals.len() - 1],
        min_host_roundtrip_ms: rtts[0],
        median_host_roundtrip_ms: rtts[mid],
        max_host_roundtrip_ms: rtts[rtts.len() - 1],
    })
}

/// Run an isolated container (plus optional `--warm-repeat`, `--trim-memory`, host footprint
/// sampling, and graceful `Shutdown`) over an already-negotiated `hack-vm-protocol` [`Session`].
pub fn run_container_session(
    session: &mut Session<'_>,
    options: &LiveContainerOptions,
    worker_pid: Option<u32>,
    request_shutdown: bool,
) -> Result<ContainerSessionOutcome, VmmError> {
    run_container_session_inner(session, options, worker_pid, request_shutdown, None)
}

fn run_container_session_inner(
    session: &mut Session<'_>,
    options: &LiveContainerOptions,
    worker_pid: Option<u32>,
    request_shutdown: bool,
    mut on_cold_complete: Option<&mut dyn FnMut()>,
) -> Result<ContainerSessionOutcome, VmmError> {
    options.validate()?;
    let host_footprint_before = worker_pid.and_then(sample_process_footprint);
    let memory_stats_before = query_memory_stats_opt(session)?;

    let cold_spec = options.build_container_spec("ctr-0")?;
    let cold_run = run_container_rpc(session, cold_spec, false)?;
    if let Some(cb) = on_cold_complete.as_mut() {
        cb();
    }

    let mut warm_runs = Vec::with_capacity(options.warm_repeat as usize);
    for idx in 1..=options.warm_repeat {
        let warm_spec = options.build_container_spec(format!("ctr-{idx}"))?;
        warm_runs.push(run_container_rpc(session, warm_spec, true)?);
    }
    let warm_summary = summarize_warm_runs(&warm_runs);

    let host_footprint_after_run = worker_pid.and_then(sample_process_footprint);
    let memory_stats_after_run = query_memory_stats_opt(session)?;

    let (memory_trim, host_footprint_after_trim, memory_stats_after_trim) = if options.trim_memory {
        let trim = run_memory_trim_rpc(session, true, true)?;
        let fp = worker_pid.and_then(sample_process_footprint);
        let mem = query_memory_stats_opt(session)?;
        (Some(trim), fp, mem)
    } else {
        (None, None, None)
    };

    let shutdown_requested = if request_shutdown && session.has_capability(CAP_POWER) {
        session
            .shutdown(true)
            .map_err(|source| VmmError::Protocol {
                context: "requesting graceful guest shutdown",
                source,
            })?;
        true
    } else {
        false
    };

    Ok(ContainerSessionOutcome {
        memory_stats_before,
        memory_stats_after_run,
        memory_stats_after_trim,
        cold_run,
        warm_runs,
        warm_summary,
        memory_trim,
        host_footprint_before,
        host_footprint_after_run,
        host_footprint_after_trim,
        shutdown_requested,
    })
}

/// Host-side loopback TCP proxy forwarding `127.0.0.1:<ephemeral>` connections to a
/// `libkrun`-bridged guest `AF_VSOCK` Unix domain socket.
pub struct HostTcpVsockProxy {
    local_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl HostTcpVsockProxy {
    /// Bind an ephemeral TCP listener on `127.0.0.1:0` and splice accepted TCP clients
    /// bidirectionally onto `vsock_forward_socket`.
    pub fn start(vsock_forward_socket: PathBuf) -> Result<Self, VmmError> {
        let bind_addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));
        let listener = TcpListener::bind(bind_addr).map_err(|source| VmmError::Io {
            context: "binding host TCP loopback proxy",
            source,
        })?;
        let local_addr = listener.local_addr().map_err(|source| VmmError::Io {
            context: "reading host TCP proxy local address",
            source,
        })?;
        listener
            .set_nonblocking(true)
            .map_err(|source| VmmError::Io {
                context: "configuring host TCP proxy nonblocking",
                source,
            })?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_loop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("hack-vmm-tcp-vsock-proxy".to_owned())
            .spawn(move || {
                while !stop_loop.load(Ordering::Acquire) {
                    let mut pfd = libc::pollfd {
                        fd: listener.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: `listener` owns `pfd.fd` for the duration of `poll`.
                    let ready = unsafe { libc::poll(&mut pfd, 1, 25) };
                    if ready <= 0 {
                        continue;
                    }
                    let Ok((tcp, _)) = listener.accept() else {
                        continue;
                    };
                    let target = vsock_forward_socket.clone();
                    let _ = thread::Builder::new()
                        .name("hack-vmm-tcp-vsock-conn".to_owned())
                        .spawn(move || {
                            let _ = splice_tcp_to_uds(tcp, &target);
                        });
                }
            })
            .map_err(|source| VmmError::Io {
                context: "spawning host TCP-to-vsock proxy thread",
                source,
            })?;

        Ok(Self {
            local_addr,
            stop,
            handle: Some(handle),
        })
    }

    /// Bound loopback socket address (`127.0.0.1:<port>`).
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Ephemeral loopback TCP port assigned to this proxy.
    pub const fn port(&self) -> u16 {
        self.local_addr.port()
    }

    /// Stop accepting new connections and join the proxy listener thread cleanly.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for HostTcpVsockProxy {
    fn drop(&mut self) {
        self.stop();
    }
}

fn splice_tcp_to_uds(tcp: TcpStream, vsock_socket: &Path) -> io::Result<()> {
    let io_timeout = Some(Duration::from_secs(5));
    let _ = tcp.set_nodelay(true);
    let _ = tcp.set_read_timeout(io_timeout);
    let _ = tcp.set_write_timeout(io_timeout);

    let uds = UnixStream::connect(vsock_socket)?;
    let _ = uds.set_read_timeout(io_timeout);
    let _ = uds.set_write_timeout(io_timeout);

    let mut tcp_read = tcp.try_clone()?;
    let mut uds_write = uds.try_clone()?;
    let mut uds_read = uds;
    let mut tcp_write = tcp;

    let forward = thread::spawn(move || {
        let _ = io::copy(&mut tcp_read, &mut uds_write);
        let _ = uds_write.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut uds_read, &mut tcp_write);
    let _ = tcp_write.shutdown(Shutdown::Write);
    let _ = forward.join();
    Ok(())
}

/// Default `web` container command using BusyBox `httpd` (with `nc -l` fallback) serving
/// [`DEFAULT_STACK_WEB_BODY`] on `127.0.0.1:<guest_port>/health` and trapping `TERM`/`INT`
/// cleanly as container PID 1.
pub fn default_web_container_argv(guest_port: u16) -> Vec<String> {
    let body_len = DEFAULT_STACK_WEB_BODY.len();
    let script = format!(
        "trap 'kill $PID 2>/dev/null; wait $PID 2>/dev/null; exit 0' TERM INT; \
         mkdir -p /www && printf '%s' '{DEFAULT_STACK_WEB_BODY}' > /www/health && \
         if command -v httpd >/dev/null 2>&1; then \
           httpd -f -p 127.0.0.1:{guest_port} -h /www & \
         else \
           cat <<'SERVEEOF' > /www/serve.sh\n\
#!/bin/sh\n\
CR=$(printf '\\r')\n\
while IFS= read -r l; do\n\
  [ -z \"$l\" ] || [ \"$l\" = \"$CR\" ] && break\n\
done\n\
printf 'HTTP/1.1 200 OK\\r\\nContent-Length: {body_len}\\r\\nConnection: close\\r\\n\\r\\n'\n\
cat /www/health\n\
SERVEEOF\n\
           chmod +x /www/serve.sh && \
           nc -lk -p {guest_port} -e /www/serve.sh & \
         fi; \
         PID=$!; wait $PID"
    );
    vec!["/bin/sh".to_owned(), "-c".to_owned(), script]
}

/// Default `worker` container command trapping `TERM`/`INT` cleanly as container PID 1.
pub fn default_worker_container_argv() -> Vec<String> {
    vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        "trap 'exit 0' TERM INT; while true; do sleep 60 & wait $!; done".to_owned(),
    ]
}

/// Percentile latency summary in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LatencyStats {
    pub count: usize,
    pub min_ms: f64,
    pub median_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
}

/// Compute min, median, p95, and max latency statistics from millisecond samples.
pub fn summarize_latencies_ms(samples: &[f64]) -> LatencyStats {
    if samples.is_empty() {
        return LatencyStats {
            count: 0,
            min_ms: 0.0,
            median_ms: 0.0,
            p95_ms: 0.0,
            max_ms: 0.0,
        };
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let p95_idx = (n * 95).div_ceil(100).saturating_sub(1).min(n - 1);
    LatencyStats {
        count: n,
        min_ms: sorted[0],
        median_ms: sorted[n / 2],
        p95_ms: sorted[p95_idx],
        max_ms: sorted[n - 1],
    }
}

/// Serializable container status summary mirroring [`hack_vm_protocol::ContainerSummary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerSummaryReport {
    pub id: String,
    pub pid: u32,
    pub state: String,
    pub exit_code: i32,
    pub memory_current_bytes: u64,
}

impl From<ContainerSummary> for ContainerSummaryReport {
    fn from(value: ContainerSummary) -> Self {
        Self {
            id: value.id,
            pid: value.pid,
            state: value.state,
            exit_code: value.exit_code,
            memory_current_bytes: value.memory_current_bytes,
        }
    }
}

/// Serializable timing summary for a persistent `ContainerStart` RPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContainerStartReport {
    pub id: String,
    pub pid: u32,
    pub erofs_mount_us: u64,
    pub overlay_mount_us: u64,
    pub start_us: u64,
    pub host_roundtrip_ms: f64,
}

/// Serializable timing summary for a persistent `ContainerStop` RPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContainerStopReport {
    pub id: String,
    pub exit_code: i32,
    pub stop_us: u64,
    pub host_roundtrip_ms: f64,
}

/// Options controlling [`LiveBootRunner::bench_stack`] and [`bench_stack_session`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchStackOptions {
    /// Path to the validated [`VmConfig`] JSON file.
    pub config_path: PathBuf,
    /// Path to `libkrun.dylib` / `libkrun.so`.
    pub libkrun_path: PathBuf,
    /// Ordered guest virtio-blk EROFS device paths (`/dev/vd[a-z]`).
    pub erofs_devices: Vec<String>,
    /// Optional override command for the `web` container.
    pub web_cmd: Option<Vec<String>>,
    /// Optional override command for the `worker` container.
    pub worker_cmd: Option<Vec<String>>,
    /// Guest `AF_VSOCK` port configured in `VmConfig::vsock_bridges` for HTTP forwarding.
    pub vsock_port: u32,
    /// Guest loopback TCP port served by the `web` container.
    pub guest_port: u16,
    /// Number of HTTP `GET /health` requests to benchmark over `HostTcpVsockProxy`.
    pub http_requests: u32,
    /// Number of `setns` `ContainerExec` probes to run inside the `web` container.
    pub exec_probes: u32,
    /// Optional per-container cgroup v2 `memory.max` limit in MiB (`0` means unlimited).
    pub memory_max_mib: u32,
    /// When true, invoke `MemoryTrim` after stopping the stack containers.
    pub trim_memory: bool,
    /// Optional guest console log file path override.
    pub console_log: Option<PathBuf>,
    /// Timeout for VM boot readiness and RPC operations.
    pub timeout: Duration,
    /// Graceful shutdown wait budget for worker exit.
    pub shutdown_timeout: Duration,
}

impl BenchStackOptions {
    /// Validate all benchmark options before spawning a VMM worker or sending frames.
    pub fn validate(&self) -> Result<(), VmmError> {
        if self.erofs_devices.is_empty() || self.erofs_devices.len() > 32 {
            return Err(VmmError::invalid_input(
                "erofs_devices",
                "at least 1 and at most 32 --erofs-device entries are required",
            ));
        }
        for dev in &self.erofs_devices {
            let bytes = dev.as_bytes();
            if !(bytes.len() == 8 && &bytes[..7] == b"/dev/vd" && bytes[7].is_ascii_lowercase()) {
                return Err(VmmError::invalid_input(
                    "erofs_devices",
                    format!("invalid EROFS block device '{dev}': expected /dev/vd[a-z]"),
                ));
            }
        }
        if !(1024..=65_535).contains(&self.vsock_port)
            || self.vsock_port == DEFAULT_CONTROL_VSOCK_PORT
        {
            return Err(VmmError::invalid_input(
                "vsock_port",
                "vsock_port must be in 1024..=65535 and not 5000",
            ));
        }
        if self.guest_port == 0 {
            return Err(VmmError::invalid_input(
                "guest_port",
                "guest_port must be in 1..=65535",
            ));
        }
        if self.http_requests == 0 || self.http_requests > 10_000 {
            return Err(VmmError::invalid_input(
                "http_requests",
                "http_requests must be in 1..=10000",
            ));
        }
        if self.exec_probes == 0 || self.exec_probes > 1_000 {
            return Err(VmmError::invalid_input(
                "exec_probes",
                "exec_probes must be in 1..=1000",
            ));
        }
        let timeout_ms = self.timeout.as_millis();
        if timeout_ms == 0 || timeout_ms > 600_000 {
            return Err(VmmError::invalid_input(
                "timeout_ms",
                "timeout must be in 1..=600000 ms",
            ));
        }
        Ok(())
    }
}

/// Outcome of executing the multi-service stack benchmark over an already-negotiated [`Session`].
#[derive(Debug, Clone, PartialEq)]
pub struct BenchStackSessionOutcome {
    pub host_memory_pressure: crate::memory_controller::HostMemoryPressure,
    pub host_idle_cpu: Option<HostIdleCpuSample>,
    pub web_start: ContainerStartReport,
    pub worker_start: ContainerStartReport,
    pub ps_running: Vec<ContainerSummaryReport>,
    pub http_ready_ms: f64,
    pub http_status_code: u16,
    pub http_sample_body: String,
    pub http_latency: LatencyStats,
    pub exec_latency: LatencyStats,
    pub exec_guest_median_us: u64,
    pub freeze_us: u64,
    pub freeze_roundtrip_ms: f64,
    pub ps_frozen: Vec<ContainerSummaryReport>,
    pub thaw_us: u64,
    pub thaw_roundtrip_ms: f64,
    pub worker_stop: ContainerStopReport,
    pub web_stop: ContainerStopReport,
    pub ps_after_stop_count: usize,
    pub memory_stats_before: Option<MemoryStatsSummary>,
    pub memory_stats_after_stack: Option<MemoryStatsSummary>,
    pub memory_stats_after_trim: Option<MemoryStatsSummary>,
    pub memory_trim: Option<MemoryTrimReport>,
    pub host_footprint_before: Option<HostFootprintSample>,
    pub host_footprint_after_stack: Option<HostFootprintSample>,
    pub host_footprint_after_trim: Option<HostFootprintSample>,
    pub shutdown_requested: bool,
}

/// Full structured report emitted by `hack-vmm bench-stack --json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchStackReport {
    pub host_idle_cpu: Option<HostIdleCpuSample>,
    /// Host-wide memory pressure sampled by the host-native telemetry reader.
    pub host_memory_pressure: crate::memory_controller::HostMemoryPressure,
    pub ready: bool,
    pub config_path: String,
    pub libkrun_path: String,
    pub control_vsock_socket_path: String,
    pub control_vsock_port: u32,
    pub forward_vsock_socket_path: String,
    pub forward_vsock_port: u32,
    pub guest_port: u16,
    pub protocol_version: u16,
    pub negotiated_capabilities: u64,
    pub connect_attempts: u32,
    pub spawn_to_hello_ms: f64,
    pub spawn_to_ready_ms: f64,
    pub total_ms: f64,
    pub shutdown_to_exit_ms: Option<f64>,
    pub worker_exit_code: Option<i32>,
    pub facts: GuestFactsSummary,
    pub web_start: ContainerStartReport,
    pub worker_start: ContainerStartReport,
    pub ps_running: Vec<ContainerSummaryReport>,
    pub http_ready_ms: f64,
    pub http_status_code: u16,
    pub http_sample_body: String,
    pub http_latency: LatencyStats,
    pub exec_latency: LatencyStats,
    pub exec_guest_median_us: u64,
    pub freeze_us: u64,
    pub freeze_roundtrip_ms: f64,
    pub ps_frozen: Vec<ContainerSummaryReport>,
    pub thaw_us: u64,
    pub thaw_roundtrip_ms: f64,
    pub worker_stop: ContainerStopReport,
    pub web_stop: ContainerStopReport,
    pub ps_after_stop_count: usize,
    pub memory_stats_before: Option<MemoryStatsSummary>,
    pub memory_stats_after_stack: Option<MemoryStatsSummary>,
    pub memory_stats_after_trim: Option<MemoryStatsSummary>,
    pub memory_trim: Option<MemoryTrimReport>,
    pub host_footprint_before: Option<HostFootprintSample>,
    pub host_footprint_after_stack: Option<HostFootprintSample>,
    pub host_footprint_after_trim: Option<HostFootprintSample>,
}

fn http_get_once(addr: SocketAddr, path: &str, timeout: Duration) -> io::Result<(u16, String)> {
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut raw = Vec::new();
    stream.take(64 * 1024).read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let (headers, body) = text
        .split_once("\r\n\r\n")
        .or_else(|| text.split_once("\n\n"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed HTTP response"))?;
    let status_line = headers
        .lines()
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP status line"))?;
    let code_str = status_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP status code"))?;
    let status_code = code_str
        .parse::<u16>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid HTTP status code"))?;
    Ok((status_code, body.to_owned()))
}

/// Run the complete multi-service stack benchmark over an already-negotiated `hack-vm-protocol`
/// [`Session`] and a host Unix socket bridging `options.vsock_port`.
pub fn bench_stack_session(
    session: &mut Session<'_>,
    options: &BenchStackOptions,
    vsock_forward_socket: &Path,
    worker_pid: Option<u32>,
    request_shutdown: bool,
) -> Result<BenchStackSessionOutcome, VmmError> {
    options.validate()?;
    if !session.has_capability(CAP_CONTAINER) {
        return Err(VmmError::MissingCapability {
            required: CAP_CONTAINER,
            negotiated: session.capabilities,
        });
    }
    if !session.has_capability(CAP_SOCKETS) {
        return Err(VmmError::MissingCapability {
            required: CAP_SOCKETS,
            negotiated: session.capabilities,
        });
    }

    let host_footprint_before = worker_pid.and_then(sample_process_footprint);
    let memory_stats_before = query_memory_stats_opt(session)?;

    // 1. Start persistent `web` and `worker` containers.
    let web_argv = options
        .web_cmd
        .clone()
        .unwrap_or_else(|| default_web_container_argv(options.guest_port));
    let worker_argv = options
        .worker_cmd
        .clone()
        .unwrap_or_else(default_worker_container_argv);

    let web_t0 = Instant::now();
    let web_started = session
        .container_start(ContainerStartSpec {
            id: "web".to_owned(),
            erofs_devices: options.erofs_devices.clone(),
            argv: web_argv,
            env: Vec::new(),
            workdir: DEFAULT_CONTAINER_WORKDIR.to_owned(),
            memory_max_mib: options.memory_max_mib,
        })
        .map_err(|source| VmmError::Protocol {
            context: "starting persistent web container",
            source,
        })?;
    let web_start = ContainerStartReport {
        id: web_started.id,
        pid: web_started.pid,
        erofs_mount_us: web_started.erofs_mount_us,
        overlay_mount_us: web_started.overlay_mount_us,
        start_us: web_started.start_us,
        host_roundtrip_ms: duration_ms(web_t0.elapsed()),
    };

    let worker_t0 = Instant::now();
    let worker_started = session
        .container_start(ContainerStartSpec {
            id: "worker".to_owned(),
            erofs_devices: options.erofs_devices.clone(),
            argv: worker_argv,
            env: Vec::new(),
            workdir: DEFAULT_CONTAINER_WORKDIR.to_owned(),
            memory_max_mib: options.memory_max_mib,
        })
        .map_err(|source| VmmError::Protocol {
            context: "starting persistent worker container",
            source,
        })?;
    let worker_start = ContainerStartReport {
        id: worker_started.id,
        pid: worker_started.pid,
        erofs_mount_us: worker_started.erofs_mount_us,
        overlay_mount_us: worker_started.overlay_mount_us,
        start_us: worker_started.start_us,
        host_roundtrip_ms: duration_ms(worker_t0.elapsed()),
    };

    // 2. Verify both containers appear running in ContainerPs.
    let ps_running: Vec<ContainerSummaryReport> = session
        .container_ps()
        .map_err(|source| VmmError::Protocol {
            context: "listing running containers via ContainerPs",
            source,
        })?
        .into_iter()
        .map(ContainerSummaryReport::from)
        .collect();
    for expected in ["web", "worker"] {
        if !ps_running
            .iter()
            .any(|c| c.id == expected && c.state == "running")
        {
            return Err(VmmError::supervisor(
                "bench_stack",
                format!("expected container '{expected}' to be running in ContainerPs"),
            ));
        }
    }

    // 3. Start guest AF_VSOCK -> 127.0.0.1:<guest_port> forwarder and host TCP loopback proxy.
    let fwd = session
        .tcp_forward_start(options.vsock_port, options.guest_port)
        .map_err(|source| VmmError::Protocol {
            context: "starting guest TCP forwarder",
            source,
        })?;
    if !fwd.active {
        return Err(VmmError::supervisor(
            "bench_stack",
            "guest TcpForwardStart reported inactive forwarder",
        ));
    }
    let mut proxy = HostTcpVsockProxy::start(vsock_forward_socket.to_path_buf())?;

    // 4. Wait for HTTP readiness over HostTcpVsockProxy -> AF_VSOCK -> guest 127.0.0.1.
    let http_wait_start = Instant::now();
    let http_ready_deadline = http_wait_start + Duration::from_secs(5).min(options.timeout);
    let (http_status_code, http_sample_body) = loop {
        match http_get_once(proxy.local_addr(), "/health", Duration::from_secs(2)) {
            Ok((200, body)) if !body.is_empty() => break (200, body),
            _ if Instant::now() < http_ready_deadline => {
                thread::sleep(Duration::from_millis(25));
            }
            Ok((code, body)) => {
                return Err(VmmError::supervisor(
                    "bench_stack",
                    format!(
                        "unexpected HTTP readiness status {code} from /health (body='{}')",
                        bounded_preview(body.as_bytes())
                    ),
                ));
            }
            Err(err) => {
                return Err(VmmError::supervisor(
                    "bench_stack",
                    format!("timed out waiting for HTTP /health over vsock proxy: {err}"),
                ));
            }
        }
    };
    let http_ready_ms = duration_ms(http_wait_start.elapsed());

    // 5. Measure N sequential HTTP GET /health requests over the vsock proxy.
    let mut http_samples_ms = Vec::with_capacity(options.http_requests as usize);
    for idx in 0..options.http_requests {
        let req_t0 = Instant::now();
        let (code, body) = http_get_once(proxy.local_addr(), "/health", Duration::from_secs(5))
            .map_err(|source| VmmError::Io {
                context: "executing benchmark HTTP GET /health over vsock proxy",
                source,
            })?;
        let elapsed_ms = duration_ms(req_t0.elapsed());
        if code != 200 || body.is_empty() {
            return Err(VmmError::supervisor(
                "bench_stack",
                format!(
                    "HTTP request #{idx} returned status {code} (body len={})",
                    body.len()
                ),
            ));
        }
        http_samples_ms.push(elapsed_ms);
    }
    let http_latency = summarize_latencies_ms(&http_samples_ms);

    // 6. Measure M `setns` ContainerExec probes inside the running `web` container.
    let mut exec_samples_ms = Vec::with_capacity(options.exec_probes as usize);
    let mut exec_guest_us = Vec::with_capacity(options.exec_probes as usize);
    for idx in 0..options.exec_probes {
        let exec_t0 = Instant::now();
        let res = session
            .container_exec(ContainerExecSpec {
                id: "web".to_owned(),
                argv: vec![
                    "/bin/sh".to_owned(),
                    "-c".to_owned(),
                    "echo ok-exec".to_owned(),
                ],
                env: Vec::new(),
                workdir: DEFAULT_CONTAINER_WORKDIR.to_owned(),
                timeout_ms: 5_000,
                max_output_bytes: 4_096,
            })
            .map_err(|source| VmmError::Protocol {
                context: "executing ContainerExec probe inside web container",
                source,
            })?;
        let elapsed_ms = duration_ms(exec_t0.elapsed());
        if res.exit_code != 0 {
            return Err(VmmError::supervisor(
                "bench_stack",
                format!(
                    "ContainerExec probe #{idx} exited with code {} (stderr='{}')",
                    res.exit_code,
                    bounded_preview(&res.stderr)
                ),
            ));
        }
        exec_samples_ms.push(elapsed_ms);
        exec_guest_us.push(res.exec_us);
    }
    let exec_latency = summarize_latencies_ms(&exec_samples_ms);
    exec_guest_us.sort_unstable();
    let exec_guest_median_us = exec_guest_us
        .get(exec_guest_us.len() / 2)
        .copied()
        .unwrap_or(0);

    // 7. Freeze `worker` via cgroup v2, verify state via ContainerPs, then thaw.
    let freeze_t0 = Instant::now();
    let freeze_res = session
        .container_freeze("worker")
        .map_err(|source| VmmError::Protocol {
            context: "freezing worker container",
            source,
        })?;
    let freeze_roundtrip_ms = duration_ms(freeze_t0.elapsed());
    if !freeze_res.frozen {
        return Err(VmmError::supervisor(
            "bench_stack",
            "ContainerFreeze did not report frozen=true",
        ));
    }
    let ps_frozen: Vec<ContainerSummaryReport> = session
        .container_ps()
        .map_err(|source| VmmError::Protocol {
            context: "listing containers while worker is frozen",
            source,
        })?
        .into_iter()
        .map(ContainerSummaryReport::from)
        .collect();
    if !ps_frozen
        .iter()
        .any(|c| c.id == "worker" && c.state == "frozen")
    {
        return Err(VmmError::supervisor(
            "bench_stack",
            "ContainerPs did not report worker in state 'frozen'",
        ));
    }

    let thaw_t0 = Instant::now();
    let thaw_res = session
        .container_thaw("worker")
        .map_err(|source| VmmError::Protocol {
            context: "thawing worker container",
            source,
        })?;
    let thaw_roundtrip_ms = duration_ms(thaw_t0.elapsed());
    if thaw_res.frozen {
        return Err(VmmError::supervisor(
            "bench_stack",
            "ContainerThaw still reported frozen=true",
        ));
    }

    let host_footprint_after_stack = worker_pid.and_then(sample_process_footprint);
    let memory_stats_after_stack = query_memory_stats_opt(session)?;
    let host_memory_pressure = crate::memory_controller::sample_host_pressure();
    let host_idle_cpu = sample_idle_cpu(worker_pid);

    // 8. Tear down host proxy, guest TCP forwarder, and both persistent containers cleanly.
    proxy.stop();
    let _ = session
        .tcp_forward_stop(options.vsock_port)
        .map_err(|source| VmmError::Protocol {
            context: "stopping guest TCP forwarder",
            source,
        })?;

    let wstop_t0 = Instant::now();
    let wstop = session
        .container_stop("worker", 2_000)
        .map_err(|source| VmmError::Protocol {
            context: "stopping worker container",
            source,
        })?;
    let worker_stop = ContainerStopReport {
        id: wstop.id,
        exit_code: wstop.exit_code,
        stop_us: wstop.stop_us,
        host_roundtrip_ms: duration_ms(wstop_t0.elapsed()),
    };

    let webstop_t0 = Instant::now();
    let webstop = session
        .container_stop("web", 2_000)
        .map_err(|source| VmmError::Protocol {
            context: "stopping web container",
            source,
        })?;
    let web_stop = ContainerStopReport {
        id: webstop.id,
        exit_code: webstop.exit_code,
        stop_us: webstop.stop_us,
        host_roundtrip_ms: duration_ms(webstop_t0.elapsed()),
    };

    let ps_after_stop = session
        .container_ps()
        .map_err(|source| VmmError::Protocol {
            context: "verifying empty ContainerPs after stop",
            source,
        })?;
    let ps_after_stop_count = ps_after_stop.len();

    let (memory_trim, host_footprint_after_trim, memory_stats_after_trim) = if options.trim_memory {
        let trim = run_memory_trim_rpc(session, true, true)?;
        let fp = worker_pid.and_then(sample_process_footprint);
        let mem = query_memory_stats_opt(session)?;
        (Some(trim), fp, mem)
    } else {
        (None, None, None)
    };

    let shutdown_requested = if request_shutdown && session.has_capability(CAP_POWER) {
        session
            .shutdown(true)
            .map_err(|source| VmmError::Protocol {
                context: "requesting graceful guest shutdown",
                source,
            })?;
        true
    } else {
        false
    };

    Ok(BenchStackSessionOutcome {
        host_memory_pressure,
        host_idle_cpu,
        web_start,
        worker_start,
        ps_running,
        http_ready_ms,
        http_status_code,
        http_sample_body: bounded_preview(http_sample_body.as_bytes()),
        http_latency,
        exec_latency,
        exec_guest_median_us,
        freeze_us: freeze_res.elapsed_us,
        freeze_roundtrip_ms,
        ps_frozen,
        thaw_us: thaw_res.elapsed_us,
        thaw_roundtrip_ms,
        worker_stop,
        web_stop,
        ps_after_stop_count,
        memory_stats_before,
        memory_stats_after_stack,
        memory_stats_after_trim,
        memory_trim,
        host_footprint_before,
        host_footprint_after_stack,
        host_footprint_after_trim,
        shutdown_requested,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hack_vm_agent::{
        Agent,
        bootstrap::BootstrapOps,
        container::{
            ContainerExecInput, ContainerExecOutcome, ContainerFreezeOutcome, ContainerOps,
            ContainerRunInput, ContainerRunOutcome, ContainerStartInput, ContainerStartOutcome,
            ContainerStopOutcome,
        },
        port_forward::{PortForwardHandle, PortForwardOps},
        serve_listener,
        system::SystemOps,
    };
    use std::collections::BTreeMap;
    use std::os::unix::net::UnixListener;

    #[cfg(target_os = "linux")]
    #[test]
    fn parent_death_helper() {
        if std::env::var_os("HACK_VMM_PARENT_DEATH_TEST").is_none() {
            return;
        }
        let mut command = Command::new("/bin/sleep");
        command.arg("30");
        bind_worker_to_parent(&mut command);
        let child = command.spawn().unwrap();
        println!("owned-worker:{}", child.id());
        std::io::stdout().flush().unwrap();
        let mut guard = ChildGuard::new(child);
        let _ = guard.wait_graceful(Duration::from_secs(30));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn worker_exits_when_its_launcher_is_killed() {
        use std::io::BufRead;
        let mut helper = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "live_boot::tests::parent_death_helper",
                "--nocapture",
            ])
            .env("HACK_VMM_PARENT_DEATH_TEST", "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = helper.stdout.take().unwrap();
        let mut helper = ChildGuard::new(helper);
        let pid = std::io::BufReader::new(stdout)
            .lines()
            .find_map(|line| {
                line.unwrap()
                    .strip_prefix("owned-worker:")
                    .and_then(|value| value.parse::<u32>().ok())
            })
            .expect("helper must report its owned worker");
        let status = helper.wait_graceful(Duration::ZERO).unwrap();
        assert!(!status.success());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat"));
            if stat
                .as_ref()
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
                || stat.as_ref().is_ok_and(|text| {
                    text.rsplit_once(") ")
                        .is_some_and(|(_, fields)| fields.starts_with("Z "))
                })
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "owned worker outlived killed launcher"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn temp_test_dir(prefix: &str) -> PathBuf {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from("/tmp").join(format!("{prefix}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[derive(Debug)]
    struct FakeProcSystem {
        proc_root: PathBuf,
    }

    impl FakeProcSystem {
        fn new(dir: &Path) -> Self {
            let proc_root = dir.join("proc");
            fs::create_dir_all(proc_root.join("pressure")).unwrap();
            fs::create_dir_all(proc_root.join("sys/vm")).unwrap();
            fs::write(
                proc_root.join("meminfo"),
                "MemTotal:        2097152 kB\n\
                 MemFree:         1800000 kB\n\
                 MemAvailable:    1900000 kB\n\
                 Buffers:           12000 kB\n\
                 Cached:            88000 kB\n\
                 SReclaimable:      16000 kB\n",
            )
            .unwrap();
            fs::write(
                proc_root.join("pressure/memory"),
                "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\n\
                 full avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
            )
            .unwrap();
            fs::write(proc_root.join("sys/vm/drop_caches"), "").unwrap();
            fs::write(proc_root.join("sys/vm/compact_memory"), "").unwrap();
            Self { proc_root }
        }
    }

    impl SystemOps for FakeProcSystem {
        fn proc_root(&self) -> &Path {
            &self.proc_root
        }

        fn sync(&self) {}

        fn set_realtime_clock(&self, host_unix_ns: u64) -> io::Result<u64> {
            Ok(host_unix_ns)
        }
    }

    #[derive(Debug)]
    struct MockDiskBootstrap {
        mounted: Mutex<Vec<(String, String, String, bool)>>,
    }

    impl MockDiskBootstrap {
        fn new() -> Self {
            Self {
                mounted: Mutex::new(Vec::new()),
            }
        }
    }

    impl BootstrapOps for MockDiskBootstrap {
        fn mount_virtiofs(
            &self,
            _tag: &str,
            _guest_path: &Path,
            _readonly: bool,
        ) -> io::Result<()> {
            Ok(())
        }

        fn mount_disk(
            &self,
            device: &Path,
            guest_path: &Path,
            fstype: &str,
            readonly: bool,
        ) -> io::Result<()> {
            self.mounted.lock().unwrap().push((
                device.display().to_string(),
                guest_path.display().to_string(),
                fstype.to_owned(),
                readonly,
            ));
            Ok(())
        }

        fn set_network_mtu(&self, _mtu: u16) -> io::Result<()> {
            Ok(())
        }

        fn write_resolv_conf(&self, _content: &str) -> io::Result<()> {
            Ok(())
        }

        fn register_rosetta(&self, _binfmt_path: &Path) -> io::Result<()> {
            Ok(())
        }

        fn read_owner_token(&self) -> io::Result<String> {
            Ok("test-owner".to_owned())
        }
    }

    #[derive(Debug)]
    struct MockContainerRuntime {
        calls: Mutex<Vec<ContainerRunInput>>,
    }

    impl MockContainerRuntime {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl ContainerOps for MockContainerRuntime {
        fn run_container(&self, input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
            let mut calls = self.calls.lock().unwrap();
            let seq = calls.len() as u64;
            calls.push(input.clone());
            Ok(ContainerRunOutcome {
                exit_code: 0,
                stdout: format!("ok:{}:{}\n", input.id, input.argv.join(" ")).into_bytes(),
                stderr: Vec::new(),
                erofs_mount_us: 120 + seq * 10,
                overlay_mount_us: 80 + seq * 5,
                exec_us: 450 + seq * 20,
                total_us: 650 + seq * 35,
            })
        }
    }

    #[test]
    fn stage_minimal_rootfs_creates_executable_init_mountpoints_and_owner_token() {
        let dir = temp_test_dir("hv-stage");
        let fake_agent = dir.join("hack-vm-agent");
        let payload = b"\x7fELF-static-arm64-agent-payload";
        fs::write(&fake_agent, payload).unwrap();

        let out_dir = dir.join("rootfs");
        let report =
            stage_minimal_rootfs(&fake_agent, &out_dir, Some("owner-tok-123")).expect("stage ok");
        assert!(report.is_elf);
        assert!(report.has_owner_token);
        assert_eq!(report.agent_bytes, payload.len() as u64);
        assert_eq!(report.init_path, out_dir.join("init"));

        let init_meta = fs::metadata(&report.init_path).unwrap();
        assert_eq!(init_meta.permissions().mode() & 0o777, 0o755);
        assert_eq!(
            fs::read(&report.init_path).unwrap(),
            b"\x7fELF-static-arm64-agent-payload"
        );
        for sub in [
            "proc", "sys", "dev", "run", "tmp", "mnt", "etc", "storage", "sbin",
        ] {
            assert!(out_dir.join(sub).is_dir(), "missing staged /{sub}");
        }
        assert_eq!(
            fs::read_to_string(out_dir.join("storage/.hack-local-owner")).unwrap(),
            "owner-tok-123"
        );
        assert_eq!(
            fs::metadata(out_dir.join("storage/.hack-local-owner"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_stale_unix_socket_removes_owned_stale_sockets_and_refuses_unowned_or_regular_files() {
        let dir = temp_test_dir("hack-vmm-stale-sock");
        let regular = dir.join("not-a-socket.txt");
        fs::write(&regular, b"keep-me").unwrap();
        let err = remove_stale_unix_socket(&regular).expect_err("must refuse regular file");
        assert!(matches!(
            err,
            VmmError::InvalidInput {
                field: "socket_path",
                ..
            }
        ));
        assert!(regular.exists());

        // An unowned pre-existing socket (created without a prior hack-vmm ownership lock)
        // must NEVER be unlinked because ECONNREFUSED on macOS/XNU is ambiguous with a
        // live listener whose accept queue is full.
        let unowned_sock = dir.join("unowned.sock");
        let unowned_listener = UnixListener::bind(&unowned_sock).unwrap();
        drop(unowned_listener);
        assert!(unowned_sock.exists());
        let unowned_err =
            remove_stale_unix_socket(&unowned_sock).expect_err("must refuse unowned socket");
        assert!(matches!(
            unowned_err,
            VmmError::InvalidInput {
                field: "socket_path",
                ..
            }
        ));
        assert!(unowned_sock.exists());

        // A socket created under a prior `claim_unix_socket` without recording a bound
        // socket instance must NOT authorize deleting a later unowned socket.
        let unrecorded_sock = dir.join("unrecorded.sock");
        {
            let _prior_claim = claim_unix_socket(&unrecorded_sock).expect("initial empty claim");
        }
        let unrecorded_listener = UnixListener::bind(&unrecorded_sock).unwrap();
        drop(unrecorded_listener);
        assert!(
            remove_stale_unix_socket(&unrecorded_sock).is_err(),
            "prior claim without bound socket identity must not authorize deletion"
        );
        assert!(unrecorded_sock.exists());

        // A socket created under a prior `claim_unix_socket` whose exact instance identity
        // was recorded via `record_bound_socket` is confirmed-stale and cleanly removed.
        let sock_path = dir.join("vsock.sock");
        {
            let mut prior_claim = claim_unix_socket(&sock_path).expect("initial claim");
            let listener = UnixListener::bind(&sock_path).unwrap();
            assert!(
                prior_claim
                    .record_bound_socket()
                    .expect("record bound socket")
            );
            drop(listener);
        }
        assert!(sock_path.exists());
        remove_stale_unix_socket(&sock_path).expect("owned stale socket removed");
        assert!(!sock_path.exists());

        // Missing path is a no-op.
        remove_stale_unix_socket(&sock_path).expect("missing socket ok");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn claim_unix_socket_preserves_saturated_listener_without_ownership_lock() {
        use std::os::fd::{FromRawFd, OwnedFd};

        let dir = temp_test_dir("hack-vmm-saturated-sock");
        let sock_path = dir.join("saturated.sock");

        // Helper that binds a raw AF_UNIX listener with backlog = 1 and saturates
        // its accept queue so connect() hits ECONNREFUSED (macOS) or EAGAIN (Linux).
        let bind_and_saturate = |path: &Path| -> (OwnedFd, Vec<OwnedFd>) {
            let raw_fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
            assert!(raw_fd >= 0, "socket() failed");
            let listener_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
            let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
            addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
            let path_bytes = path.as_os_str().as_encoded_bytes();
            assert!(path_bytes.len() < addr.sun_path.len());
            for (idx, &b) in path_bytes.iter().enumerate() {
                addr.sun_path[idx] = b as libc::c_char;
            }
            let addr_len = (std::mem::offset_of!(libc::sockaddr_un, sun_path)
                + path_bytes.len()
                + 1) as libc::socklen_t;
            assert_eq!(
                unsafe {
                    libc::bind(
                        listener_fd.as_raw_fd(),
                        (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
                        addr_len,
                    )
                },
                0,
                "bind() failed"
            );
            assert_eq!(
                unsafe { libc::listen(listener_fd.as_raw_fd(), 1) },
                0,
                "listen() failed"
            );

            let mut fillers = Vec::new();
            for _ in 0..32 {
                let cfd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
                assert!(cfd >= 0);
                let flags = unsafe { libc::fcntl(cfd, libc::F_GETFL) };
                assert!(unsafe { libc::fcntl(cfd, libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0);
                let sock = unsafe { OwnedFd::from_raw_fd(cfd) };
                let rc = unsafe {
                    libc::connect(
                        sock.as_raw_fd(),
                        (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
                        addr_len,
                    )
                };
                if rc == 0 {
                    fillers.push(sock);
                    continue;
                }
                let err = io::Error::last_os_error();
                if matches!(
                    err.raw_os_error(),
                    Some(code)
                        if code == libc::EINPROGRESS
                            || code == libc::EAGAIN
                            || code == libc::EWOULDBLOCK
                            || code == libc::ECONNREFUSED
                ) {
                    fillers.push(sock);
                    break;
                }
                panic!("unexpected connect error while saturating backlog: {err}");
            }
            (listener_fd, fillers)
        };

        // Case 1: Saturated unowned listener with NO prior lockfile.
        let (listener_fd, fillers) = bind_and_saturate(&sock_path);
        let err = claim_unix_socket(&sock_path)
            .expect_err("saturated unowned listener must not be unlinked");
        assert!(matches!(
            err,
            VmmError::InvalidInput {
                field: "socket_path",
                ..
            }
        ));
        assert!(
            sock_path.exists(),
            "saturated listener pathname must survive claim_unix_socket"
        );
        drop(fillers);
        drop(listener_fd);
        let _ = fs::remove_file(&sock_path);

        // Case 2: Pathname HAS a preexisting hack-vmm ownership record from an earlier
        // worker, then an unrelated replacement listener removes and rebinds that pathname
        // without taking the sibling lock and has a saturated accept queue.
        let replacement_path = dir.join("replaced.sock");
        {
            let mut prior_claim =
                claim_unix_socket(&replacement_path).expect("prior hack-vmm claim");
            let prior_listener = UnixListener::bind(&replacement_path).unwrap();
            assert!(
                prior_claim
                    .record_bound_socket()
                    .expect("record prior socket instance")
            );
            drop(prior_listener);
        }
        // Unrelated replacement listener takes over the pathname without acquiring `.lock`.
        fs::remove_file(&replacement_path).unwrap();
        let (repl_listener, repl_fillers) = bind_and_saturate(&replacement_path);

        let repl_err = claim_unix_socket(&replacement_path).expect_err(
            "preexisting lock record must NOT authorize unlinking replacement listener",
        );
        assert!(matches!(
            repl_err,
            VmmError::InvalidInput {
                field: "socket_path",
                ..
            }
        ));
        assert!(
            replacement_path.exists(),
            "replacement saturated listener pathname must survive claim_unix_socket"
        );

        drop(repl_fillers);
        drop(repl_listener);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn conflicting_worker_and_claim_refuse_live_listener_and_keep_it_reachable() {
        let dir = temp_test_dir("hack-vmm-live-sock");
        let sock_path = dir.join("live-agent.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind live listener");

        let server = thread::spawn(move || {
            let mut accepted = 0usize;
            while accepted < 4 {
                let (mut stream, _) = listener.accept().expect("accept client");
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 4];
                if stream.read_exact(&mut buf).is_ok() && &buf == b"ping" {
                    stream.write_all(b"pong").expect("write pong");
                    return;
                }
                accepted += 1;
            }
            panic!("never received expected ping from live client");
        });

        // Direct claim and stale-cleanup calls must refuse a live listener.
        let claim_err = claim_unix_socket(&sock_path).expect_err("must refuse live listener");
        assert!(matches!(
            claim_err,
            VmmError::InvalidInput {
                field: "socket_path",
                ..
            }
        ));
        assert!(sock_path.exists());

        let stale_err =
            remove_stale_unix_socket(&sock_path).expect_err("must refuse removing live listener");
        assert!(matches!(
            stale_err,
            VmmError::InvalidInput {
                field: "socket_path",
                ..
            }
        ));
        assert!(sock_path.exists());

        // A conflicting worker launch (even with a bad libkrun path) must fail
        // before touching or unlinking the live socket pathname.
        let cfg = VmConfig {
            root_dir: Some(dir.clone()),
            vsock_bridges: vec![VsockBridge {
                port: 5000,
                host_socket_path: sock_path.clone(),
                listen: true,
            }],
            ..VmConfig::default()
        };
        let cfg_path = dir.join("worker.json");
        fs::write(&cfg_path, serde_json::to_vec(&cfg).unwrap()).unwrap();
        let worker_err = run_vmm_worker(&cfg_path, Path::new("/nonexistent/libkrun.dylib"), None)
            .expect_err("conflicting worker launch must fail");
        assert!(matches!(worker_err, VmmError::LibraryLoad { .. }));
        assert!(sock_path.exists());

        // The live listener must still be bound and reachable by real clients.
        let mut client =
            UnixStream::connect(&sock_path).expect("live listener must remain reachable");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client.write_all(b"ping").expect("write ping");
        let mut reply = [0u8; 4];
        client.read_exact(&mut reply).expect("read pong");
        assert_eq!(&reply, b"pong");

        server.join().expect("listener thread exited cleanly");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn claim_unix_socket_enforces_exclusive_lock_until_dropped() {
        let dir = temp_test_dir("hack-vmm-sock-lock");
        let sock_path = dir.join("worker.sock");

        let claim1 = claim_unix_socket(&sock_path).expect("first exclusive claim succeeds");
        assert_eq!(claim1.socket_path(), sock_path.as_path());
        assert!(claim1.lock_path().exists());

        // A concurrent claim on the same socket namespace must be rejected
        // immediately while `claim1` is held, even before bind().
        let err = claim_unix_socket(&sock_path).expect_err("second concurrent claim must fail");
        assert!(matches!(
            err,
            VmmError::InvalidInput {
                field: "socket_path",
                ..
            }
        ));

        // Dropping the claim releases the exclusive flock (without unlinking
        // the lockfile inode), allowing a subsequent worker to claim cleanly.
        let lock_path = claim1.lock_path().to_path_buf();
        drop(claim1);
        assert!(lock_path.exists());

        let claim2 = claim_unix_socket(&sock_path).expect("claim succeeds after prior drop");
        drop(claim2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_configured_worker_frees_context_on_console_and_start_enter_failures() {
        use crate::krun::MockKrunApi;

        let dir = temp_test_dir("hack-vmm-worker-ctx");
        let cfg = VmConfig {
            root_dir: Some(dir.clone()),
            ..VmConfig::default()
        };

        // 1. Failure opening console log path (parent is a regular file) must free ctx_id.
        let mock = MockKrunApi::new();
        let blocker = dir.join("not-a-dir");
        fs::write(&blocker, b"file").unwrap();
        let bad_log = blocker.join("console.log");
        let err = run_configured_worker(&mock, &cfg, Some(&bad_log), None)
            .expect_err("unwritable console path must fail");
        assert!(matches!(err, VmmError::Io { .. }));
        assert!(
            mock.live_contexts().is_empty(),
            "context must be freed on console open failure"
        );

        // 2. Failure inside `krun_add_virtio_console_default` must free ctx_id
        // and retain zero descriptors.
        let mock = MockKrunApi::new();
        mock.inject_error("krun_add_virtio_console_default", -libc::EINVAL);
        let good_log = dir.join("console.log");
        let err = run_configured_worker(&mock, &cfg, Some(&good_log), None)
            .expect_err("console registration error must surface");
        assert!(matches!(
            err,
            VmmError::KrunCall {
                symbol: "krun_add_virtio_console_default",
                ..
            }
        ));
        assert!(
            mock.live_contexts().is_empty(),
            "context must be freed on console registration failure"
        );
        assert_eq!(mock.retained_console_fd_count(1), 0);

        // 3. Failure inside `krun_start_enter` captures `get_last_error()`,
        // frees ctx_id via RAII, and releases retained console fds.
        let mock = MockKrunApi::new();
        mock.inject_error("krun_start_enter", -libc::EPERM);
        mock.set_mock_last_error(Some("hvf entitlement missing".to_owned()));
        let err = run_configured_worker(&mock, &cfg, Some(&good_log), None)
            .expect_err("krun_start_enter failure must surface");
        assert!(matches!(
            err,
            VmmError::Supervisor {
                context: "krun_start_enter",
                ref reason,
            } if reason.contains("hvf entitlement missing")
        ));
        assert!(
            mock.live_contexts().is_empty(),
            "context must be freed after krun_start_enter failure"
        );
        assert_eq!(mock.retained_console_fd_count(1), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "helper subprocess invoked by competing_listener_bound_before_worker_startup_failure_is_not_recorded_or_unlinked"]
    fn competing_listener_helper_child() {
        use std::os::fd::{FromRawFd, OwnedFd};

        let Ok(sock_path) = std::env::var("HACK_VMM_TEST_COMPETING_SOCK") else {
            return;
        };
        let Ok(ready_path) = std::env::var("HACK_VMM_TEST_COMPETING_READY") else {
            return;
        };
        let path = PathBuf::from(sock_path);
        let raw_fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        assert!(raw_fd >= 0, "socket() failed");
        let listener_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let path_bytes = path.as_os_str().as_encoded_bytes();
        assert!(path_bytes.len() < addr.sun_path.len());
        for (idx, &b) in path_bytes.iter().enumerate() {
            addr.sun_path[idx] = b as libc::c_char;
        }
        let addr_len = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + path_bytes.len() + 1)
            as libc::socklen_t;
        assert_eq!(
            unsafe {
                libc::bind(
                    listener_fd.as_raw_fd(),
                    (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
                    addr_len,
                )
            },
            0,
            "bind() failed in helper"
        );
        assert_eq!(
            unsafe { libc::listen(listener_fd.as_raw_fd(), 1) },
            0,
            "listen() failed in helper"
        );

        let saturate = std::env::var("HACK_VMM_TEST_COMPETING_SATURATE")
            .map(|v| v != "0")
            .unwrap_or(true);
        let mut fillers = Vec::new();
        if saturate {
            for _ in 0..32 {
                let cfd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
                assert!(cfd >= 0);
                let flags = unsafe { libc::fcntl(cfd, libc::F_GETFL) };
                assert!(unsafe { libc::fcntl(cfd, libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0);
                let sock = unsafe { OwnedFd::from_raw_fd(cfd) };
                let rc = unsafe {
                    libc::connect(
                        sock.as_raw_fd(),
                        (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
                        addr_len,
                    )
                };
                if rc == 0 {
                    fillers.push(sock);
                    continue;
                }
                let err = io::Error::last_os_error();
                if matches!(
                    err.raw_os_error(),
                    Some(code)
                        if code == libc::EINPROGRESS
                            || code == libc::EAGAIN
                            || code == libc::EWOULDBLOCK
                            || code == libc::ECONNREFUSED
                ) {
                    fillers.push(sock);
                    break;
                }
                panic!("unexpected connect error in helper: {err}");
            }
        }

        fs::write(&ready_path, b"ready").expect("write ready marker");
        // Hold the listening socket open until parent closes stdin.
        let mut buf = [0u8; 16];
        let _ = io::stdin().read(&mut buf);
        drop(fillers);
        drop(listener_fd);
    }

    #[test]
    fn competing_listener_bound_before_worker_startup_failure_is_not_recorded_or_unlinked() {
        use crate::krun::MockKrunApi;

        let dir = temp_test_dir("hack-vmm-compete");
        let sock_path = dir.join("vsock.sock");
        let cfg = VmConfig {
            root_dir: Some(dir.clone()),
            vsock_bridges: vec![VsockBridge {
                port: 5000,
                host_socket_path: sock_path.clone(),
                listen: true,
            }],
            ..VmConfig::default()
        };

        // 1. Worker claims the socket namespace while the socket path is absent.
        let claims = Arc::new(Mutex::new(
            claim_worker_sockets(&cfg).expect("initial worker socket claim succeeds"),
        ));
        let lock_path = claims.lock().unwrap()[0].lock_path().to_path_buf();

        // Keep an original process-local listener FD open whose `getsockname`
        // still reports `sock_path` even after its directory entry is unlinked,
        // proving `record_bound_socket` cannot be fooled by a stale local FD.
        let stale_local_listener = UnixListener::bind(&sock_path).expect("bind local listener");
        fs::remove_file(&sock_path).expect("unlink local listener pathname while keeping FD open");

        let exe = std::env::current_exe().expect("current test binary path");
        let spawn_replacement = |ready_name: &str, saturate: bool| {
            let ready_path = dir.join(ready_name);
            let mut child = Command::new(&exe)
                .arg("--exact")
                .arg("live_boot::tests::competing_listener_helper_child")
                .arg("--ignored")
                .arg("--nocapture")
                .env("HACK_VMM_TEST_COMPETING_SOCK", &sock_path)
                .env("HACK_VMM_TEST_COMPETING_READY", &ready_path)
                .env(
                    "HACK_VMM_TEST_COMPETING_SATURATE",
                    if saturate { "1" } else { "0" },
                )
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn competing listener helper");
            let child_stdin = child.stdin.take();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready_path.exists() {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for competing listener helper to bind socket"
                );
                thread::sleep(Duration::from_millis(10));
            }
            (child, child_stdin)
        };

        // 2a. An unsaturated replacement listener owned by another process (same UID)
        // binds `sock_path` while `stale_local_listener` is still open in this process.
        // Kernel peer-PID verification must reject it because peer PID != self PID.
        let (mut unsat_child, unsat_stdin) = spawn_replacement("ready-unsat", false);
        assert!(
            !claims.lock().unwrap()[0]
                .record_bound_socket()
                .expect("record_bound_socket returns Ok(false) for unsaturated replacement"),
            "unsaturated replacement listener owned by another process must NOT be recorded even when an unlinked local FD for the same pathname stays open"
        );
        drop(unsat_stdin);
        let _ = unsat_child.wait();
        let _ = fs::remove_file(&sock_path);

        // 2b. A saturated replacement listener owned by another process binds `sock_path`
        // while `stale_local_listener` is STILL open, before the worker reaches `krun_start_enter`.
        let (mut child, child_stdin) = spawn_replacement("ready-sat", true);

        // 3. `record_bound_socket` must refuse to record the replacement, and a failing
        // `run_configured_worker` must leave the lockfile empty.
        assert!(
            !claims.lock().unwrap()[0]
                .record_bound_socket()
                .expect("record_bound_socket returns Ok(false) for saturated replacement"),
            "saturated replacement listener must NOT be recorded as owned by this worker"
        );

        let mock = MockKrunApi::new();
        mock.inject_error("krun_start_enter", -libc::EADDRINUSE);
        let good_log = dir.join("console.log");
        let err = run_configured_worker(&mock, &cfg, Some(&good_log), Some(&claims))
            .expect_err("worker must surface krun_start_enter failure");
        assert!(matches!(
            err,
            VmmError::KrunCall {
                symbol: "krun_start_enter",
                ..
            }
        ));
        drop(claims);

        // Lockfile must NOT contain an ownership record for the competing socket.
        let lock_bytes = fs::read(&lock_path).expect("read lockfile after failed worker");
        assert!(
            lock_bytes.is_empty(),
            "lockfile must remain empty after competing listener prevented worker bind, got: {:?}",
            String::from_utf8_lossy(&lock_bytes)
        );

        // 4. A subsequent worker launch must refuse to unlink the competing saturated
        // listener and leave its socket pathname intact.
        let next_err = claim_unix_socket(&sock_path)
            .expect_err("next worker must not unlink competing saturated listener");
        assert!(matches!(
            next_err,
            VmmError::InvalidInput {
                field: "socket_path",
                ..
            }
        ));
        assert!(
            sock_path.exists(),
            "competing saturated listener pathname must survive subsequent claim_unix_socket"
        );

        // Clean up the original local FD and helper process.
        drop(stale_local_listener);
        drop(child_stdin);
        let _ = child.wait();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_library_search_path_prepends_libkrun_parent() {
        let p = Path::new("/opt/hack/lib/libkrun.dylib");
        assert_eq!(
            build_library_search_path(p, None),
            Some(OsString::from("/opt/hack/lib"))
        );
        let prev = OsString::from("/usr/local/lib");
        assert_eq!(
            build_library_search_path(p, Some(&prev)),
            Some(OsString::from("/opt/hack/lib:/usr/local/lib"))
        );
    }

    #[test]
    fn erofs_verify_spec_validates_paths() {
        let spec = ErofsVerifySpec::new("/mnt/erofs", "/etc/os-release");
        assert_eq!(spec.full_guest_path().unwrap(), "/mnt/erofs/etc/os-release");

        let bad_mount = ErofsVerifySpec::new("/", "file.txt");
        assert!(bad_mount.full_guest_path().is_err());

        let bad_rel = ErofsVerifySpec::new("/mnt/erofs", "../secret");
        assert!(bad_rel.full_guest_path().is_err());
    }

    #[test]
    fn child_guard_reaps_exited_and_running_subprocesses() {
        let fast = Command::new("/bin/sh")
            .arg("-c")
            .arg("exit 0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut guard = ChildGuard::new(fast);
        let status = guard.wait_graceful(Duration::from_secs(2)).unwrap();
        assert!(status.success());

        // Dropping a guard over a sleeping child terminates and reaps it cleanly.
        let sleeper = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let sleeper_guard = ChildGuard::new(sleeper);
        let pid = sleeper_guard.pid();
        assert!(pid > 0);
        drop(sleeper_guard);
    }

    #[test]
    fn probe_session_exercises_memory_erofs_mount_read_and_shutdown_over_local_uds() {
        let dir = temp_test_dir("hack-vmm-probe-session");
        let sock_path = dir.join("agent.sock");
        let sample_file = dir.join("hello.txt");
        fs::write(&sample_file, b"hello-from-erofs-layer\n").unwrap();

        // Build a tiny helper script that mimics `hack-vm-agent --read-file <path>`
        // by printing the contents of `sample_file` when invoked with `--read-file`.
        let fake_agent_bin = dir.join("fake-agent.sh");
        fs::write(
            &fake_agent_bin,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--read-file\" ]; then\n  cat \"{}\"\n  exit 0\nfi\nexit 1\n",
                sample_file.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_agent_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let listener = UnixListener::bind(&sock_path).unwrap();
        let mock_bootstrap = Arc::new(MockDiskBootstrap::new());
        let mock_bootstrap_ref = Arc::clone(&mock_bootstrap);
        let fake_sys = Arc::new(FakeProcSystem::new(&dir));

        let server_thread = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000001".to_owned(),
                    "00000000-0000-4000-8000-000000000002".to_owned(),
                    "6.18.60".to_owned(),
                    fake_sys,
                )
                .with_bootstrap(mock_bootstrap_ref),
            );
            serve_listener(listener, agent)
        });

        let stream = UnixStream::connect(&sock_path).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(5)).unwrap();
        let spec = ErofsVerifySpec::new("/mnt/erofs", "hello.txt");
        let outcome = probe_session(
            &mut session,
            fake_agent_bin.to_str().unwrap(),
            Some(&spec),
            true,
        )
        .expect("probe_session must succeed");
        drop(stream);

        server_thread.join().unwrap().expect("agent exits cleanly");

        assert!(outcome.shutdown_requested);
        let mem = outcome.memory_stats.expect("memory stats present");
        assert_eq!(mem.total_kib, 2_097_152);
        assert_eq!(mem.available_kib, 1_900_000);
        let erofs = outcome.erofs_verify.expect("erofs verify report present");
        assert_eq!(erofs.device, "/dev/vda");
        assert_eq!(erofs.mount_point, "/mnt/erofs");
        assert_eq!(erofs.fstype, "erofs");
        assert_eq!(erofs.guest_path, "/mnt/erofs/hello.txt");
        assert_eq!(erofs.exit_code, 0);
        assert_eq!(erofs.preview, "hello-from-erofs-layer");
        assert_eq!(erofs.bytes_read, "hello-from-erofs-layer\n".len());

        let mounts = mock_bootstrap.mounted.lock().unwrap();
        assert_eq!(
            mounts.as_slice(),
            &[(
                "/dev/vda".to_owned(),
                "/mnt/erofs".to_owned(),
                "erofs".to_owned(),
                true
            )]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sample_process_footprint_returns_metrics_for_self_and_none_for_pid_zero() {
        assert_eq!(sample_process_footprint(0), None);
        let pid = std::process::id();
        let sample = sample_process_footprint(pid)
            .expect("current process footprint must be readable on macOS/Linux");
        assert_eq!(sample.pid, pid);
        assert!(sample.rss_kib > 0, "expected non-zero RSS");
        assert!(
            sample.phys_footprint_kib > 0,
            "expected non-zero phys_footprint"
        );
        assert!(sample.max_phys_footprint_kib >= sample.phys_footprint_kib);
    }

    #[test]
    fn live_container_options_validate_and_build_spec() {
        let base = LiveContainerOptions {
            config_path: PathBuf::from("/tmp/vm.json"),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            erofs_devices: vec!["/dev/vda".to_owned(), "/dev/vdb".to_owned()],
            argv: vec!["/bin/echo".to_owned(), "hello".to_owned()],
            env: vec!["FOO=bar".to_owned()],
            workdir: "/app".to_owned(),
            memory_max_bytes: Some(128 * 1024 * 1024),
            warm_repeat: 2,
            trim_memory: true,
            console_log: None,
            timeout: Duration::from_secs(10),
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
            max_output_bytes: DEFAULT_CONTAINER_MAX_OUTPUT_BYTES,
        };
        let spec = base.build_container_spec("ctr-0").expect("valid spec");
        assert_eq!(spec.id, "ctr-0");
        assert_eq!(spec.erofs_devices, vec!["/dev/vda", "/dev/vdb"]);
        assert_eq!(spec.timeout_ms, 10_000);
        assert_eq!(spec.memory_max_bytes, Some(128 * 1024 * 1024));

        // Reject invalid erofs device.
        let mut bad = base.clone();
        bad.erofs_devices = vec!["/dev/sda".to_owned()];
        assert!(bad.validate().is_err());

        // Reject empty argv.
        let mut bad = base.clone();
        bad.argv.clear();
        assert!(bad.validate().is_err());

        // Reject relative / traversal workdir.
        let mut bad = base.clone();
        bad.workdir = "/app/../etc".to_owned();
        assert!(bad.validate().is_err());

        // Reject zero memory limit.
        let mut bad = base.clone();
        bad.memory_max_bytes = Some(0);
        assert!(bad.validate().is_err());

        // Reject malformed env entry.
        let mut bad = base.clone();
        bad.env = vec!["MISSING_EQUALS".to_owned()];
        assert!(bad.validate().is_err());

        // Reject bad container id.
        assert!(base.build_container_spec("bad/id").is_err());
    }

    #[test]
    fn run_container_session_exercises_cold_warm_trim_footprint_and_shutdown_over_local_uds() {
        let dir = temp_test_dir("hack-vmm-container-session");
        let sock_path = dir.join("agent.sock");

        let listener = UnixListener::bind(&sock_path).unwrap();
        let mock_containers = Arc::new(MockContainerRuntime::new());
        let mock_containers_ref = Arc::clone(&mock_containers);
        let fake_sys = Arc::new(FakeProcSystem::new(&dir));
        let proc_root = fake_sys.proc_root.clone();

        let server_thread = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000010".to_owned(),
                    "00000000-0000-4000-8000-000000000020".to_owned(),
                    "6.18.60".to_owned(),
                    fake_sys,
                )
                .with_containers(mock_containers_ref),
            );
            serve_listener(listener, agent)
        });

        let options = LiveContainerOptions {
            config_path: dir.join("vm.json"),
            libkrun_path: dir.join("libkrun.dylib"),
            erofs_devices: vec!["/dev/vda".to_owned(), "/dev/vdb".to_owned()],
            argv: vec!["/bin/sh".to_owned(), "-c".to_owned(), "echo hi".to_owned()],
            env: vec!["HACK_ENV=test".to_owned()],
            workdir: "/".to_owned(),
            memory_max_bytes: Some(64 * 1024 * 1024),
            warm_repeat: 2,
            trim_memory: true,
            console_log: None,
            timeout: Duration::from_secs(5),
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
            max_output_bytes: DEFAULT_CONTAINER_MAX_OUTPUT_BYTES,
        };

        let stream = UnixStream::connect(&sock_path).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(5)).unwrap();
        let outcome = run_container_session(&mut session, &options, Some(std::process::id()), true)
            .expect("run_container_session must succeed");
        drop(stream);

        server_thread.join().unwrap().expect("agent exits cleanly");

        assert!(outcome.shutdown_requested);
        assert_eq!(outcome.cold_run.id, "ctr-0");
        assert!(!outcome.cold_run.warm);
        assert_eq!(outcome.cold_run.exit_code, 0);
        assert_eq!(outcome.cold_run.stdout, "ok:ctr-0:/bin/sh -c echo hi\n");
        assert_eq!(outcome.warm_runs.len(), 2);
        assert_eq!(outcome.warm_runs[0].id, "ctr-1");
        assert!(outcome.warm_runs[0].warm);
        assert_eq!(outcome.warm_runs[1].id, "ctr-2");
        assert!(outcome.warm_runs[1].warm);

        let summary = outcome.warm_summary.expect("warm summary present");
        assert_eq!(summary.count, 2);
        assert!(summary.min_total_us <= summary.median_total_us);
        assert!(summary.median_total_us <= summary.max_total_us);

        let trim = outcome.memory_trim.expect("memory trim present");
        assert!(trim.drop_caches);
        assert!(trim.compact_memory);
        assert_eq!(trim.before_available_kb, 1_900_000);
        assert_eq!(trim.after_available_kb, 1_900_000);
        assert_eq!(trim.before_cached_kb, 88_000);
        assert_eq!(
            fs::read_to_string(proc_root.join("sys/vm/drop_caches")).unwrap(),
            "1\n"
        );
        assert_eq!(
            fs::read_to_string(proc_root.join("sys/vm/compact_memory")).unwrap(),
            "1\n"
        );

        let fp_before = outcome
            .host_footprint_before
            .expect("footprint before present");
        let fp_after = outcome
            .host_footprint_after_run
            .expect("footprint after run present");
        let fp_trim = outcome
            .host_footprint_after_trim
            .expect("footprint after trim present");
        assert!(fp_before.phys_footprint_kib > 0);
        assert!(fp_after.phys_footprint_kib > 0);
        assert!(fp_trim.phys_footprint_kib > 0);

        // Verify mock container runtime saw cold + 2 warm invocations with exact options.
        let calls = mock_containers.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].id, "ctr-0");
        assert_eq!(calls[1].id, "ctr-1");
        assert_eq!(calls[2].id, "ctr-2");
        assert_eq!(calls[0].erofs_devices, vec!["/dev/vda", "/dev/vdb"]);
        assert_eq!(calls[0].memory_max_bytes, Some(64 * 1024 * 1024));

        // Ensure MemoryTrimReport and ContainerRunReport serialize cleanly to JSON.
        let json = serde_json::to_string(&trim).expect("trim json");
        assert!(json.contains("\"drop_caches\":true"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[derive(Debug, Clone)]
    struct MockPersistentSlot {
        pid: u32,
        frozen: bool,
        memory_current_bytes: u64,
    }

    #[derive(Debug, Default)]
    struct MockStackContainerRuntime {
        next_pid: Mutex<u32>,
        slots: Mutex<BTreeMap<String, MockPersistentSlot>>,
        exec_count: Mutex<u32>,
    }

    impl MockStackContainerRuntime {
        fn new() -> Self {
            Self {
                next_pid: Mutex::new(100),
                slots: Mutex::new(BTreeMap::new()),
                exec_count: Mutex::new(0),
            }
        }
    }

    impl ContainerOps for MockStackContainerRuntime {
        fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "not used in stack test",
            ))
        }

        fn start_container(
            &self,
            input: &ContainerStartInput,
        ) -> io::Result<ContainerStartOutcome> {
            let mut slots = self.slots.lock().unwrap();
            if slots.contains_key(&input.id) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "duplicate container id",
                ));
            }
            let mut pid_guard = self.next_pid.lock().unwrap();
            let pid = *pid_guard;
            *pid_guard += 1;
            slots.insert(
                input.id.clone(),
                MockPersistentSlot {
                    pid,
                    frozen: false,
                    memory_current_bytes: 2 * 1024 * 1024,
                },
            );
            Ok(ContainerStartOutcome {
                pid,
                erofs_mount_us: 110,
                overlay_mount_us: 75,
                start_us: 390,
            })
        }

        fn exec_container(&self, input: &ContainerExecInput) -> io::Result<ContainerExecOutcome> {
            let slots = self.slots.lock().unwrap();
            let Some(slot) = slots.get(&input.id) else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "container not found",
                ));
            };
            if slot.frozen {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "container is frozen",
                ));
            }
            let mut count = self.exec_count.lock().unwrap();
            *count += 1;
            let seq = u64::from(*count);
            Ok(ContainerExecOutcome {
                exit_code: 0,
                stdout: b"ok-exec\n".to_vec(),
                stderr: Vec::new(),
                exec_us: 280 + seq * 15,
            })
        }

        fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
            let slots = self.slots.lock().unwrap();
            Ok(slots
                .iter()
                .map(|(id, slot)| ContainerSummary {
                    id: id.clone(),
                    pid: slot.pid,
                    state: if slot.frozen {
                        "frozen".to_owned()
                    } else {
                        "running".to_owned()
                    },
                    exit_code: 0,
                    memory_current_bytes: slot.memory_current_bytes,
                })
                .collect())
        }

        fn freeze_container(&self, id: &str) -> io::Result<ContainerFreezeOutcome> {
            let mut slots = self.slots.lock().unwrap();
            let Some(slot) = slots.get_mut(id) else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "container not found",
                ));
            };
            slot.frozen = true;
            Ok(ContainerFreezeOutcome {
                frozen: true,
                elapsed_us: 95,
            })
        }

        fn thaw_container(&self, id: &str) -> io::Result<ContainerFreezeOutcome> {
            let mut slots = self.slots.lock().unwrap();
            let Some(slot) = slots.get_mut(id) else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "container not found",
                ));
            };
            slot.frozen = false;
            Ok(ContainerFreezeOutcome {
                frozen: false,
                elapsed_us: 80,
            })
        }

        fn stop_container(&self, id: &str, _grace_ms: u32) -> io::Result<ContainerStopOutcome> {
            let mut slots = self.slots.lock().unwrap();
            if slots.remove(id).is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "container not found",
                ));
            }
            Ok(ContainerStopOutcome {
                exit_code: 0,
                stop_us: 210,
            })
        }

        fn stop_all_containers(&self) -> bool {
            self.slots.lock().unwrap().clear();
            true
        }
    }

    struct MockForwardHandle {
        stopped: Arc<AtomicBool>,
    }

    impl PortForwardHandle for MockForwardHandle {
        fn stop(&mut self) {
            self.stopped.store(true, Ordering::Release);
        }
    }

    #[derive(Default)]
    struct MockStackPortForwardOps {
        started: Mutex<Vec<(u32, u16, Arc<AtomicBool>)>>,
    }

    impl PortForwardOps for MockStackPortForwardOps {
        fn start_forward(
            &self,
            vsock_port: u32,
            guest_port: u16,
        ) -> io::Result<Box<dyn PortForwardHandle>> {
            let stopped = Arc::new(AtomicBool::new(false));
            self.started
                .lock()
                .unwrap()
                .push((vsock_port, guest_port, Arc::clone(&stopped)));
            Ok(Box::new(MockForwardHandle { stopped }))
        }
    }

    #[test]
    fn bench_stack_options_validate_latency_stats_and_control_bridge_selection() {
        let valid = BenchStackOptions {
            config_path: PathBuf::from("/tmp/vm.json"),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            erofs_devices: vec!["/dev/vda".to_owned()],
            web_cmd: None,
            worker_cmd: None,
            vsock_port: DEFAULT_STACK_VSOCK_PORT,
            guest_port: DEFAULT_STACK_GUEST_PORT,
            http_requests: DEFAULT_STACK_HTTP_REQUESTS,
            exec_probes: DEFAULT_STACK_EXEC_PROBES,
            memory_max_mib: 64,
            trim_memory: true,
            console_log: None,
            timeout: Duration::from_secs(10),
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
        };
        valid.validate().expect("valid bench stack options");

        let mut bad = valid.clone();
        bad.erofs_devices.clear();
        assert!(bad.validate().is_err());

        let mut bad = valid.clone();
        bad.erofs_devices = vec!["/dev/sda".to_owned()];
        assert!(bad.validate().is_err());

        let mut bad = valid.clone();
        bad.vsock_port = DEFAULT_CONTROL_VSOCK_PORT;
        assert!(bad.validate().is_err());

        let mut bad = valid.clone();
        bad.vsock_port = 80;
        assert!(bad.validate().is_err());

        let mut bad = valid.clone();
        bad.guest_port = 0;
        assert!(bad.validate().is_err());

        let mut bad = valid.clone();
        bad.http_requests = 0;
        assert!(bad.validate().is_err());

        let mut bad = valid.clone();
        bad.exec_probes = 0;
        assert!(bad.validate().is_err());

        let mut bad = valid.clone();
        bad.timeout = Duration::ZERO;
        assert!(bad.validate().is_err());

        let empty_stats = summarize_latencies_ms(&[]);
        assert_eq!(empty_stats.count, 0);
        assert_eq!(empty_stats.median_ms, 0.0);

        let stats = summarize_latencies_ms(&[5.0, 1.0, 3.0, 2.0, 4.0]);
        assert_eq!(stats.count, 5);
        assert_eq!(stats.min_ms, 1.0);
        assert_eq!(stats.median_ms, 3.0);
        assert_eq!(stats.p95_ms, 5.0);
        assert_eq!(stats.max_ms, 5.0);

        // select_control_bridge must prefer port 5000 even when listed second.
        let cfg = VmConfig::builder()
            .add_vsock_bridge(8080, "/tmp/http.sock", false)
            .add_vsock_bridge(5000, "/tmp/ctl.sock", false)
            .build()
            .unwrap();
        let chosen = select_control_bridge(&cfg).unwrap();
        assert_eq!(chosen.port, 5000);
        assert_eq!(chosen.host_socket_path, PathBuf::from("/tmp/ctl.sock"));
    }

    #[test]
    fn bench_stack_session_end_to_end_over_local_uds_and_http_proxy() {
        let dir = temp_test_dir("hack-vmm-bench-stack");
        let agent_sock = dir.join("agent-5000.sock");
        let vsock_8080_sock = dir.join("vsock-8080.sock");

        // 1. Local TCP HTTP server simulating guest 127.0.0.1:<guest_port> web container.
        let http_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        http_listener.set_nonblocking(true).unwrap();
        let stop_servers = Arc::new(AtomicBool::new(false));
        let stop_http = Arc::clone(&stop_servers);
        let http_thread = thread::spawn(move || {
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{DEFAULT_STACK_WEB_BODY}",
                DEFAULT_STACK_WEB_BODY.len()
            );
            while !stop_http.load(Ordering::Acquire) {
                let mut pfd = libc::pollfd {
                    fd: http_listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: `http_listener` owns `pfd.fd` for the duration of `poll`.
                let ready = unsafe { libc::poll(&mut pfd, 1, 25) };
                if ready <= 0 {
                    continue;
                }
                let Ok((mut stream, _)) = http_listener.accept() else {
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut req_buf = [0u8; 1024];
                let _ = stream.read(&mut req_buf);
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Both);
            }
        });

        // 2. Local UDS listener simulating libkrun's vsock port 8080 bridge splicing to guest HTTP.
        let vsock_listener = UnixListener::bind(&vsock_8080_sock).unwrap();
        vsock_listener.set_nonblocking(true).unwrap();
        let stop_vsock = Arc::clone(&stop_servers);
        let vsock_thread = thread::spawn(move || {
            while !stop_vsock.load(Ordering::Acquire) {
                let mut pfd = libc::pollfd {
                    fd: vsock_listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: `vsock_listener` owns `pfd.fd` for the duration of `poll`.
                let ready = unsafe { libc::poll(&mut pfd, 1, 25) };
                if ready <= 0 {
                    continue;
                }
                let Ok((uds, _)) = vsock_listener.accept() else {
                    continue;
                };
                let _ = uds.set_nonblocking(false);
                thread::spawn(move || {
                    let Ok(tcp) = TcpStream::connect(http_addr) else {
                        return;
                    };
                    let _ = tcp.set_nodelay(true);
                    let mut uds_read = uds.try_clone().unwrap();
                    let mut tcp_write = tcp.try_clone().unwrap();
                    let mut tcp_read = tcp;
                    let mut uds_write = uds;
                    let t = thread::spawn(move || {
                        let _ = io::copy(&mut uds_read, &mut tcp_write);
                        let _ = tcp_write.shutdown(Shutdown::Write);
                    });
                    let _ = io::copy(&mut tcp_read, &mut uds_write);
                    let _ = uds_write.shutdown(Shutdown::Write);
                    let _ = t.join();
                });
            }
        });

        // 3. In-process hack-vm-agent with mock persistent containers and port forwarder.
        let agent_listener = UnixListener::bind(&agent_sock).unwrap();
        let mock_containers = Arc::new(MockStackContainerRuntime::new());
        let mock_containers_ref = Arc::clone(&mock_containers);
        let mock_forwards = Arc::new(MockStackPortForwardOps::default());
        let mock_forwards_ref = Arc::clone(&mock_forwards);
        let fake_sys = Arc::new(FakeProcSystem::new(&dir));
        let agent_thread = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000030".to_owned(),
                    "00000000-0000-4000-8000-000000000040".to_owned(),
                    "6.18.60".to_owned(),
                    fake_sys,
                )
                .with_containers(mock_containers_ref)
                .with_port_forwards(mock_forwards_ref),
            );
            serve_listener(agent_listener, agent)
        });

        let options = BenchStackOptions {
            config_path: dir.join("vm.json"),
            libkrun_path: dir.join("libkrun.dylib"),
            erofs_devices: vec!["/dev/vda".to_owned()],
            web_cmd: None,
            worker_cmd: None,
            vsock_port: DEFAULT_STACK_VSOCK_PORT,
            guest_port: http_addr.port(),
            http_requests: 8,
            exec_probes: 4,
            memory_max_mib: 64,
            trim_memory: true,
            console_log: None,
            timeout: Duration::from_secs(5),
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
        };

        let stream = UnixStream::connect(&agent_sock).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(5)).unwrap();
        let outcome = bench_stack_session(
            &mut session,
            &options,
            &vsock_8080_sock,
            Some(std::process::id()),
            true,
        )
        .expect("bench_stack_session must succeed");
        drop(stream);

        stop_servers.store(true, Ordering::Release);
        agent_thread.join().unwrap().expect("agent exits cleanly");
        vsock_thread.join().unwrap();
        http_thread.join().unwrap();

        assert!(outcome.shutdown_requested);
        assert_eq!(outcome.web_start.id, "web");
        assert!(outcome.web_start.pid >= 100);
        assert_eq!(outcome.worker_start.id, "worker");
        assert!(outcome.worker_start.pid > outcome.web_start.pid);

        assert_eq!(outcome.ps_running.len(), 2);
        assert!(
            outcome
                .ps_running
                .iter()
                .any(|c| c.id == "web" && c.state == "running")
        );
        assert!(
            outcome
                .ps_running
                .iter()
                .any(|c| c.id == "worker" && c.state == "running")
        );

        assert_eq!(outcome.http_status_code, 200);
        assert_eq!(outcome.http_sample_body, "ok-hack-vmm-51");
        assert_eq!(outcome.http_latency.count, 8);
        assert!(outcome.http_latency.min_ms <= outcome.http_latency.median_ms);
        assert!(outcome.http_latency.median_ms <= outcome.http_latency.p95_ms);
        assert!(outcome.http_latency.p95_ms <= outcome.http_latency.max_ms);

        assert_eq!(outcome.exec_latency.count, 4);
        assert!(outcome.exec_guest_median_us >= 280);
        assert_eq!(*mock_containers.exec_count.lock().unwrap(), 4);

        assert_eq!(outcome.freeze_us, 95);
        assert_eq!(outcome.thaw_us, 80);
        assert!(
            outcome
                .ps_frozen
                .iter()
                .any(|c| c.id == "worker" && c.state == "frozen")
        );
        assert!(
            outcome
                .ps_frozen
                .iter()
                .any(|c| c.id == "web" && c.state == "running")
        );

        assert_eq!(outcome.worker_stop.id, "worker");
        assert_eq!(outcome.web_stop.id, "web");
        assert_eq!(outcome.ps_after_stop_count, 0);

        let started_forwards = mock_forwards.started.lock().unwrap();
        assert_eq!(started_forwards.len(), 1);
        assert_eq!(started_forwards[0].0, DEFAULT_STACK_VSOCK_PORT);
        assert_eq!(started_forwards[0].1, http_addr.port());
        assert!(
            started_forwards[0].2.load(Ordering::Acquire),
            "guest TCP forwarder must be stopped during teardown"
        );

        assert!(outcome.memory_trim.is_some());
        assert!(outcome.host_footprint_before.is_some());
        assert!(outcome.host_footprint_after_stack.is_some());
        assert!(outcome.host_footprint_after_trim.is_some());

        // Verify BenchStackReport serializes cleanly to JSON.
        let report = BenchStackReport {
            host_idle_cpu: None,
            host_memory_pressure: crate::memory_controller::HostMemoryPressure::Normal,
            ready: true,
            config_path: options.config_path.display().to_string(),
            libkrun_path: options.libkrun_path.display().to_string(),
            control_vsock_socket_path: agent_sock.display().to_string(),
            control_vsock_port: DEFAULT_CONTROL_VSOCK_PORT,
            forward_vsock_socket_path: vsock_8080_sock.display().to_string(),
            forward_vsock_port: options.vsock_port,
            guest_port: options.guest_port,
            protocol_version: hack_vm_protocol::VERSION,
            negotiated_capabilities: CAP_CONTAINER | CAP_SOCKETS | CAP_MEMORY | CAP_POWER,
            connect_attempts: 1,
            spawn_to_hello_ms: 10.0,
            spawn_to_ready_ms: 12.0,
            total_ms: 42.0,
            shutdown_to_exit_ms: Some(3.0),
            worker_exit_code: Some(0),
            facts: GuestFactsSummary {
                arch: "aarch64".to_owned(),
                kernel: "6.18.60".to_owned(),
                agent_version: "0.1.0".to_owned(),
                unix_ms: 1_700_000_000_000,
                boot: "boot-1".to_owned(),
                incarnation: "inc-1".to_owned(),
            },
            web_start: outcome.web_start,
            worker_start: outcome.worker_start,
            ps_running: outcome.ps_running,
            http_ready_ms: outcome.http_ready_ms,
            http_status_code: outcome.http_status_code,
            http_sample_body: outcome.http_sample_body,
            http_latency: outcome.http_latency,
            exec_latency: outcome.exec_latency,
            exec_guest_median_us: outcome.exec_guest_median_us,
            freeze_us: outcome.freeze_us,
            freeze_roundtrip_ms: outcome.freeze_roundtrip_ms,
            ps_frozen: outcome.ps_frozen,
            thaw_us: outcome.thaw_us,
            thaw_roundtrip_ms: outcome.thaw_roundtrip_ms,
            worker_stop: outcome.worker_stop,
            web_stop: outcome.web_stop,
            ps_after_stop_count: outcome.ps_after_stop_count,
            memory_stats_before: outcome.memory_stats_before,
            memory_stats_after_stack: outcome.memory_stats_after_stack,
            memory_stats_after_trim: outcome.memory_stats_after_trim,
            memory_trim: outcome.memory_trim,
            host_footprint_before: outcome.host_footprint_before,
            host_footprint_after_stack: outcome.host_footprint_after_stack,
            host_footprint_after_trim: outcome.host_footprint_after_trim,
        };
        let json = serde_json::to_string(&report).expect("BenchStackReport serializes to JSON");
        assert!(json.contains("\"http_status_code\":200"));
        assert!(json.contains("\"ps_after_stop_count\":0"));

        let _ = fs::remove_dir_all(&dir);
    }
}
