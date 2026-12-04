//! Live `hack-vmm` microVM rootfs staging, worker execution, and end-to-end
//! `hack-vm-protocol` v2 readiness/EROFS probe orchestration.
//!
//! # Architecture
//!
//! Because `krun_start_enter(ctx_id)` takes over the calling process until the
//! guest exits, [`LiveBootRunner`] spawns the current `hack-vmm` executable in
//! `--internal-vmm-worker` mode under a dedicated [`ChildGuard`] RAII handle:
//!
//! 1. The worker cleans stale Unix socket files (strictly verified via
//!    `FileType::is_socket()`), applies [`UmaskGuard`], loads `libkrun` via
//!    [`DlopenKrunApi`], configures the context with [`VmmLauncher`], optionally
//!    attaches a console log file, and calls `krun_start_enter`.
//! 2. The parent prepends `libkrun`'s parent directory to `DYLD_LIBRARY_PATH`
//!    (macOS) or `LD_LIBRARY_PATH` (Linux) so sibling `libkrunfw.5.dylib` is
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
    config::{UmaskGuard, VmConfig, VmmLauncher, evaluate_boot_readiness},
    krun::{DlopenKrunApi, KrunApi},
};
use hack_vm_protocol::{
    CAP_BOOTSTRAP, CAP_CONTAINER, CAP_MEMORY, CAP_POWER, Error as ProtoError, Handle, Request,
    Response, Stream,
    client::{ContainerRunSpec, GuestClient, Session},
};
use serde::{Deserialize, Serialize};
use std::{
    env,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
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
            format!("agent binary size {agent_len} must be between 1 and {MAX_STAGE_AGENT_BYTES} bytes"),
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
        write_atomic_secret_file(&out_dir.join("storage").join(".hack-local-owner"), token)?;
        write_atomic_secret_file(&out_dir.join("etc").join("hack-owner"), token)?;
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

/// Remove a stale Unix domain socket file if present, refusing to touch any non-socket path.
pub fn remove_stale_unix_socket(path: &Path) -> Result<(), VmmError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| VmmError::Io {
            context: "creating parent directory for Unix socket",
            source,
        })?;
    }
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
            fs::remove_file(path).map_err(|source| VmmError::Io {
                context: "removing stale Unix socket",
                source,
            })
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(VmmError::Io {
            context: "inspecting Unix socket path",
            source,
        }),
    }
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

/// Execute the dedicated single-VM worker process: load `libkrun`, configure the
/// context, optionally bind a guest console log file, and enter `krun_start_enter`.
pub fn run_vmm_worker(
    config_path: &Path,
    libkrun_path: &Path,
    console_log_override: Option<&Path>,
) -> Result<(), VmmError> {
    let cfg = read_bounded_config(config_path)?;

    for bridge in &cfg.vsock_bridges {
        if bridge.listen {
            remove_stale_unix_socket(&bridge.host_socket_path)?;
        }
    }
    if let Some(control_socket) = &cfg.control_socket {
        remove_stale_unix_socket(control_socket)?;
    }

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

    let _umask = UmaskGuard::apply(cfg.share_umask);
    let ctx_id = VmmLauncher::new().configure(&api, &cfg)?;

    let effective_console = console_log_override.or(cfg.console_log.as_deref());
    // Keep console file descriptors owned for the entire duration of `krun_start_enter`.
    let _console_files = if let Some(log_path) = effective_console {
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
        let in_fd = devnull.as_raw_fd();
        let out_fd = log_file.as_raw_fd();
        if api.supports_virtio_console_default() {
            api.add_virtio_console_default(ctx_id, in_fd, out_fd, out_fd)?;
        } else if api.supports_serial_console_default() {
            api.add_serial_console_default(ctx_id, in_fd, out_fd)?;
        }
        Some((devnull, log_file))
    } else {
        None
    };

    if let Err(err) = api.krun_start_enter(ctx_id) {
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
    pub fn probe_and_exit(config_path: impl Into<PathBuf>, libkrun_path: impl Into<PathBuf>) -> Self {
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
/// path so sibling `libkrunfw.5.dylib` is resolved automatically.
pub fn build_library_search_path(libkrun_path: &Path, existing: Option<&OsString>) -> Option<OsString> {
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
        let stats = session.memory_stats().map_err(|source| VmmError::Protocol {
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
        session.shutdown(true).map_err(|source| VmmError::Protocol {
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
#[derive(Debug, Default, Clone, Copy)]
pub struct LiveBootRunner;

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
        let bridge = cfg.vsock_bridges.first().ok_or_else(|| {
            VmmError::invalid_input(
                "vsock_bridges",
                "at least one vsock bridge is required for live boot probing",
            )
        })?;
        if let Some(erofs) = &options.verify_erofs {
            let _ = erofs.full_guest_path()?;
        }

        let exe = env::current_exe().map_err(|source| VmmError::Io {
            context: "resolving current hack-vmm executable",
            source,
        })?;

        let mut cmd = Command::new(exe);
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
        let mut raw_child = cmd.spawn().map_err(|source| VmmError::Io {
            context: "spawning --internal-vmm-worker subprocess",
            source,
        })?;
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
        let bridge = cfg.vsock_bridges.first().ok_or_else(|| {
            VmmError::invalid_input(
                "vsock_bridges",
                "at least one vsock bridge is required for live container execution",
            )
        })?;

        let exe = env::current_exe().map_err(|source| VmmError::Io {
            context: "resolving current hack-vmm executable",
            source,
        })?;

        let mut cmd = Command::new(exe);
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
        let mut raw_child = cmd.spawn().map_err(|source| VmmError::Io {
            context: "spawning --internal-vmm-worker subprocess",
            source,
        })?;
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
            let cold_total_ms = cold_done_ms.unwrap_or_else(|| duration_ms(spawn_started.elapsed()));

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
    Some(HostFootprintSample {
        pid,
        rss_kib: info.ri_resident_size / 1024,
        phys_footprint_kib: info.ri_phys_footprint / 1024,
        max_phys_footprint_kib: info.ri_lifetime_max_phys_footprint / 1024,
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
        let timeout_ms = self
            .timeout
            .as_millis()
            .clamp(1, 600_000) as u32;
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

fn query_memory_stats_opt(session: &mut Session<'_>) -> Result<Option<MemoryStatsSummary>, VmmError> {
    if !session.has_capability(CAP_MEMORY) {
        return Ok(None);
    }
    let stats = session.memory_stats().map_err(|source| VmmError::Protocol {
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
        session.shutdown(true).map_err(|source| VmmError::Protocol {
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

#[cfg(test)]
mod tests {
    use super::*;
    use hack_vm_agent::{
        Agent,
        bootstrap::BootstrapOps,
        container::{ContainerOps, ContainerRunInput, ContainerRunOutcome},
        serve_listener,
        system::SystemOps,
    };
    use std::os::unix::net::UnixListener;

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
        fn mount_virtiofs(&self, _tag: &str, _guest_path: &Path, _readonly: bool) -> io::Result<()> {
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
        for sub in ["proc", "sys", "dev", "run", "tmp", "mnt", "etc", "storage", "sbin"] {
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
    fn remove_stale_unix_socket_removes_sockets_and_refuses_regular_files() {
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

        let sock_path = dir.join("vsock.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        drop(listener);
        assert!(sock_path.exists());
        remove_stale_unix_socket(&sock_path).expect("stale socket removed");
        assert!(!sock_path.exists());

        // Missing path is a no-op.
        remove_stale_unix_socket(&sock_path).expect("missing socket ok");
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
        assert_eq!(
            spec.full_guest_path().unwrap(),
            "/mnt/erofs/etc/os-release"
        );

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
}
