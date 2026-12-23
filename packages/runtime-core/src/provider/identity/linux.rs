//! Linux process identity from procfs and pidfd.
//!
//! Birth identity binds a PID to the host boot UUID, the caller's PID namespace
//! inode, monotonic start ticks, and (on Linux 6.9+ with `pidfs`) the immutable
//! `pidfs` inode that distinguishes same-tick PID reuse. Every operation verifies
//! that `/proc` is real procfs mounted in the caller's own PID namespace before
//! signaling or deciding absence, parses procfs records as raw bytes so non-UTF-8
//! `comm` values never fail decoding, and derives credentials from
//! `/proc/<pid>/status` rather than `/proc/<pid>` directory ownership.
#[cfg(target_os = "linux")]
use super::MemoryUsage;
#[cfg(target_os = "linux")]
use super::io;
use super::{CandidateError, ProcessIdentity, verify};
use std::path::Path;
#[cfg(target_os = "linux")]
use std::{
    fs,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::PathBuf,
};

pub(super) const PROC_SUPER_MAGIC: u64 = 0x9fa0;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub(super) const PID_FS_MAGIC: u64 = 0x5049_4446;

#[derive(Debug, PartialEq, Eq, Clone)]
pub(super) struct ProcfsView {
    pub boot_id: String,
    pub pid_ns_ino: u64,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) struct ObservedIncarnation {
    pub start_micros: u64,
    /// `true` ONLY when a pinned, fdinfo-verified process pidfd reports `POLLIN`
    /// (whole thread-group exit), never from `/proc/<pid>/stat` leader state `'Z'`
    /// alone (which can occur after `pthread_exit` while worker threads live).
    pub linux_thread_group_exited: bool,
    pub pidfs_ino: Option<u64>,
}

#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Record {
    pub comm: Vec<u8>,
    pub start_micros: u64,
    pub boot_id: String,
    pub pid_ns_ino: u64,
    pub uid: u32,
    pub uids: [u32; 4],
    parent: i32,
    /// Thread-group leader state in `/proc/<pid>/stat` is `'Z'`. This does NOT
    /// by itself prove whole-process exit when worker threads are still running.
    pub leader_zombie: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CensusOutcome {
    Running,
    Other,
    Uncertain,
}

fn unavailable() -> CandidateError {
    CandidateError::new(
        "process_identity_unavailable",
        "Cannot establish Linux process identity from procfs; preserve unknown resources.",
    )
}

pub(super) fn valid_boot_id(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
            }
        })
}

pub(super) fn parse_pid_namespace_link(target: &[u8]) -> Option<u64> {
    let inner = target.strip_prefix(b"pid:[")?.strip_suffix(b"]")?;
    let text = std::str::from_utf8(inner).ok()?;
    text.parse::<u64>().ok().filter(|&ino| ino > 0)
}

fn valid_stat_state(state: &str) -> bool {
    matches!(
        state,
        "R" | "S" | "D" | "Z" | "T" | "t" | "X" | "x" | "K" | "W" | "P" | "I"
    )
}

/// Parse `/proc/<pid>/stat` from raw bytes so arbitrary non-UTF-8 `comm` bytes,
/// spaces, and closing parentheses never break decoding.
fn stat_fields(input: &[u8]) -> Result<(Vec<u8>, i32, u64, bool), CandidateError> {
    let open = input
        .iter()
        .position(|&byte| byte == b'(')
        .ok_or_else(unavailable)?;
    let close = input
        .windows(2)
        .rposition(|window| window == b") ")
        .ok_or_else(unavailable)?;
    if close <= open {
        return Err(unavailable());
    }
    let comm = input[open + 1..close].to_vec();
    let tail = std::str::from_utf8(&input[close + 2..]).map_err(|_| unavailable())?;
    let fields: Vec<&str> = tail.split_whitespace().collect();
    let state = fields.first().copied().ok_or_else(unavailable)?;
    if !valid_stat_state(state) {
        return Err(unavailable());
    }
    let parent = fields
        .get(1)
        .ok_or_else(unavailable)?
        .parse()
        .map_err(|_| unavailable())?;
    let start = fields
        .get(19)
        .ok_or_else(unavailable)?
        .parse()
        .map_err(|_| unavailable())?;
    Ok((comm, parent, start, state == "Z"))
}

/// Extract a single ASCII field from `/proc/<pid>/status` or `fdinfo` bytes,
/// ignoring non-UTF-8 values on unrelated lines (such as `Name:`) and rejecting
/// duplicate keys.
fn unique_status_field<'a>(status: &'a [u8], key: &[u8]) -> Result<&'a str, CandidateError> {
    let mut matches = status.split(|&byte| byte == b'\n').filter_map(|line| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        line.strip_prefix(key)
    });
    let value = matches.next().ok_or_else(unavailable)?;
    if matches.next().is_some() {
        return Err(unavailable());
    }
    std::str::from_utf8(value).map_err(|_| unavailable())
}

fn parse_status_uids(status: &[u8]) -> Result<[u32; 4], CandidateError> {
    let line = unique_status_field(status, b"Uid:")?;
    let mut fields = line.split_whitespace();
    let real = fields
        .next()
        .ok_or_else(unavailable)?
        .parse()
        .map_err(|_| unavailable())?;
    let effective = fields
        .next()
        .ok_or_else(unavailable)?
        .parse()
        .map_err(|_| unavailable())?;
    let saved = fields
        .next()
        .ok_or_else(unavailable)?
        .parse()
        .map_err(|_| unavailable())?;
    let fs_uid = fields
        .next()
        .ok_or_else(unavailable)?
        .parse()
        .map_err(|_| unavailable())?;
    if fields.next().is_some() {
        return Err(unavailable());
    }
    Ok([real, effective, saved, fs_uid])
}

fn parse_status_vm_rss_kib(status: &[u8]) -> Result<u64, CandidateError> {
    let line = unique_status_field(status, b"VmRSS:")?;
    let mut fields = line.split_whitespace();
    let kib = fields
        .next()
        .ok_or_else(unavailable)?
        .parse::<u64>()
        .map_err(|_| unavailable())?;
    if fields.next() != Some("kB") || fields.next().is_some() {
        return Err(unavailable());
    }
    Ok(kib)
}

fn parse_status_pid_and_nspid(status: &[u8]) -> Result<(i32, Vec<i32>), CandidateError> {
    let pid_line = unique_status_field(status, b"Pid:")?;
    let mut pid_fields = pid_line.split_whitespace();
    let pid = pid_fields
        .next()
        .ok_or_else(unavailable)?
        .parse::<i32>()
        .map_err(|_| unavailable())?;
    if pid_fields.next().is_some() || pid <= 0 {
        return Err(unavailable());
    }
    let nspid_line = unique_status_field(status, b"NSpid:")?;
    let nspids: Vec<i32> = nspid_line
        .split_whitespace()
        .map(|field| field.parse::<i32>().map_err(|_| unavailable()))
        .collect::<Result<Vec<_>, _>>()?;
    if nspids.is_empty() || nspids.iter().any(|&value| value <= 0) {
        return Err(unavailable());
    }
    Ok((pid, nspids))
}

fn verify_procfs_view_parts(
    proc_fs_magic: u64,
    self_pid: i32,
    proc_self_link: &[u8],
    status_bytes: &[u8],
    pid_ns_link: &[u8],
    pid_ns_stat_ino: u64,
    boot_id_bytes: &[u8],
) -> Result<ProcfsView, CandidateError> {
    if proc_fs_magic != PROC_SUPER_MAGIC || self_pid <= 0 {
        return Err(unavailable());
    }
    if proc_self_link != self_pid.to_string().as_bytes() {
        return Err(unavailable());
    }
    let (status_pid, nspids) = parse_status_pid_and_nspid(status_bytes)?;
    // `NSpid:` lists the task's PID from the procfs mount's PID namespace down to
    // the task's own namespace. Exactly one entry matching `getpid()` proves the
    // `/proc` mount shares the caller's PID namespace even if PID numbers collide.
    if status_pid != self_pid || nspids.as_slice() != [self_pid] {
        return Err(unavailable());
    }
    let pid_ns_ino = parse_pid_namespace_link(pid_ns_link)
        .filter(|&ino| ino == pid_ns_stat_ino)
        .ok_or_else(unavailable)?;
    let boot_id = std::str::from_utf8(boot_id_bytes)
        .map_err(|_| unavailable())?
        .trim();
    if !valid_boot_id(boot_id) {
        return Err(unavailable());
    }
    Ok(ProcfsView {
        boot_id: boot_id.to_owned(),
        pid_ns_ino,
    })
}

fn verify_fdinfo_pid(fdinfo_bytes: &[u8], expected_pid: i32) -> Result<(), CandidateError> {
    if expected_pid <= 1 {
        return Err(unavailable());
    }
    let pid_line = unique_status_field(fdinfo_bytes, b"Pid:")?;
    let mut pid_fields = pid_line.split_whitespace();
    let pid = pid_fields
        .next()
        .ok_or_else(unavailable)?
        .parse::<i32>()
        .map_err(|_| unavailable())?;
    if pid_fields.next().is_some() || pid != expected_pid {
        return Err(unavailable());
    }
    // Linux >= 5.3 pidfd fdinfo emits `NSpid:` when CONFIG_PID_NS is enabled
    // (consistent with our `/proc/self/status` `NSpid:` requirement). Require
    // a single unambiguous entry matching `expected_pid`; never swallow missing,
    // duplicate, non-UTF-8, or malformed `NSpid:` values.
    let nspid_line = unique_status_field(fdinfo_bytes, b"NSpid:")?;
    let nspids: Vec<i32> = nspid_line
        .split_whitespace()
        .map(|field| field.parse::<i32>().map_err(|_| unavailable()))
        .collect::<Result<Vec<_>, _>>()?;
    if nspids.as_slice() != [expected_pid] {
        return Err(unavailable());
    }
    Ok(())
}

/// Whole-process exit on Linux requires BOTH leader state `'Z'` AND a pinned,
/// verified process pidfd reporting `POLLIN`. Leader state `'Z'` alone can occur
/// after `pthread_exit` while worker threads are still running, so any non-ready
/// or failed pidfd poll MUST return `false`.
fn thread_group_exited_proven(leader_zombie: bool, pidfd_exited: Option<bool>) -> bool {
    leader_zombie && matches!(pidfd_exited, Some(true))
}

fn classify_census_entry(
    uids: [u32; 4],
    thread_group_exited: bool,
    exe: Option<&Path>,
    user_uid: u32,
    expected: &Path,
) -> CensusOutcome {
    if thread_group_exited || !uids.contains(&user_uid) {
        return CensusOutcome::Other;
    }
    match exe {
        Some(path) => {
            if !path.is_absolute() || path.as_os_str().as_encoded_bytes().ends_with(b" (deleted)") {
                CensusOutcome::Uncertain
            } else if path == expected {
                CensusOutcome::Running
            } else {
                CensusOutcome::Other
            }
        }
        // Any live same-user task whose `/proc/<pid>/exe` cannot be read (e.g.
        // EACCES/EPERM on a nondumpable process) MUST preserve uncertainty.
        // Never use mutable `comm` (`prctl(PR_SET_NAME)`) to classify it as `Other`.
        None => CensusOutcome::Uncertain,
    }
}

pub(super) fn format_pidfd_error(
    action: &str,
    syscall: &str,
    error: &std::io::Error,
) -> CandidateError {
    match error.raw_os_error() {
        Some(errno) => CandidateError::new(
            "stop_uncertain",
            format!("{action} ({syscall} errno {errno}: {error})."),
        ),
        None => CandidateError::new("stop_uncertain", format!("{action} ({syscall}: {error}).")),
    }
}

/// Pure orchestration for Linux signal authorization: verifies procfs/syscall
/// view agreement, boot UUID, PID namespace inode, and durable 64-bit `pidfs`
/// incarnation proof before allowing `send_signal` to run.
pub(super) fn terminate_with<F>(
    recorded: &ProcessIdentity,
    binary: &Path,
    uid: u32,
    view: impl FnOnce() -> Result<ProcfsView, CandidateError>,
    pin: impl FnOnce(i32) -> Result<(F, Option<u64>), CandidateError>,
    observe_target: impl FnOnce(&F, i32) -> Result<ProcessIdentity, CandidateError>,
    send_signal: impl FnOnce(&F) -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    terminate_with_durability(
        recorded,
        binary,
        uid,
        cfg!(target_pointer_width = "64"),
        view,
        pin,
        observe_target,
        send_signal,
    )
}

#[allow(clippy::too_many_arguments)]
fn terminate_with_durability<F>(
    recorded: &ProcessIdentity,
    binary: &Path,
    uid: u32,
    pidfs_durable: bool,
    view: impl FnOnce() -> Result<ProcfsView, CandidateError>,
    pin: impl FnOnce(i32) -> Result<(F, Option<u64>), CandidateError>,
    observe_target: impl FnOnce(&F, i32) -> Result<ProcessIdentity, CandidateError>,
    send_signal: impl FnOnce(&F) -> Result<(), CandidateError>,
) -> Result<(), CandidateError> {
    if !pidfs_durable {
        return Err(CandidateError::new(
            "stop_uncertain",
            "Durable 64-bit Linux pidfs incarnation proof is unavailable on 32-bit kernels; refusing to signal.",
        ));
    }
    let view = view().map_err(|_| {
        CandidateError::new(
            "stop_uncertain",
            "Cannot confirm Linux procfs and syscall PID views agree; refusing to signal.",
        )
    })?;
    let Some(recorded_boot) = recorded
        .linux_boot_id
        .as_deref()
        .filter(|boot| valid_boot_id(boot))
    else {
        return Err(CandidateError::new(
            "stop_uncertain",
            "The retained Linux identity has no valid boot UUID; refusing to signal.",
        ));
    };
    let Some(recorded_ns) = recorded.linux_pid_ns_ino.filter(|&ino| ino > 0) else {
        return Err(CandidateError::new(
            "stop_uncertain",
            "The retained Linux identity has no PID namespace binding; refusing to signal.",
        ));
    };
    if recorded_ns != view.pid_ns_ino {
        return Err(CandidateError::new(
            "stop_uncertain",
            "The retained Linux identity belongs to a different PID namespace; refusing to signal.",
        ));
    }
    let Some(expected_pidfs_ino) = recorded.linux_pidfs_ino.filter(|&ino| ino > 0) else {
        return Err(CandidateError::new(
            "stop_uncertain",
            "The retained Linux identity lacks a pidfs incarnation discriminator; refusing to signal.",
        ));
    };
    if recorded_boot != view.boot_id {
        return Err(CandidateError::new(
            "process_identity_mismatch",
            "Provider PID, native start time, UID and exact executable must all match. No signal sent.",
        ));
    }
    let (pinned, pinned_pidfs_ino) = pin(recorded.pid)?;
    let Some(actual_pidfs_ino) = pinned_pidfs_ino.filter(|&ino| ino > 0) else {
        return Err(CandidateError::new(
            "stop_uncertain",
            "Kernel pidfs incarnation proof is unavailable for the pinned target; refusing to signal.",
        ));
    };
    if actual_pidfs_ino != expected_pidfs_ino {
        return Err(CandidateError::new(
            "process_identity_mismatch",
            "Pinned pidfs incarnation does not match retained receipt; refusing to signal.",
        ));
    }
    let observed = observe_target(&pinned, recorded.pid)?;
    verify(recorded, &observed, binary, uid)?;
    send_signal(&pinned)
}

#[cfg(target_os = "linux")]
pub(super) fn current_procfs_view() -> Result<ProcfsView, CandidateError> {
    let proc_c = std::ffi::CString::new("/proc").map_err(|_| unavailable())?;
    let mut fs_stat = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: `proc_c` is a valid NUL-terminated path and `fs_stat` is valid writable storage.
    if unsafe { libc::statfs(proc_c.as_ptr(), fs_stat.as_mut_ptr()) } != 0 {
        return Err(unavailable());
    }
    // SAFETY: `statfs` succeeded and initialized `fs_stat`.
    let fs_stat = unsafe { fs_stat.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    let proc_magic = fs_stat.f_type as u64;
    let self_pid = i32::try_from(std::process::id()).map_err(|_| unavailable())?;
    let proc_self_link = fs::read_link("/proc/self").map_err(io)?;
    let status_bytes = fs::read("/proc/self/status").map_err(io)?;
    let pid_ns_link = fs::read_link("/proc/self/ns/pid").map_err(io)?;
    let pid_ns_meta = fs::metadata("/proc/self/ns/pid").map_err(io)?;
    let boot_id_bytes = fs::read("/proc/sys/kernel/random/boot_id").map_err(io)?;
    verify_procfs_view_parts(
        proc_magic,
        self_pid,
        proc_self_link.as_os_str().as_bytes(),
        &status_bytes,
        pid_ns_link.as_os_str().as_bytes(),
        pid_ns_meta.ino(),
        &boot_id_bytes,
    )
}

#[cfg(target_os = "linux")]
pub(super) fn open_pidfd(pid: i32) -> Result<OwnedFd, std::io::Error> {
    if pid <= 1 {
        return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
    }
    // SAFETY: SYS_pidfd_open takes a pid and flags (0) and returns a new owned fd or -1.
    let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0_u32) };
    if descriptor < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: descriptor >= 0 is a freshly created, uniquely owned pidfd returned above.
    Ok(unsafe { OwnedFd::from_raw_fd(descriptor as i32) })
}

/// On 64-bit Linux 6.9+ (`fs/pidfs.c`), `pidfs` assigns a monotonic 64-bit inode
/// number per `struct pid` that is never recycled after inode eviction, making
/// `fstat(pidfd).st_ino` a durable incarnation discriminator across receipt-to-stop.
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub(super) fn pidfs_inode(fd: libc::c_int) -> Result<Option<u64>, CandidateError> {
    let mut fs_stat = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: `fd` is a live open pidfd and `fs_stat` is valid writable storage.
    if unsafe { libc::fstatfs(fd, fs_stat.as_mut_ptr()) } != 0 {
        return Err(unavailable());
    }
    // SAFETY: `fstatfs` succeeded and initialized `fs_stat`.
    let fs_stat = unsafe { fs_stat.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    let fs_type = fs_stat.f_type as u64;
    if fs_type != PID_FS_MAGIC {
        return Ok(None);
    }
    let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `fd` is a live open pidfd and `stat` is valid writable storage.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return Err(unavailable());
    }
    // SAFETY: `fstat` succeeded and initialized `stat`.
    let stat = unsafe { stat.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    let ino = stat.st_ino as u64;
    if ino == 0 {
        return Err(unavailable());
    }
    Ok(Some(ino))
}

/// On 32-bit Linux kernels, `pidfs` allocates 32-bit inode numbers on demand via
/// `idr` and returns them to the allocator on eviction, so `st_ino` is NOT
/// durable across dropping and reopening a pidfd. Fail closed by returning `None`.
#[cfg(all(target_os = "linux", not(target_pointer_width = "64")))]
pub(super) fn pidfs_inode(_fd: libc::c_int) -> Result<Option<u64>, CandidateError> {
    Ok(None)
}

#[cfg(target_os = "linux")]
fn verify_pidfd_target(fd: libc::c_int, pid: i32) -> Result<(), CandidateError> {
    let fdinfo = fs::read(format!("/proc/self/fdinfo/{fd}")).map_err(io)?;
    verify_fdinfo_pid(&fdinfo, pid)
}

/// Returns `Ok(true)` iff the Linux process `pidfd` is `POLLIN`-ready, which the
/// kernel sets only once the entire thread group has exited (not when a thread-
/// group leader alone called `pthread_exit` while worker threads remain alive).
#[cfg(target_os = "linux")]
pub(super) fn process_pidfd_exited(fd: libc::c_int) -> std::io::Result<bool> {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: `pfd` is a valid single-element pollfd pointing to a live open pidfd.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if (pfd.revents & libc::POLLNVAL) != 0 {
            return Err(std::io::Error::from_raw_os_error(libc::EBADF));
        }
        return Ok(rc > 0 && (pfd.revents & libc::POLLIN) != 0);
    }
}

#[cfg(target_os = "linux")]
pub(super) fn record_in_view(pid: i32, view: &ProcfsView) -> Result<Record, CandidateError> {
    if pid <= 1 {
        return Err(unavailable());
    }
    let directory = PathBuf::from(format!("/proc/{pid}"));
    let before = fs::metadata(&directory).map_err(io)?;
    let stat_bytes = fs::read(directory.join("stat")).map_err(io)?;
    let (comm, parent, ticks, leader_zombie) = stat_fields(&stat_bytes)?;
    let status_bytes = fs::read(directory.join("status")).map_err(io)?;
    let uids = parse_status_uids(&status_bytes)?;
    // SAFETY: sysconf(_SC_CLK_TCK) queries a static kernel clock tick constant with no pointer arguments.
    let frequency = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let frequency = u64::try_from(frequency)
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(unavailable)?;
    let start_micros = ticks
        .checked_mul(1_000_000)
        .map(|ticks| ticks / frequency)
        .filter(|value| *value > 0)
        .ok_or_else(unavailable)?;
    let after = fs::metadata(directory).map_err(io)?;
    if before.dev() != after.dev() || before.ino() != after.ino() {
        return Err(unavailable());
    }
    Ok(Record {
        comm,
        start_micros,
        boot_id: view.boot_id.clone(),
        pid_ns_ino: view.pid_ns_ino,
        uid: uids[1],
        uids,
        parent,
        leader_zombie,
    })
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn record(pid: i32) -> Result<Record, CandidateError> {
    let view = current_procfs_view()?;
    record_in_view(pid, &view)
}

#[cfg(target_os = "linux")]
pub(super) fn observe_incarnation(
    pid: i32,
    view: &ProcfsView,
) -> Result<ObservedIncarnation, CandidateError> {
    let pidfd = open_pidfd(pid).map_err(|_| unavailable())?;
    verify_pidfd_target(pidfd.as_raw_fd(), pid)?;
    let pidfs_ino = pidfs_inode(pidfd.as_raw_fd())?;
    let first = record_in_view(pid, view)?;
    let second = record_in_view(pid, view)?;
    if first != second {
        return Err(unavailable());
    }
    verify_pidfd_target(pidfd.as_raw_fd(), pid)?;
    let pidfd_exited = if first.leader_zombie {
        process_pidfd_exited(pidfd.as_raw_fd()).ok()
    } else {
        Some(false)
    };
    let linux_thread_group_exited = thread_group_exited_proven(first.leader_zombie, pidfd_exited);
    Ok(ObservedIncarnation {
        start_micros: first.start_micros,
        linux_thread_group_exited,
        pidfs_ino,
    })
}

#[cfg(target_os = "linux")]
fn observe_in_view(pid: i32, view: &ProcfsView) -> Result<ProcessIdentity, CandidateError> {
    observe_bound(pid, view, None)
}

/// During an in-place upgrade only the old daemon may still be executing
/// an unlinked file. Keep the descriptor in the requesting process. This
/// exception must never turn a persisted provider record into authority.
#[cfg(target_os = "linux")]
pub(super) fn observe_installation_daemon(
    pid: i32,
    image: &fs::File,
) -> Result<ProcessIdentity, CandidateError> {
    observe_bound(pid, &current_procfs_view()?, Some(image))
}

#[cfg(target_os = "linux")]
fn same_file(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.is_file() && b.is_file() && (a.dev(), a.ino()) == (b.dev(), b.ino())
}

#[cfg(target_os = "linux")]
fn installation_executable(
    image: &fs::File,
    proc_exe: &Path,
    reported: &Path,
) -> Result<PathBuf, CandidateError> {
    let pinned = image.metadata().map_err(io)?;
    if !same_file(&pinned, &fs::metadata(proc_exe).map_err(io)?) {
        return Err(unavailable());
    }
    let selected = std::env::current_exe().map_err(io)?;
    let active = fs::metadata("/proc/self/exe").map_err(io)?;
    if !same_file(&active, &fs::symlink_metadata(&selected).map_err(io)?) {
        return Err(unavailable());
    }
    let name = reported.as_os_str().as_bytes();
    if let Some(original) = name.strip_suffix(b" (deleted)") {
        // The suffix alone is not evidence. A live file may have that
        // literal name, and a hard link can still refer to the old image.
        if pinned.nlink() != 0
            || original != selected.as_os_str().as_bytes()
            || same_file(&pinned, &active)
        {
            return Err(unavailable());
        }
    } else if reported != selected || !same_file(&active, &pinned) {
        return Err(unavailable());
    }
    Ok(selected)
}

#[cfg(target_os = "linux")]
fn observe_bound(
    pid: i32,
    view: &ProcfsView,
    daemon: Option<&fs::File>,
) -> Result<ProcessIdentity, CandidateError> {
    let pidfd = open_pidfd(pid).map_err(|_| unavailable())?;
    verify_pidfd_target(pidfd.as_raw_fd(), pid)?;
    let pidfs_ino = pidfs_inode(pidfd.as_raw_fd())?;
    if process_pidfd_exited(pidfd.as_raw_fd()).map_err(io)? {
        return Err(unavailable());
    }
    let first = record_in_view(pid, view)?;
    let path = PathBuf::from(format!("/proc/{pid}/exe"));
    let mut executable = fs::read_link(&path).map_err(io)?;
    if let Some(image) = daemon {
        executable = installation_executable(image, &path, &executable)?;
    } else if executable.as_os_str().as_bytes().ends_with(b" (deleted)") {
        return Err(unavailable());
    }
    if !executable.is_absolute()
        || first != record_in_view(pid, view)?
        || process_pidfd_exited(pidfd.as_raw_fd()).map_err(io)?
    {
        return Err(unavailable());
    }
    verify_pidfd_target(pidfd.as_raw_fd(), pid)?;
    Ok(ProcessIdentity {
        pid,
        start_micros: first.start_micros,
        uid: first.uid,
        executable,
        linux_boot_id: Some(first.boot_id),
        linux_pid_ns_ino: Some(first.pid_ns_ino),
        linux_pidfs_ino: pidfs_ino,
    })
}

#[cfg(target_os = "linux")]
pub fn observe(pid: i32) -> Result<ProcessIdentity, CandidateError> {
    let view = current_procfs_view()?;
    observe_in_view(pid, &view)
}

#[cfg(target_os = "linux")]
pub(super) fn terminate(recorded: &ProcessIdentity, binary: &Path) -> Result<(), CandidateError> {
    // SAFETY: geteuid takes no arguments and has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let view = current_procfs_view()?;
    let view_for_observe = view.clone();
    terminate_with(
        recorded,
        binary,
        uid,
        || Ok(view),
        |pid| {
            let descriptor = open_pidfd(pid).map_err(|err| {
                format_pidfd_error("Cannot pin the provider signal target", "pidfd_open", &err)
            })?;
            verify_pidfd_target(descriptor.as_raw_fd(), pid)?;
            let pidfs_ino = pidfs_inode(descriptor.as_raw_fd())?;
            Ok((descriptor, pidfs_ino))
        },
        |descriptor, pid| {
            verify_pidfd_target(descriptor.as_raw_fd(), pid)?;
            observe_in_view(pid, &view_for_observe)
        },
        |descriptor| {
            // SAFETY: descriptor is a valid OwnedFd pinning the verified process; siginfo is null and flags is 0.
            if unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    descriptor.as_raw_fd(),
                    libc::SIGTERM,
                    std::ptr::null::<libc::siginfo_t>(),
                    0_u32,
                )
            } != 0
            {
                let err = std::io::Error::last_os_error();
                return Err(format_pidfd_error(
                    "Could not signal the pinned provider",
                    "pidfd_send_signal",
                    &err,
                ));
            }
            Ok(())
        },
    )
}

/// Returns `Ok(true)` ONLY if a pinned, fdinfo-verified process pidfd proves the
/// entire thread group has exited (or `pidfd_open` reports `ESRCH` / `alive` is
/// false after exit). Never treats `leader_zombie` alone as whole-process exit.
#[cfg(target_os = "linux")]
fn thread_group_exited_in_view(
    pid: i32,
    view: &ProcfsView,
    expected_record: &Record,
) -> Result<bool, CandidateError> {
    if !expected_record.leader_zombie {
        return Ok(false);
    }
    let pidfd = match open_pidfd(pid) {
        Ok(fd) => fd,
        Err(err) if err.raw_os_error() == Some(libc::ESRCH) => return Ok(true),
        Err(_) => return Ok(false),
    };
    if verify_pidfd_target(pidfd.as_raw_fd(), pid).is_err() {
        return Ok(!super::alive(pid)?);
    }
    let pidfd_exited = process_pidfd_exited(pidfd.as_raw_fd()).ok();
    if !thread_group_exited_proven(expected_record.leader_zombie, pidfd_exited) {
        return Ok(false);
    }
    match record_in_view(pid, view) {
        Ok(current) if current == *expected_record => Ok(true),
        Ok(_) => Ok(false),
        Err(_) => Ok(!super::alive(pid)?),
    }
}

#[cfg(target_os = "linux")]
fn inspect_census_pid(
    pid: i32,
    view: &ProcfsView,
    uid: u32,
    expected: &Path,
) -> Result<CensusOutcome, CandidateError> {
    let uncertain = || {
        CandidateError::new(
            "stop_uncertain",
            format!("Cannot establish provider process absence for Linux PID {pid}."),
        )
    };
    // Do NOT filter by `/proc/<pid>` directory ownership: Linux exposes a
    // nondumpable same-user process's directory as root-owned while its
    // effective UID remains the invoking user in `/proc/<pid>/status`.
    let first = match record_in_view(pid, view) {
        Ok(first) => first,
        Err(_) if !super::alive(pid)? => return Ok(CensusOutcome::Other),
        Err(_) => return Err(uncertain()),
    };
    if !first.uids.contains(&uid) {
        return Ok(CensusOutcome::Other);
    }
    // Do NOT skip `first.leader_zombie` alone: a thread-group leader that called
    // `pthread_exit` while worker threads remain alive reports stat state `Z`
    // even though the process is still running.
    let thread_group_exited = thread_group_exited_in_view(pid, view, &first)?;
    if thread_group_exited {
        return Ok(CensusOutcome::Other);
    }
    let exe = match fs::read_link(format!("/proc/{pid}/exe")) {
        Ok(path) => Some(path),
        Err(_) if !super::alive(pid)? => return Ok(CensusOutcome::Other),
        Err(_) => {
            if let Ok(current) = record_in_view(pid, view)
                && thread_group_exited_in_view(pid, view, &current)?
            {
                return Ok(CensusOutcome::Other);
            }
            None
        }
    };
    match classify_census_entry(
        first.uids,
        thread_group_exited,
        exe.as_deref(),
        uid,
        expected,
    ) {
        CensusOutcome::Running => {
            let observed = match observe_in_view(pid, view) {
                Ok(observed) => observed,
                Err(_) if !super::alive(pid)? => return Ok(CensusOutcome::Other),
                Err(_) => return Err(uncertain()),
            };
            verify(&observed, &observe_in_view(pid, view)?, expected, uid)?;
            if first != record_in_view(pid, view)? {
                return Err(uncertain());
            }
            Ok(CensusOutcome::Running)
        }
        CensusOutcome::Other => match record_in_view(pid, view) {
            Ok(second) if second == first => Ok(CensusOutcome::Other),
            Ok(_) => Err(uncertain()),
            Err(_) if !super::alive(pid)? => Ok(CensusOutcome::Other),
            Err(_) => Err(uncertain()),
        },
        CensusOutcome::Uncertain => {
            if !super::alive(pid)? {
                return Ok(CensusOutcome::Other);
            }
            Ok(CensusOutcome::Uncertain)
        }
    }
}

#[cfg(target_os = "linux")]
pub fn executable_running(binary: &Path) -> Result<bool, CandidateError> {
    let view = current_procfs_view()?;
    // SAFETY: geteuid takes no arguments and has no preconditions.
    let uid = unsafe { libc::geteuid() };
    // A never-installed or unlinked provider still needs the full census. In particular,
    // a same-user process with a deleted executable must retain uncertainty below.
    let expected = match binary.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && binary.is_absolute() => {
            binary.to_path_buf()
        }
        Err(error) => return Err(io(error)),
    };
    let mut first_uncertain: Option<CandidateError> = None;
    for entry in fs::read_dir("/proc").map_err(io)? {
        let entry = entry.map_err(io)?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|value| value.parse::<i32>().ok())
        else {
            continue;
        };
        if pid <= 1 || pid == std::process::id() as i32 {
            continue;
        }
        match inspect_census_pid(pid, &view, uid, &expected) {
            Ok(CensusOutcome::Running) => return Ok(true),
            Ok(CensusOutcome::Other) => continue,
            Ok(CensusOutcome::Uncertain) => {
                first_uncertain.get_or_insert_with(|| {
                    CandidateError::new(
                        "stop_uncertain",
                        format!("Cannot establish provider process absence for Linux PID {pid}."),
                    )
                });
            }
            Err(err) if err.code == "stop_uncertain" => {
                first_uncertain.get_or_insert(err);
            }
            Err(err) => return Err(err),
        }
    }
    if let Some(err) = first_uncertain {
        return Err(err);
    }
    Ok(false)
}

/// Linux reports RSS, not Mach physical footprint. The legacy footprint field
/// aliases RSS here and must not be compared as the same metric across hosts.
#[cfg(target_os = "linux")]
pub fn memory_usage(pid: i32) -> Result<MemoryUsage, CandidateError> {
    let view = current_procfs_view()?;
    let first = record_in_view(pid, &view)?;
    let status = fs::read(format!("/proc/{pid}/status")).map_err(io)?;
    let kib = parse_status_vm_rss_kib(&status)?;
    if first != record_in_view(pid, &view)? {
        return Err(unavailable());
    }
    let bytes = kib.checked_mul(1024).ok_or_else(unavailable)?;
    Ok(MemoryUsage {
        resident_bytes: bytes,
        physical_footprint_bytes: bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn daemon_replacement_requires_a_held_inode_and_the_running_installation() {
        let own = std::env::current_exe().unwrap();
        let proc = Path::new("/proc/self/exe");
        let current = fs::File::open(proc).unwrap();
        assert_eq!(installation_executable(&current, proc, &own).unwrap(), own);
        let mut suffix = own.as_os_str().to_os_string();
        suffix.push(" (deleted)");
        let deleted = PathBuf::from(suffix);
        // A suffix on its own cannot relabel a live executable.
        assert!(installation_executable(&current, proc, &deleted).is_err());
        let dir = std::env::temp_dir().join(format!("detached-daemon-file-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("hack");
        let old = fs::File::create_new(&path).unwrap();
        let held = PathBuf::from(format!("/proc/self/fd/{}", old.as_raw_fd()));
        assert!(installation_executable(&old, &held, &deleted).is_err());
        fs::remove_file(&path).unwrap();
        assert!(installation_executable(&current, &held, &deleted).is_err());
        assert!(
            installation_executable(&old, &held, Path::new("/elsewhere/hack (deleted)")).is_err()
        );
        assert_eq!(installation_executable(&old, &held, &deleted).unwrap(), own);
        fs::remove_dir(&dir).unwrap();
    }

    use std::path::PathBuf;

    fn sample_linux_identity(pidfs_ino: Option<u64>) -> ProcessIdentity {
        ProcessIdentity {
            pid: 4242,
            start_micros: 123_456,
            uid: 1000,
            executable: PathBuf::from("/usr/bin/smolvm"),
            linux_boot_id: Some("11111111-2222-3333-4444-555555555555".into()),
            linux_pid_ns_ino: Some(4_026_531_836),
            linux_pidfs_ino: pidfs_ino,
        }
    }

    #[test]
    fn stat_comm_may_contain_spaces_parentheses_and_non_utf8_bytes() {
        let mut fields = vec!["S", "123"];
        fields.extend(std::iter::repeat_n("0", 17));
        fields.push("456");
        let mut raw = b"99 (a ) \xff tricky name) ".to_vec();
        raw.extend_from_slice(fields.join(" ").as_bytes());
        let (comm, parent, start, zombie) = stat_fields(&raw).unwrap();
        assert_eq!(comm, b"a ) \xff tricky name");
        assert_eq!((parent, start, zombie), (123, 456, false));

        // Reject unknown state tokens and malformed stat records.
        let mut bad_state = b"99 (ok) ? 123 ".to_vec();
        bad_state.extend_from_slice(
            std::iter::repeat_n("0", 17)
                .chain(std::iter::once("456"))
                .collect::<Vec<_>>()
                .join(" ")
                .as_bytes(),
        );
        assert!(stat_fields(&bad_state).is_err());
        assert!(stat_fields(b"bad stat").is_err());
    }

    #[test]
    fn status_parsers_tolerate_non_utf8_name_and_reject_duplicates() {
        let status = b"Name:\tbad\xffname\nPid:\t42\nNSpid:\t42\nUid:\t1000\t1000\t1000\t1000\nVmRSS:\t 2048 kB\n";
        assert_eq!(parse_status_uids(status).unwrap(), [1000, 1000, 1000, 1000]);
        assert_eq!(parse_status_vm_rss_kib(status).unwrap(), 2048);
        assert_eq!(parse_status_pid_and_nspid(status).unwrap(), (42, vec![42]));

        assert!(parse_status_uids(b"Uid:\t1000\t1000\t1000\t1000\nUid:\t0\t0\t0\t0\n").is_err());
        assert!(parse_status_vm_rss_kib(b"VmRSS:\t 100 kB\nVmRSS:\t 200 kB\n").is_err());
        assert!(parse_status_vm_rss_kib(b"VmRSS:\t 100 MB\n").is_err());
    }

    #[test]
    fn procfs_view_validation_rejects_mismatched_pid_namespace_and_non_procfs() {
        let valid_status = b"Name:\tbad\xffname\nPid:\t42\nNSpid:\t42\n";
        let boot = b"11111111-2222-3333-4444-555555555555\n";
        let view = verify_procfs_view_parts(
            PROC_SUPER_MAGIC,
            42,
            b"42",
            valid_status,
            b"pid:[4026531836]",
            4_026_531_836,
            boot,
        )
        .unwrap();
        assert_eq!(view.pid_ns_ino, 4_026_531_836);

        // Non-procfs filesystem magic is rejected.
        assert!(
            verify_procfs_view_parts(
                0x0102_1994,
                42,
                b"42",
                valid_status,
                b"pid:[4026531836]",
                4_026_531_836,
                boot,
            )
            .is_err()
        );
        // `/proc/self` showing a parent namespace's PID numbering is rejected.
        assert!(
            verify_procfs_view_parts(
                PROC_SUPER_MAGIC,
                42,
                b"9999",
                valid_status,
                b"pid:[4026531836]",
                4_026_531_836,
                boot,
            )
            .is_err()
        );
        // Nested namespace where PID numbers coincidentally match still shows 2 NSpid entries.
        let nested_status = b"Name:\ttest\nPid:\t42\nNSpid:\t42\t42\n";
        assert!(
            verify_procfs_view_parts(
                PROC_SUPER_MAGIC,
                42,
                b"42",
                nested_status,
                b"pid:[4026531836]",
                4_026_531_836,
                boot,
            )
            .is_err()
        );
        // Mismatched `ns/pid` symlink vs stat inode is rejected.
        assert!(
            verify_procfs_view_parts(
                PROC_SUPER_MAGIC,
                42,
                b"42",
                valid_status,
                b"pid:[4026531836]",
                4_026_531_837,
                boot,
            )
            .is_err()
        );
        // fdinfo check enforces matching Pid and a single unambiguous NSpid entry.
        assert!(verify_fdinfo_pid(b"Pid:\t42\nNSpid:\t42\n", 42).is_ok());
        assert!(verify_fdinfo_pid(b"Pid:\t99\nNSpid:\t99\n", 42).is_err());
        assert!(verify_fdinfo_pid(b"Pid:\t42\nNSpid:\t42\t42\n", 42).is_err());
        // Missing, duplicate, malformed, empty, or non-UTF-8 NSpid must all fail closed.
        for bad_fdinfo in [
            &b"Pid:\t42\n"[..],
            &b"Pid:\t42\nNSpid:\t42\nNSpid:\t42\n"[..],
            &b"Pid:\t42\nNSpid:\tabc\n"[..],
            &b"Pid:\t42\nNSpid:\t\n"[..],
            &b"Pid:\t42\nNSpid:\t\xff\n"[..],
        ] {
            assert!(
                verify_fdinfo_pid(bad_fdinfo, 42).is_err(),
                "expected fdinfo error for {bad_fdinfo:?}"
            );
        }
    }

    #[test]
    fn census_preserves_uncertainty_for_nondumpable_same_user_task() {
        let expected = Path::new("/opt/hack/bin/smolvm-provider-bin");
        // Whole-process exit requires BOTH stat state 'Z' AND pidfd POLLIN.
        // Leader state 'Z' alone (e.g. pthread_exit with live worker threads) or
        // failed/unavailable pidfd polling MUST NOT prove whole-process exit.
        assert!(thread_group_exited_proven(true, Some(true)));
        assert!(!thread_group_exited_proven(true, Some(false)));
        assert!(!thread_group_exited_proven(true, None));
        assert!(!thread_group_exited_proven(false, Some(true)));
        assert!(!thread_group_exited_proven(false, Some(false)));

        // Nondumpable same-user process: `/proc/<pid>/exe` is unreadable (`None`),
        // credentials come from `/proc/<pid>/status` (`Uid:`). Even if the task
        // renamed its mutable `comm` via `prctl(PR_SET_NAME)`, absence MUST stay
        // uncertain rather than trusting `comm` to classify it as `Other`.
        assert_eq!(
            classify_census_entry([1000, 1000, 1000, 1000], false, None, 1000, expected),
            CensusOutcome::Uncertain
        );
        // Zombie thread-group leader whose thread group has NOT exited
        // (`thread_group_exited = false`): must still inspect `exe` (Running if
        // matching, Uncertain if unreadable) and never skip as `Other`.
        assert_eq!(
            classify_census_entry(
                [1000, 1000, 1000, 1000],
                thread_group_exited_proven(true, Some(false)),
                Some(expected),
                1000,
                expected
            ),
            CensusOutcome::Running
        );
        assert_eq!(
            classify_census_entry(
                [1000, 1000, 1000, 1000],
                thread_group_exited_proven(true, Some(false)),
                None,
                1000,
                expected
            ),
            CensusOutcome::Uncertain
        );
        // Confirmed whole-process exit (`thread_group_exited = true`) is ruled out
        // even when `/proc/<pid>/exe` is unreadable.
        assert_eq!(
            classify_census_entry(
                [1000, 1000, 1000, 1000],
                thread_group_exited_proven(true, Some(true)),
                None,
                1000,
                expected
            ),
            CensusOutcome::Other
        );
        // Different user's task is ruled out even when `/proc/<pid>/exe` is unreadable.
        assert_eq!(
            classify_census_entry([0, 0, 0, 0], false, None, 1000, expected),
            CensusOutcome::Other
        );
        // Readable different executable is ruled out.
        assert_eq!(
            classify_census_entry(
                [1000, 1000, 1000, 1000],
                false,
                Some(Path::new("/usr/bin/sleep")),
                1000,
                expected,
            ),
            CensusOutcome::Other
        );
        // Deleted same-user executable preserves uncertainty.
        assert_eq!(
            classify_census_entry(
                [1000, 1000, 1000, 1000],
                false,
                Some(Path::new("/opt/hack/bin/smolvm-provider-bin (deleted)")),
                1000,
                expected,
            ),
            CensusOutcome::Uncertain
        );
        // Exact executable match reports running.
        assert_eq!(
            classify_census_entry(
                [1000, 1000, 1000, 1000],
                false,
                Some(expected),
                1000,
                expected,
            ),
            CensusOutcome::Running
        );
    }

    #[test]
    fn terminate_rejects_same_tick_pid_reuse_missing_pidfs_and_mismatched_views() {
        let recorded = sample_linux_identity(Some(7001));
        let view = ProcfsView {
            boot_id: recorded.linux_boot_id.clone().unwrap(),
            pid_ns_ino: recorded.linux_pid_ns_ino.unwrap(),
        };
        let binary = &recorded.executable;

        // On 32-bit Linux kernels, pidfs inode numbers are allocated via `idr`
        // and recycled on eviction, so signaling MUST fail closed before pinning.
        let mut signaled = false;
        let err = terminate_with_durability(
            &recorded,
            binary,
            1000,
            false,
            || panic!("view must not run when 64-bit pidfs durability is absent"),
            |_| panic!("pin must not run when 64-bit pidfs durability is absent"),
            |_: &(), _| panic!("observe must not run when 64-bit pidfs durability is absent"),
            |_| {
                signaled = true;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "stop_uncertain");
        assert!(!signaled);

        // Same boot, PID, start tick, UID, PID namespace, and executable — differing ONLY
        // by pidfs incarnation inode (same-tick PID reuse) MUST refuse without signaling.
        let replacement = sample_linux_identity(Some(7002));
        assert!(verify(&recorded, &replacement, binary, 1000).is_err());
        let err = terminate_with_durability(
            &recorded,
            binary,
            1000,
            true,
            || Ok(view.clone()),
            |_| Ok(((), Some(7002))),
            |_, _| Ok(replacement.clone()),
            |_| {
                signaled = true;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "process_identity_mismatch");
        assert!(!signaled);

        // Receipt missing `linux_pidfs_ino` refuses to signal.
        let legacy_no_pidfs = sample_linux_identity(None);
        let err = terminate_with_durability(
            &legacy_no_pidfs,
            binary,
            1000,
            true,
            || Ok(view.clone()),
            |_| Ok(((), Some(7001))),
            |_, _| Ok(recorded.clone()),
            |_| {
                signaled = true;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "stop_uncertain");
        assert!(!signaled);

        // Kernel without pidfs (`None` from fstatfs) refuses to signal.
        let err = terminate_with_durability(
            &recorded,
            binary,
            1000,
            true,
            || Ok(view.clone()),
            |_| Ok(((), None)),
            |_, _| Ok(recorded.clone()),
            |_| {
                signaled = true;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "stop_uncertain");
        assert!(!signaled);

        // Mismatched procfs/syscall PID view refuses to signal.
        let err = terminate_with_durability(
            &recorded,
            binary,
            1000,
            true,
            || Err(unavailable()),
            |_| panic!("pin must not run when procfs view disagrees"),
            |_: &(), _| panic!("observe must not run when procfs view disagrees"),
            |_| {
                signaled = true;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "stop_uncertain");
        assert!(!signaled);

        // Cross-namespace receipt refuses to signal.
        let mut other_ns = recorded.clone();
        other_ns.linux_pid_ns_ino = Some(view.pid_ns_ino + 1);
        let err = terminate_with_durability(
            &other_ns,
            binary,
            1000,
            true,
            || Ok(view.clone()),
            |_| panic!("pin must not run for cross-namespace receipt"),
            |_: &(), _| panic!("observe must not run for cross-namespace receipt"),
            |_| {
                signaled = true;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "stop_uncertain");
        assert!(!signaled);

        // Exact matching identity signals the pinned target on 64-bit targets.
        let result = terminate_with(
            &recorded,
            binary,
            1000,
            || Ok(view.clone()),
            |_| Ok(((), Some(7001))),
            |_, _| Ok(recorded.clone()),
            |_| {
                signaled = true;
                Ok(())
            },
        );
        if cfg!(target_pointer_width = "64") {
            result.unwrap();
            assert!(signaled);
        } else {
            assert_eq!(result.unwrap_err().code, "stop_uncertain");
            assert!(!signaled);
        }

        // pidfd errno diagnostics preserve exact OS errno (e.g., ESRCH vs ENOSYS).
        let esrch = format_pidfd_error(
            "Cannot pin the provider signal target",
            "pidfd_open",
            &std::io::Error::from_raw_os_error(libc::ESRCH),
        );
        assert_eq!(esrch.code, "stop_uncertain");
        assert!(esrch.message.contains(&format!("errno {}", libc::ESRCH)));
        let enosys = format_pidfd_error(
            "Could not signal the pinned provider",
            "pidfd_send_signal",
            &std::io::Error::from_raw_os_error(libc::ENOSYS),
        );
        assert_eq!(enosys.code, "stop_uncertain");
        assert!(enosys.message.contains(&format!("errno {}", libc::ENOSYS)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn observes_current_process_and_refuses_changed_birth() {
        let observed = observe(std::process::id() as i32).unwrap();
        assert_eq!(
            observed.executable,
            std::env::current_exe().unwrap().canonicalize().unwrap()
        );
        assert!(observed.start_micros > 0);
        assert!(observed.linux_pid_ns_ino.is_some_and(|ino| ino > 0));
        let mut changed = observed.clone();
        changed.start_micros += 1;
        assert!(verify(&changed, &observed, &observed.executable, observed.uid).is_err());
        assert!(memory_usage(observed.pid).unwrap().resident_bytes > 0);
        assert!(observe(1).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn boot_and_namespace_binding_survives_serialization_and_legacy_records_stay_uncertain() {
        let observed = observe(std::process::id() as i32).unwrap();
        let encoded = serde_json::to_vec(&observed).unwrap();
        let retained: ProcessIdentity = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(observed, retained);
        assert!(!super::super::incarnation_gone(&retained).unwrap());

        let mut legacy = retained.clone();
        legacy.linux_boot_id = None;
        assert!(super::super::incarnation_gone(&legacy).is_err());
        assert!(verify(&legacy, &observed, &observed.executable, observed.uid).is_err());

        let mut missing_ns = retained.clone();
        missing_ns.linux_pid_ns_ino = None;
        assert!(super::super::incarnation_gone(&missing_ns).is_err());
        assert!(verify(&missing_ns, &observed, &observed.executable, observed.uid).is_err());

        let mut foreign_ns = retained.clone();
        foreign_ns.linux_pid_ns_ino = Some(retained.linux_pid_ns_ino.unwrap() + 1);
        assert!(super::super::incarnation_gone(&foreign_ns).is_err());
        assert!(verify(&foreign_ns, &observed, &observed.executable, observed.uid).is_err());

        let mut previous_boot = retained;
        previous_boot.linux_boot_id = Some("00000000-0000-0000-0000-000000000000".into());
        assert!(super::super::incarnation_gone(&previous_boot).unwrap());
        for invalid in ["", "truncated", "AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA"] {
            previous_boot.linux_boot_id = Some(invalid.into());
            assert!(super::super::incarnation_gone(&previous_boot).is_err());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn missing_provider_still_scans_for_unlinked_executables() {
        let scratch = crate::private_test_root(&std::env::temp_dir(), "hack-linux-unlinked");
        struct Cleanup {
            dir: PathBuf,
            child: Option<std::process::Child>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(mut child) = self.child.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                let _ = fs::remove_dir_all(&self.dir);
            }
        }
        let mut cleanup = Cleanup {
            dir: scratch.clone(),
            child: None,
        };
        // Ubuntu 26.04 ships a multicall coreutils binary. Keep the sleep
        // basename so it sleeps instead of rejecting an unknown command.
        let binary = scratch.join("sleep");
        assert!(!executable_running(&binary).unwrap());
        // Copy the executable so unlinking it leaves a live, deleted ELF.
        fs::copy("/bin/sleep", &binary).unwrap();
        let child = cleanup.child.insert(
            std::process::Command::new(&binary)
                .arg("30")
                .spawn()
                .unwrap(),
        );
        assert!(executable_running(&binary).unwrap());
        fs::remove_file(&binary).unwrap();
        assert_eq!(
            executable_running(&binary).unwrap_err().code,
            "stop_uncertain"
        );
        // A different, never-installed path must not bypass the census either.
        assert_eq!(
            executable_running(&scratch.join("never/installed"))
                .unwrap_err()
                .code,
            "stop_uncertain"
        );
        assert!(child.try_wait().unwrap().is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "subprocess fixture invoked by executable_running_does_not_report_false_absence_for_nondumpable_owned_child"]
    fn nondumpable_child_fixture() {
        use std::io::{Read, Write};
        let ready = PathBuf::from(
            std::env::var_os("HACK_NONDUMPABLE_READY_FILE")
                .expect("HACK_NONDUMPABLE_READY_FILE must be set"),
        );
        // Rename both the calling thread (`PR_SET_NAME`) and the thread-group
        // leader (`/proc/self/comm`, which `/proc/<pid>/stat` reports even if
        // libtest runs on a worker thread) BEFORE setting `PR_SET_DUMPABLE=0`.
        // SAFETY: PR_SET_NAME takes a NUL-terminated <= 15-byte thread name.
        assert_eq!(
            unsafe { libc::prctl(libc::PR_SET_NAME, c"renamed-child".as_ptr(), 0, 0, 0) },
            0
        );
        fs::OpenOptions::new()
            .write(true)
            .open("/proc/self/comm")
            .unwrap()
            .write_all(b"renamed-child")
            .unwrap();
        // SAFETY: PR_SET_DUMPABLE with arg2=0 marks the current process nondumpable.
        assert_eq!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) }, 0);
        let temp = ready.with_extension("tmp");
        fs::write(&temp, b"ready\n").unwrap();
        fs::rename(&temp, &ready).unwrap();
        let mut buf = [0u8; 1];
        let _ = std::io::stdin().read(&mut buf);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn executable_running_does_not_report_false_absence_for_nondumpable_owned_child() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let scratch = crate::private_test_root(&std::env::temp_dir(), "hack-linux-nd");
        struct Cleanup {
            dir: PathBuf,
            child: Option<std::process::Child>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(mut child) = self.child.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                let _ = fs::remove_dir_all(&self.dir);
            }
        }
        // Install cleanup guard immediately so scratch dir and child are always cleaned up on panic.
        let mut guard = Cleanup {
            dir: scratch.clone(),
            child: None,
        };
        let copy = scratch.join(format!("hnd{:x}", std::process::id()));
        let ready = scratch.join("ready");
        fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
        fs::set_permissions(&copy, fs::Permissions::from_mode(0o700)).unwrap();

        let baseline = executable_running(&copy);
        let child = Command::new(&copy)
            .args([
                "--ignored",
                "--exact",
                "provider::identity::linux::tests::nondumpable_child_fixture",
                "--test-threads=1",
                "--nocapture",
            ])
            .env("HACK_NONDUMPABLE_READY_FILE", &ready)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        // Attach child to the RAII guard immediately after spawn, before any fallible wait or assertion.
        guard.child = Some(child);

        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            if let Some(status) = guard.child.as_mut().unwrap().try_wait().unwrap() {
                panic!("nondumpable child fixture exited before signaling readiness: {status}");
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for nondumpable child fixture readiness"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        let child_pid = i32::try_from(guard.child.as_ref().unwrap().id()).unwrap();
        // Confirm the child renamed its thread-group leader `comm` to an unrelated name.
        assert_eq!(record(child_pid).unwrap().comm, b"renamed-child");

        let view = current_procfs_view().unwrap();
        // SAFETY: geteuid takes no arguments and has no preconditions.
        let uid = unsafe { libc::geteuid() };
        let expected = copy.canonicalize().unwrap();
        // Probe `/proc/<child>/exe` directly instead of assuming root implies ptrace capability.
        let exe_readable = fs::read_link(format!("/proc/{child_pid}/exe")).is_ok();
        let single_pid = inspect_census_pid(child_pid, &view, uid, &expected).unwrap();
        let outcome = executable_running(&copy);

        if exe_readable {
            assert_eq!(
                single_pid,
                CensusOutcome::Running,
                "readable nondumpable child exe must classify as Running"
            );
            assert!(
                matches!(outcome, Ok(true)),
                "census with readable child exe must see it running: {outcome:?}"
            );
        } else {
            assert_eq!(
                single_pid,
                CensusOutcome::Uncertain,
                "unreadable nondumpable same-user child must classify as Uncertain even after PR_SET_NAME"
            );
            let err = outcome.expect_err(
                "census must preserve uncertainty for a live nondumpable same-user child, never Ok(false)",
            );
            assert_eq!(err.code, "stop_uncertain");
        }

        if let Some(mut child) = guard.child.take() {
            drop(child.stdin.take());
            let _ = child.wait();
        }
        assert!(!super::super::alive(child_pid).unwrap());
        if baseline.is_ok() {
            assert!(!executable_running(&copy).unwrap());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "subprocess fixture invoked by zombie_leader_with_live_worker_is_not_gone_or_skipped"]
    fn zombie_leader_child_fixture() {
        use std::io::Read;
        let ready = PathBuf::from(
            std::env::var_os("HACK_ZOMBIE_LEADER_READY_FILE")
                .expect("HACK_ZOMBIE_LEADER_READY_FILE must be set"),
        );
        // Step 1: signal readiness while the thread-group leader is still live so
        // the parent can capture a real `ProcessIdentity` receipt via `observe()`.
        let temp = ready.with_extension("tmp");
        fs::write(&temp, b"ready\n").unwrap();
        fs::rename(&temp, &ready).unwrap();

        // Wait for the parent's 1-byte trigger before exiting the thread-group leader.
        let mut trigger = [0u8; 1];
        std::io::stdin().read_exact(&mut trigger).unwrap();

        let wait_for_stdin_eof_and_exit = || -> ! {
            let mut buf = [0u8; 1];
            loop {
                match std::io::stdin().read(&mut buf) {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            // SAFETY: terminates the entire thread group cleanly with status 0.
            unsafe { libc::_exit(0) };
        };

        let pid = i32::try_from(std::process::id()).unwrap();
        // SAFETY: SYS_gettid takes no arguments and returns the calling thread's kernel TID.
        let tid = unsafe { libc::syscall(libc::SYS_gettid) } as i32;
        if tid == pid {
            std::thread::spawn(move || {
                wait_for_stdin_eof_and_exit();
            });
            // SAFETY: exits only the main thread while the worker keeps the thread group alive.
            unsafe { libc::pthread_exit(std::ptr::null_mut()) };
        }

        // libtest executes tests on a worker thread (tid != pid): direct an
        // async-signal-safe SYS_exit(0) to the thread-group leader so `/proc/<pid>/stat`
        // enters state `Z` while this worker thread keeps the process alive.
        extern "C" fn exit_calling_thread(_sig: libc::c_int) {
            // SAFETY: SYS_exit terminates ONLY the calling kernel thread (not the
            // thread group) and is async-signal-safe.
            unsafe {
                libc::syscall(libc::SYS_exit, 0_i32);
            }
        }
        // SAFETY: zero-initializing a C POD struct, setting SIGUSR1 handler, and
        // delivering SIGUSR1 to our own thread-group leader (`tgkill(pid, pid, SIGUSR1)`).
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = exit_calling_thread as *const () as libc::sighandler_t;
            assert_eq!(libc::sigemptyset(&mut sa.sa_mask), 0);
            assert_eq!(libc::sigaction(libc::SIGUSR1, &sa, std::ptr::null_mut()), 0);
            assert_eq!(libc::syscall(libc::SYS_tgkill, pid, pid, libc::SIGUSR1), 0);
        }
        wait_for_stdin_eof_and_exit();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn zombie_leader_with_live_worker_is_not_gone_or_skipped() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let scratch = crate::private_test_root(&std::env::temp_dir(), "hack-linux-zl");
        struct Cleanup {
            dir: PathBuf,
            child: Option<std::process::Child>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(mut child) = self.child.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                let _ = fs::remove_dir_all(&self.dir);
            }
        }
        // Install cleanup guard immediately so scratch dir and child are always cleaned up on panic.
        let mut guard = Cleanup {
            dir: scratch.clone(),
            child: None,
        };
        let copy = scratch.join(format!("hzl{:x}", std::process::id()));
        let ready = scratch.join("ready");
        fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
        fs::set_permissions(&copy, fs::Permissions::from_mode(0o700)).unwrap();

        let baseline = executable_running(&copy);
        let child = Command::new(&copy)
            .args([
                "--ignored",
                "--exact",
                "provider::identity::linux::tests::zombie_leader_child_fixture",
                "--nocapture",
            ])
            .env("HACK_ZOMBIE_LEADER_READY_FILE", &ready)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        // Attach child to the RAII guard immediately after spawn, before any fallible wait or assertion.
        guard.child = Some(child);

        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            if let Some(status) = guard.child.as_mut().unwrap().try_wait().unwrap() {
                panic!("zombie-leader child fixture exited before signaling readiness: {status}");
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for zombie-leader child fixture readiness"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        // Capture the ProcessIdentity receipt while the thread-group leader is still live.
        let child_pid = i32::try_from(guard.child.as_ref().unwrap().id()).unwrap();
        let pidfd = open_pidfd(child_pid).unwrap();
        assert!(!record(child_pid).unwrap().leader_zombie);
        let recorded = super::super::observe(child_pid).unwrap();
        assert!(!super::super::provider_gone(&recorded).unwrap());

        // Trigger the child's thread-group leader to exit while its worker thread stays alive.
        {
            let stdin = guard.child.as_mut().unwrap().stdin.as_mut().unwrap();
            stdin.write_all(b"z").unwrap();
            stdin.flush().unwrap();
        }

        let leader_deadline = Instant::now() + Duration::from_secs(5);
        while !record(child_pid).is_ok_and(|rec| rec.leader_zombie) {
            if let Some(status) = guard.child.as_mut().unwrap().try_wait().unwrap() {
                panic!("zombie-leader child fixture exited before leader entered Z: {status}");
            }
            assert!(
                Instant::now() < leader_deadline,
                "timed out waiting for thread-group leader to enter state Z"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        // Leader is `Z` while the worker thread is still alive: pidfd MUST NOT be POLLIN-ready.
        assert!(record(child_pid).unwrap().leader_zombie);
        assert!(!process_pidfd_exited(pidfd.as_raw_fd()).unwrap());
        assert!(
            !super::super::provider_gone(&recorded).unwrap(),
            "zombie thread-group leader with a live worker thread must NOT be reported gone"
        );
        assert!(
            !super::super::incarnation_gone(&recorded).unwrap(),
            "zombie thread-group leader with a live worker thread must NOT have incarnation gone"
        );

        let view = current_procfs_view().unwrap();
        // SAFETY: geteuid takes no arguments and has no preconditions.
        let uid = unsafe { libc::geteuid() };
        let expected = copy.canonicalize().unwrap();
        // On Linux, `/proc/<pid>/exe` typically returns `ENOENT` once the leader calls
        // `exit_mm()`, even while worker threads keep running. Census must preserve
        // uncertainty (or classify Running if `exe` remains readable) — never `Other`/`Ok(false)`.
        let exe_readable = fs::read_link(format!("/proc/{child_pid}/exe")).is_ok();
        let single_pid = inspect_census_pid(child_pid, &view, uid, &expected).unwrap();
        let outcome = executable_running(&copy);
        if exe_readable {
            assert_eq!(
                single_pid,
                CensusOutcome::Running,
                "zombie leader with live worker and readable exe must classify as Running"
            );
            assert!(
                matches!(outcome, Ok(true)),
                "executable_running must report Ok(true) when exe is readable: {outcome:?}"
            );
        } else {
            assert_eq!(
                single_pid,
                CensusOutcome::Uncertain,
                "zombie leader with live worker and unreadable exe must preserve Uncertain, never Other"
            );
            let err = outcome.expect_err(
                "executable_running must preserve uncertainty while worker thread is alive, never Ok(false)",
            );
            assert_eq!(err.code, "stop_uncertain");
        }

        // Close stdin so the worker calls `_exit(0)`, leaving a true unreaped whole-process zombie.
        drop(guard.child.as_mut().unwrap().stdin.take());
        let exit_deadline = Instant::now() + Duration::from_secs(5);
        while !process_pidfd_exited(pidfd.as_raw_fd()).unwrap() {
            assert!(
                Instant::now() < exit_deadline,
                "timed out waiting for whole thread group to exit"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(super::super::alive(child_pid).unwrap());
        assert!(
            super::super::provider_gone(&recorded).unwrap(),
            "true unreaped whole-process zombie must be reported gone"
        );
        assert_eq!(
            inspect_census_pid(child_pid, &view, uid, &expected).unwrap(),
            CensusOutcome::Other,
            "true unreaped whole-process zombie must be ruled out in census"
        );

        if let Some(mut child) = guard.child.take() {
            let status = child.wait().unwrap();
            assert!(status.success(), "zombie-leader child failed: {status}");
        }
        assert!(!super::super::alive(child_pid).unwrap());
        assert!(super::super::provider_gone(&recorded).unwrap());
        if baseline.is_ok() {
            assert!(!executable_running(&copy).unwrap());
        }
    }
}
