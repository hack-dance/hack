//! Direct OCI container execution inside the guest on EROFS + OverlayFS (`CAP_CONTAINER`).
//!
//! Replaces `dockerd`/`containerd` for direct microVM container execution using pure Rust
//! and Linux syscalls:
//! 1. Mounts each attached virtio-blk EROFS layer read-only (`MS_RDONLY`).
//! 2. Mounts an in-memory `tmpfs` writable layer + `overlay` merged rootfs.
//! 3. Attaches a cgroup v2 leaf with optional `memory.max` and `cgroup.freeze` support.
//! 4. Isolates the container process in fresh `PID`, `MNT`, `UTS`, and `IPC` namespaces via
//!    double-`fork()` + `unshare(...)` so the container command runs as PID 1 inside its own
//!    PID namespace with its own `/proc` and `/dev/{null,zero,full,random,urandom}`, while
//!    sharing the guest loopback network namespace (`127.0.0.1`).
//! 5. Supports both ephemeral one-shot `ContainerRun` and persistent multi-service containers
//!    (`ContainerStart`, `ContainerExec` via `setns`, `ContainerPs`, `ContainerFreeze`,
//!    `ContainerThaw`, `ContainerStop`).

use hack_vm_protocol::{ContainerSummary, MAX_CONTAINER_OUTPUT_BYTES, Response};
use std::{io, path::Path};

/// Default `PATH` injected inside a container when the caller omits `PATH=...`.
const DEFAULT_CONTAINER_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// Maximum combined stdout + stderr bytes packed into one container response frame,
/// leaving headroom below `MAX_FRAME` for the header, container ID, and timing fields.
const MAX_COMBINED_OUTPUT_BYTES: usize = MAX_CONTAINER_OUTPUT_BYTES - 1024;
/// Maximum concurrent persistent containers managed by the runtime.
pub const MAX_PERSISTENT_CONTAINERS: usize = 32;
/// Maximum graceful stop wait budget in milliseconds (`0..=60_000`).
pub const MAX_CONTAINER_GRACE_MS: u32 = 60_000;

/// Validated inputs for a single `ContainerRun` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerRunInput {
    /// Strict container identifier (`[a-zA-Z0-9_-]{1,64}`).
    pub id: String,
    /// Ordered EROFS block devices (`/dev/vd[a-z]`).
    pub erofs_devices: Vec<String>,
    /// Program and arguments (`argv[0]` non-empty).
    pub argv: Vec<String>,
    /// Environment entries in `KEY=VALUE` format.
    pub env: Vec<String>,
    /// Absolute working directory inside the container rootfs.
    pub workdir: String,
    /// Optional cgroup v2 `memory.max` byte limit.
    pub memory_max_bytes: Option<u64>,
    /// Execution timeout in milliseconds (`1..=600_000`).
    pub timeout_ms: u32,
    /// Requested output capture limit per stream.
    pub max_output_bytes: u32,
}

/// Raw execution outcome returned by [`ContainerOps::run_container`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerRunOutcome {
    /// Observed container process exit code.
    pub exit_code: i32,
    /// Raw captured standard output bytes.
    pub stdout: Vec<u8>,
    /// Raw captured standard error bytes.
    pub stderr: Vec<u8>,
    /// Microseconds spent mounting EROFS layers.
    pub erofs_mount_us: u64,
    /// Microseconds spent mounting tmpfs + OverlayFS.
    pub overlay_mount_us: u64,
    /// Microseconds spent executing the isolated container process.
    pub exec_us: u64,
    /// Total elapsed microseconds including mount setup and teardown.
    pub total_us: u64,
}

/// Validated inputs for starting a persistent container (`ContainerStart`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerStartInput {
    /// Strict container identifier (`[a-zA-Z0-9_-]{1,64}`).
    pub id: String,
    /// Ordered EROFS block devices (`/dev/vd[a-z]`).
    pub erofs_devices: Vec<String>,
    /// Program and arguments (`argv[0]` non-empty).
    pub argv: Vec<String>,
    /// Environment entries in `KEY=VALUE` format.
    pub env: Vec<String>,
    /// Absolute working directory inside the container rootfs.
    pub workdir: String,
    /// Optional cgroup v2 `memory.max` limit in MiB (`0` means unlimited).
    pub memory_max_mib: u32,
}

/// Outcome returned by [`ContainerOps::start_container`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerStartOutcome {
    /// Host/root-namespace PID of container PID 1.
    pub pid: u32,
    /// Microseconds spent mounting EROFS layers.
    pub erofs_mount_us: u64,
    /// Microseconds spent mounting tmpfs + OverlayFS.
    pub overlay_mount_us: u64,
    /// Total elapsed microseconds to launch the container.
    pub start_us: u64,
}

/// Validated inputs for executing a command inside a running persistent container (`ContainerExec`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerExecInput {
    /// Strict container identifier (`[a-zA-Z0-9_-]{1,64}`).
    pub id: String,
    /// Program and arguments (`argv[0]` non-empty).
    pub argv: Vec<String>,
    /// Environment entries in `KEY=VALUE` format.
    pub env: Vec<String>,
    /// Absolute working directory inside the container rootfs.
    pub workdir: String,
    /// Execution timeout in milliseconds (`1..=600_000`).
    pub timeout_ms: u32,
    /// Requested output capture limit per stream.
    pub max_output_bytes: u32,
}

/// Outcome returned by [`ContainerOps::exec_container`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerExecOutcome {
    /// Observed command exit code.
    pub exit_code: i32,
    /// Raw captured standard output bytes.
    pub stdout: Vec<u8>,
    /// Raw captured standard error bytes.
    pub stderr: Vec<u8>,
    /// Microseconds spent executing the command inside the container.
    pub exec_us: u64,
}

/// Outcome returned by [`ContainerOps::freeze_container`] and [`ContainerOps::thaw_container`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerFreezeOutcome {
    /// Observed cgroup frozen state after the operation.
    pub frozen: bool,
    /// Microseconds spent completing the freeze/thaw transition.
    pub elapsed_us: u64,
}

/// Outcome returned by [`ContainerOps::stop_container`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerStopOutcome {
    /// Observed container exit code.
    pub exit_code: i32,
    /// Microseconds spent stopping, reaping, and unmounting the container.
    pub stop_us: u64,
}

/// Operating-system boundary for direct guest container execution (`CAP_CONTAINER`).
///
/// Production uses [`OsContainerRuntime`] backed by Linux mount/namespace/cgroup syscalls;
/// host unit and integration tests can inject a deterministic mock implementation.
pub trait ContainerOps: Send + Sync {
    /// Mount layers, execute an ephemeral container, clean up all mounts, and return timings/output.
    fn run_container(&self, input: &ContainerRunInput) -> io::Result<ContainerRunOutcome>;

    /// Start a persistent container and keep it running until stopped or exited.
    fn start_container(&self, _input: &ContainerStartInput) -> io::Result<ContainerStartOutcome> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// Execute a command inside a running persistent container via `setns`.
    fn exec_container(&self, _input: &ContainerExecInput) -> io::Result<ContainerExecOutcome> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// List persistent managed containers and their live status/memory usage.
    fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// Freeze a running persistent container via cgroup v2 `cgroup.freeze`.
    fn freeze_container(&self, _id: &str) -> io::Result<ContainerFreezeOutcome> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// Thaw a frozen persistent container via cgroup v2 `cgroup.freeze`.
    fn thaw_container(&self, _id: &str) -> io::Result<ContainerFreezeOutcome> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// Gracefully stop (`SIGTERM` then `SIGKILL`), reap, and unmount a persistent container.
    fn stop_container(&self, _id: &str, _grace_ms: u32) -> io::Result<ContainerStopOutcome> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// Best-effort cleanup of all persistent containers during agent shutdown.
    fn stop_all_containers(&self) {}
}

/// Validate container identifier against `[a-zA-Z0-9_-]{1,64}`.
pub fn is_valid_container_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Validate virtio-blk EROFS device path against `/dev/vd[a-z]`.
pub fn is_valid_erofs_device(dev: &str) -> bool {
    let bytes = dev.as_bytes();
    bytes.len() == 8 && &bytes[..7] == b"/dev/vd" && bytes[7].is_ascii_lowercase()
}

fn validate_argv_env_workdir(
    argv: &[String],
    env: &[String],
    workdir: &str,
) -> Result<(), &'static str> {
    if argv.is_empty() || argv.len() > 128 {
        return Err("argv must contain 1..=128 entries");
    }
    if argv[0].is_empty() || argv.iter().any(|a| a.contains('\0')) {
        return Err("argv[0] must be non-empty and args must not contain NUL");
    }
    if env.len() > 128 {
        return Err("env must contain at most 128 entries");
    }
    for entry in env {
        if entry.contains('\0') {
            return Err("env entries must not contain NUL");
        }
        let Some((key, _)) = entry.split_once('=') else {
            return Err("env entries must use KEY=VALUE format");
        };
        if key.is_empty() || key.len() > 255 {
            return Err("env key must be 1..=255 bytes");
        }
    }
    if !workdir.starts_with('/')
        || workdir.contains('\0')
        || workdir.bytes().any(|b| b.is_ascii_control())
        || workdir.split('/').any(|seg| seg == "..")
    {
        return Err("workdir must be an absolute path without '..' or control characters");
    }
    Ok(())
}

/// Validate all fields of a [`ContainerRunInput`] before performing any OS side effects.
pub fn validate_container_input(input: &ContainerRunInput) -> Result<(), &'static str> {
    if !is_valid_container_id(&input.id) {
        return Err("invalid container id");
    }
    if input.erofs_devices.is_empty() || input.erofs_devices.len() > 32 {
        return Err("erofs_devices must contain 1..=32 entries");
    }
    if !input.erofs_devices.iter().all(|d| is_valid_erofs_device(d)) {
        return Err("erofs_devices entries must match /dev/vd[a-z]");
    }
    validate_argv_env_workdir(&input.argv, &input.env, &input.workdir)?;
    if input.memory_max_bytes == Some(0) {
        return Err("memory_max_bytes must be greater than zero when specified");
    }
    if input.timeout_ms == 0 || input.timeout_ms > 600_000 {
        return Err("timeout_ms must be in 1..=600000");
    }
    Ok(())
}

/// Validate all fields of a [`ContainerStartInput`] before performing any OS side effects.
pub fn validate_container_start_input(input: &ContainerStartInput) -> Result<(), &'static str> {
    if !is_valid_container_id(&input.id) {
        return Err("invalid container id");
    }
    if input.erofs_devices.is_empty() || input.erofs_devices.len() > 32 {
        return Err("erofs_devices must contain 1..=32 entries");
    }
    if !input.erofs_devices.iter().all(|d| is_valid_erofs_device(d)) {
        return Err("erofs_devices entries must match /dev/vd[a-z]");
    }
    validate_argv_env_workdir(&input.argv, &input.env, &input.workdir)
}

/// Validate all fields of a [`ContainerExecInput`] before performing any OS side effects.
pub fn validate_container_exec_input(input: &ContainerExecInput) -> Result<(), &'static str> {
    if !is_valid_container_id(&input.id) {
        return Err("invalid container id");
    }
    validate_argv_env_workdir(&input.argv, &input.env, &input.workdir)?;
    if input.timeout_ms == 0 || input.timeout_ms > 600_000 {
        return Err("timeout_ms must be in 1..=600000");
    }
    Ok(())
}

/// Parse the `frozen <0|1>` line from a Linux cgroup v2 `cgroup.events` file.
pub fn parse_cgroup_frozen_state(events_content: &str) -> Option<bool> {
    for line in events_content.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() == Some("frozen") {
            return match parts.next() {
                Some("1") => Some(true),
                Some("0") => Some(false),
                _ => None,
            };
        }
    }
    None
}

/// Parse the integer byte count from a Linux cgroup v2 `memory.current` file.
pub fn parse_cgroup_memory_current(content: &str) -> u64 {
    content.trim().parse::<u64>().unwrap_or(0)
}

/// Convert raw pipe bytes into a NUL-free UTF-8 string truncated cleanly on a char boundary
/// to at most `max_bytes`.
pub fn sanitize_and_truncate_output(raw: &[u8], max_bytes: usize) -> String {
    if max_bytes == 0 || raw.is_empty() {
        return String::new();
    }
    let slice = &raw[..raw.len().min(max_bytes)];
    let lossy = String::from_utf8_lossy(slice);
    let cleaned = if lossy.contains('\0') {
        lossy.replace('\0', "\u{FFFD}")
    } else {
        lossy.into_owned()
    };
    if cleaned.len() <= max_bytes {
        return cleaned;
    }
    let mut end = max_bytes;
    while end > 0 && !cleaned.is_char_boundary(end) {
        end -= 1;
    }
    cleaned[..end].to_owned()
}

/// Bound both `stdout` and `stderr` UTF-8 strings to `requested_max_bytes` per stream while
/// guaranteeing their combined encoded size fits safely within a single protocol frame.
pub fn bound_container_outputs(
    raw_stdout: &[u8],
    raw_stderr: &[u8],
    requested_max_bytes: u32,
) -> (String, String) {
    let per_stream_cap = (requested_max_bytes as usize).min(MAX_COMBINED_OUTPUT_BYTES);
    let half_budget = MAX_COMBINED_OUTPUT_BYTES / 2;

    let mut stdout = sanitize_and_truncate_output(raw_stdout, per_stream_cap);
    let mut stderr = sanitize_and_truncate_output(raw_stderr, per_stream_cap);

    if stdout.len() + stderr.len() > MAX_COMBINED_OUTPUT_BYTES {
        let stdout_budget = if stderr.len() < half_budget {
            MAX_COMBINED_OUTPUT_BYTES.saturating_sub(stderr.len())
        } else {
            half_budget
        };
        let stderr_budget =
            MAX_COMBINED_OUTPUT_BYTES.saturating_sub(stdout_budget.min(stdout.len()));
        stdout = sanitize_and_truncate_output(stdout.as_bytes(), stdout_budget);
        stderr = sanitize_and_truncate_output(stderr.as_bytes(), stderr_budget);
    }

    (stdout, stderr)
}

/// Bound raw `stdout` and `stderr` byte buffers to `requested_max_bytes` per stream while
/// guaranteeing their combined length fits safely within a single `ContainerExecResult` frame.
pub fn bound_container_output_bytes(
    raw_stdout: &[u8],
    raw_stderr: &[u8],
    requested_max_bytes: u32,
) -> (Vec<u8>, Vec<u8>) {
    let per_stream_cap = (requested_max_bytes as usize).min(MAX_COMBINED_OUTPUT_BYTES);
    let half_budget = MAX_COMBINED_OUTPUT_BYTES / 2;

    let mut stdout = raw_stdout[..raw_stdout.len().min(per_stream_cap)].to_vec();
    let mut stderr = raw_stderr[..raw_stderr.len().min(per_stream_cap)].to_vec();

    if stdout.len() + stderr.len() > MAX_COMBINED_OUTPUT_BYTES {
        let stdout_budget = if stderr.len() < half_budget {
            MAX_COMBINED_OUTPUT_BYTES.saturating_sub(stderr.len())
        } else {
            half_budget
        };
        let stderr_budget =
            MAX_COMBINED_OUTPUT_BYTES.saturating_sub(stdout_budget.min(stdout.len()));
        stdout.truncate(stdout_budget);
        stderr.truncate(stderr_budget);
    }

    (stdout, stderr)
}

/// Resolve `argv[0]` inside `merged_root` using `PATH` from `env` (or [`DEFAULT_CONTAINER_PATH`]).
///
/// Uses `symlink_metadata` rather than `metadata` so absolute container symlinks such as
/// `/bin/sh -> /bin/busybox` are discovered before `chroot`.
pub fn resolve_container_exec_path(merged_root: &Path, program: &str, env: &[String]) -> String {
    if program.contains('/') {
        return program.to_owned();
    }
    let path_value = env
        .iter()
        .find_map(|entry| entry.strip_prefix("PATH="))
        .unwrap_or(DEFAULT_CONTAINER_PATH);

    for dir in path_value.split(':') {
        let rel_dir = dir.trim().trim_start_matches('/');
        if rel_dir.is_empty() || rel_dir.split('/').any(|seg| seg == "..") {
            continue;
        }
        let host_candidate = merged_root.join(rel_dir).join(program);
        if std::fs::symlink_metadata(&host_candidate).is_ok() {
            return format!("/{rel_dir}/{program}");
        }
    }
    program.to_owned()
}

/// Prepare effective container environment entries, adding a default `PATH` if none is supplied.
pub fn build_container_env(env: &[String]) -> Vec<String> {
    let mut out = env.to_vec();
    if !out.iter().any(|entry| entry.starts_with("PATH=")) {
        out.push(format!("PATH={DEFAULT_CONTAINER_PATH}"));
    }
    out
}

fn map_container_error(err: io::Error) -> Response {
    match err.kind() {
        io::ErrorKind::InvalidInput => Response::Invalid {},
        io::ErrorKind::AlreadyExists | io::ErrorKind::WouldBlock | io::ErrorKind::BrokenPipe => {
            Response::Conflict {}
        }
        io::ErrorKind::NotFound => Response::Absent {},
        io::ErrorKind::OutOfMemory => Response::Full {},
        _ => Response::Unknown {},
    }
}

/// Handle `Request::ContainerRun` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_run(ops: &dyn ContainerOps, input: ContainerRunInput) -> Response {
    if validate_container_input(&input).is_err() {
        return Response::Invalid {};
    }
    match ops.run_container(&input) {
        Ok(outcome) => {
            let (stdout, stderr) =
                bound_container_outputs(&outcome.stdout, &outcome.stderr, input.max_output_bytes);
            let exit_code = outcome.exit_code.clamp(-128, 255);
            Response::ContainerRunResult {
                id: input.id,
                exit_code,
                stdout,
                stderr,
                erofs_mount_us: outcome.erofs_mount_us,
                overlay_mount_us: outcome.overlay_mount_us,
                exec_us: outcome.exec_us,
                total_us: outcome.total_us,
            }
        }
        Err(err) => map_container_error(err),
    }
}

/// Handle `Request::ContainerStart` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_start(ops: &dyn ContainerOps, input: ContainerStartInput) -> Response {
    if validate_container_start_input(&input).is_err() {
        return Response::Invalid {};
    }
    match ops.start_container(&input) {
        Ok(outcome) => Response::ContainerStarted {
            id: input.id,
            pid: outcome.pid,
            erofs_mount_us: outcome.erofs_mount_us,
            overlay_mount_us: outcome.overlay_mount_us,
            start_us: outcome.start_us,
        },
        Err(err) => map_container_error(err),
    }
}

/// Handle `Request::ContainerExec` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_exec(ops: &dyn ContainerOps, input: ContainerExecInput) -> Response {
    if validate_container_exec_input(&input).is_err() {
        return Response::Invalid {};
    }
    match ops.exec_container(&input) {
        Ok(outcome) => {
            let (stdout, stderr) = bound_container_output_bytes(
                &outcome.stdout,
                &outcome.stderr,
                input.max_output_bytes,
            );
            let exit_code = outcome.exit_code.clamp(-128, 255);
            Response::ContainerExecResult {
                exit_code,
                stdout,
                stderr,
                exec_us: outcome.exec_us,
            }
        }
        Err(err) => map_container_error(err),
    }
}

/// Handle `Request::ContainerPs` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_ps(ops: &dyn ContainerOps) -> Response {
    match ops.ps_containers() {
        Ok(mut containers) => {
            containers.truncate(64);
            Response::ContainerPsResult { containers }
        }
        Err(err) => map_container_error(err),
    }
}

/// Handle `Request::ContainerFreeze` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_freeze(ops: &dyn ContainerOps, id: String) -> Response {
    if !is_valid_container_id(&id) {
        return Response::Invalid {};
    }
    match ops.freeze_container(&id) {
        Ok(outcome) => Response::ContainerFreezeResult {
            id,
            frozen: outcome.frozen,
            elapsed_us: outcome.elapsed_us,
        },
        Err(err) => map_container_error(err),
    }
}

/// Handle `Request::ContainerThaw` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_thaw(ops: &dyn ContainerOps, id: String) -> Response {
    if !is_valid_container_id(&id) {
        return Response::Invalid {};
    }
    match ops.thaw_container(&id) {
        Ok(outcome) => Response::ContainerThawResult {
            id,
            frozen: outcome.frozen,
            elapsed_us: outcome.elapsed_us,
        },
        Err(err) => map_container_error(err),
    }
}

/// Handle `Request::ContainerStop` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_stop(ops: &dyn ContainerOps, id: String, grace_ms: u32) -> Response {
    if !is_valid_container_id(&id) || grace_ms > MAX_CONTAINER_GRACE_MS {
        return Response::Invalid {};
    }
    match ops.stop_container(&id, grace_ms) {
        Ok(outcome) => Response::ContainerStopped {
            id,
            exit_code: outcome.exit_code.clamp(-128, 255),
            stop_us: outcome.stop_us,
        },
        Err(err) => map_container_error(err),
    }
}

/// Production Linux container runtime executing directly on EROFS + OverlayFS + namespaces.
#[derive(Debug, Default)]
pub struct OsContainerRuntime {
    #[cfg(target_os = "linux")]
    slots: std::sync::Mutex<std::collections::BTreeMap<String, linux_runtime::ContainerSlot>>,
}

#[cfg(not(target_os = "linux"))]
impl ContainerOps for OsContainerRuntime {
    fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

#[cfg(target_os = "linux")]
mod linux_runtime {
    use super::*;
    use std::{
        collections::BTreeMap,
        ffi::CString,
        fs,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        path::PathBuf,
        sync::{
            Mutex,
            atomic::{AtomicU64, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };

    static CONTAINER_RUN_SEQ: AtomicU64 = AtomicU64::new(1);

    const STAGE_UNSHARE: u8 = 1;
    const STAGE_MOUNT_PRIVATE: u8 = 2;
    const STAGE_DEV_MOUNT: u8 = 3;
    const STAGE_FORK2: u8 = 4;
    const STAGE_CHDIR_ROOT: u8 = 5;
    const STAGE_CHROOT: u8 = 6;
    const STAGE_MOUNT_PROC: u8 = 7;
    const STAGE_WORKDIR: u8 = 8;
    const STAGE_EXEC: u8 = 9;
    const STAGE_SETNS: u8 = 10;

    #[derive(Debug)]
    pub(super) enum ContainerSlot {
        Starting,
        Active(PersistentContainer),
    }

    #[derive(Debug)]
    pub(super) struct PersistentContainer {
        monitor_pid: libc::pid_t,
        container_pid: libc::pid_t,
        merged_dir: PathBuf,
        base_dir: PathBuf,
        mounts: Vec<CString>,
        cgroup_dir: Option<PathBuf>,
        frozen: bool,
        exit_code: Option<i32>,
    }

    impl PersistentContainer {
        fn refresh_exit_status(&mut self) {
            if self.exit_code.is_some() {
                return;
            }
            let mut st: libc::c_int = 0;
            // SAFETY: `monitor_pid` is our unreaped child process.
            let rc = unsafe { libc::waitpid(self.monitor_pid, &mut st, libc::WNOHANG) };
            if rc == self.monitor_pid {
                self.exit_code = Some(decode_wait_status(st));
                self.frozen = false;
            } else if rc < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD) {
                self.exit_code = Some(0);
                self.frozen = false;
            }
        }
    }

    fn decode_wait_status(st: libc::c_int) -> i32 {
        if libc::WIFEXITED(st) {
            libc::WEXITSTATUS(st)
        } else if libc::WIFSIGNALED(st) {
            128 + libc::WTERMSIG(st)
        } else {
            1
        }
    }

    const fn linux_makedev(major: u32, minor: u32) -> libc::dev_t {
        let maj = major as u64;
        let min = minor as u64;
        (((maj & 0xffff_f000) << 32)
            | ((maj & 0x0000_0fff) << 8)
            | ((min & 0xffff_ff00) << 12)
            | (min & 0x0000_00ff)) as libc::dev_t
    }

    fn path_to_cstring(path: &Path) -> io::Result<CString> {
        CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
    }

    fn cleanup_mounts_and_dirs(
        mounts: &mut Vec<CString>,
        base_dir: &Path,
        cgroup_dir: Option<&Path>,
    ) {
        while let Some(target) = mounts.pop() {
            // First attempt synchronous unmount so the superblock is released immediately
            // before any back-to-back warm repeat; fall back to MNT_DETACH on EBUSY.
            // SAFETY: `target` is a valid NUL-terminated C string.
            let rc = unsafe { libc::umount2(target.as_ptr(), 0) };
            if rc != 0 {
                let err = io::Error::last_os_error();
                if !matches!(err.raw_os_error(), Some(libc::EINVAL) | Some(libc::ENOENT)) {
                    // SAFETY: `target` is a valid NUL-terminated C string.
                    unsafe {
                        let _ = libc::umount2(target.as_ptr(), libc::MNT_DETACH);
                    }
                }
            }
        }
        let _ = fs::remove_dir_all(base_dir);
        if let Some(cg) = cgroup_dir {
            for _ in 0..20 {
                match fs::remove_dir(cg) {
                    Ok(()) => break,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => break,
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
        }
    }

    /// RAII guard guaranteeing all mounts (LIFO), temp directories, and optional cgroup leaf
    /// are cleaned up on every exit path unless disarmed for a persistent container.
    struct ContainerCleanupGuard {
        mounts: Vec<CString>,
        base_dir: PathBuf,
        cgroup_dir: Option<PathBuf>,
        disarmed: bool,
    }

    impl ContainerCleanupGuard {
        fn new(base_dir: PathBuf) -> Self {
            Self {
                mounts: Vec::new(),
                base_dir,
                cgroup_dir: None,
                disarmed: false,
            }
        }

        fn push_mount(&mut self, target: CString) {
            self.mounts.push(target);
        }

        fn set_cgroup_dir(&mut self, dir: PathBuf) {
            self.cgroup_dir = Some(dir);
        }

        fn disarm(mut self) -> (Vec<CString>, PathBuf, Option<PathBuf>) {
            self.disarmed = true;
            let mounts = std::mem::take(&mut self.mounts);
            let base_dir = std::mem::take(&mut self.base_dir);
            let cgroup_dir = self.cgroup_dir.take();
            (mounts, base_dir, cgroup_dir)
        }

        fn cleanup(&mut self) {
            if self.disarmed {
                return;
            }
            let cg = self.cgroup_dir.take();
            cleanup_mounts_and_dirs(&mut self.mounts, &self.base_dir, cg.as_deref());
        }
    }

    impl Drop for ContainerCleanupGuard {
        fn drop(&mut self) {
            self.cleanup();
        }
    }

    /// RAII guard that removes a `ContainerSlot::Starting` reservation if startup fails early.
    struct SlotReservationGuard<'a> {
        slots: &'a Mutex<BTreeMap<String, ContainerSlot>>,
        id: String,
        disarmed: bool,
    }

    impl<'a> SlotReservationGuard<'a> {
        fn new(slots: &'a Mutex<BTreeMap<String, ContainerSlot>>, id: String) -> Self {
            Self {
                slots,
                id,
                disarmed: false,
            }
        }

        fn disarm(&mut self) {
            self.disarmed = true;
        }
    }

    impl Drop for SlotReservationGuard<'_> {
        fn drop(&mut self) {
            if !self.disarmed {
                let mut map = self
                    .slots
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if matches!(map.get(&self.id), Some(ContainerSlot::Starting)) {
                    map.remove(&self.id);
                }
            }
        }
    }

    fn create_cloexec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `fds` is a valid two-element writable array for `pipe2(2)`.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: Both descriptors are newly created valid fds owned exclusively by this scope.
        unsafe { Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
    }

    fn set_nonblocking(fd: libc::c_int) -> io::Result<()> {
        // SAFETY: `fd` is a valid open file descriptor.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is a valid open file descriptor.
        if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn open_readonly_cloexec(path: &Path, directory: bool) -> io::Result<OwnedFd> {
        let cpath = path_to_cstring(path)?;
        let flags =
            libc::O_RDONLY | libc::O_CLOEXEC | if directory { libc::O_DIRECTORY } else { 0 };
        // SAFETY: `cpath` is a valid NUL-terminated C string.
        let fd = unsafe { libc::open(cpath.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is a newly opened valid file descriptor owned exclusively here.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn setup_cgroup_leaf(
        prefix: &str,
        id: &str,
        seq: u64,
        max_bytes: Option<u64>,
    ) -> Option<(PathBuf, CString)> {
        let root = Path::new("/sys/fs/cgroup");
        if !root.join("cgroup.controllers").exists() {
            return None;
        }
        // Best-effort enable memory controller in root subtree_control.
        let _ = fs::write(root.join("cgroup.subtree_control"), b"+memory\n");
        let leaf = root.join(format!("{prefix}-{id}-{seq}"));
        if fs::create_dir_all(&leaf).is_err() {
            return None;
        }
        if let Some(limit) = max_bytes {
            let _ = fs::write(leaf.join("memory.max"), format!("{limit}\n"));
        }
        let procs = path_to_cstring(&leaf.join("cgroup.procs")).ok()?;
        Some((leaf, procs))
    }

    /// Mount EROFS lower layers, tmpfs writable layer, and OverlayFS merged rootfs under `base_dir`.
    fn mount_erofs_and_overlay(
        base_dir: &Path,
        erofs_devices: &[String],
        guard: &mut ContainerCleanupGuard,
    ) -> io::Result<(PathBuf, CString, u64, u64)> {
        // 1. Mount each EROFS layer read-only.
        let erofs_start = Instant::now();
        let mut lower_dirs = Vec::with_capacity(erofs_devices.len());
        for (idx, dev) in erofs_devices.iter().enumerate() {
            let layer_dir = base_dir.join(format!("layer-{idx}"));
            fs::create_dir_all(&layer_dir)?;
            let dev_cstr = CString::new(dev.as_str())
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let target_cstr = path_to_cstring(&layer_dir)?;
            // SAFETY: All CString pointers are valid NUL-terminated strings for `mount(2)`.
            let rc = unsafe {
                libc::mount(
                    dev_cstr.as_ptr(),
                    target_cstr.as_ptr(),
                    c"erofs".as_ptr(),
                    libc::MS_RDONLY,
                    std::ptr::null(),
                )
            };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            guard.push_mount(target_cstr);
            lower_dirs.push(layer_dir.to_string_lossy().into_owned());
        }
        let erofs_mount_us = erofs_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;

        // 2. Mount in-memory tmpfs writable layer and OverlayFS merged rootfs.
        let overlay_start = Instant::now();
        let rw_dir = base_dir.join("rw");
        fs::create_dir_all(&rw_dir)?;
        let rw_cstr = path_to_cstring(&rw_dir)?;
        // SAFETY: Static C strings and valid `rw_cstr` for `mount(2)`.
        let rw_rc = unsafe {
            libc::mount(
                c"tmpfs".as_ptr(),
                rw_cstr.as_ptr(),
                c"tmpfs".as_ptr(),
                libc::MS_NOSUID,
                c"mode=0755".as_ptr().cast(),
            )
        };
        if rw_rc != 0 {
            return Err(io::Error::last_os_error());
        }
        guard.push_mount(rw_cstr);

        let upper_dir = rw_dir.join("upper");
        let work_dir = rw_dir.join("work");
        let merged_dir = base_dir.join("merged");
        fs::create_dir_all(&upper_dir)?;
        fs::create_dir_all(&work_dir)?;
        fs::create_dir_all(&merged_dir)?;

        let overlay_opts = format!(
            "lowerdir={},upperdir={},workdir={}",
            lower_dirs.join(":"),
            upper_dir.display(),
            work_dir.display()
        );
        let overlay_opts_cstr =
            CString::new(overlay_opts).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let merged_cstr = path_to_cstring(&merged_dir)?;
        // SAFETY: All CString pointers remain live for the duration of `mount(2)`.
        let ov_rc = unsafe {
            libc::mount(
                c"overlay".as_ptr(),
                merged_cstr.as_ptr(),
                c"overlay".as_ptr(),
                0,
                overlay_opts_cstr.as_ptr().cast(),
            )
        };
        if ov_rc != 0 {
            return Err(io::Error::last_os_error());
        }
        guard.push_mount(merged_cstr.clone());

        // Ensure /proc and /dev mount points exist inside the merged rootfs before fork().
        let _ = fs::create_dir_all(merged_dir.join("dev"));
        let _ = fs::create_dir_all(merged_dir.join("proc"));
        let overlay_mount_us = overlay_start
            .elapsed()
            .as_micros()
            .min(u128::from(u64::MAX)) as u64;

        Ok((merged_dir, merged_cstr, erofs_mount_us, overlay_mount_us))
    }

    /// Async-signal-safe helper invoked only inside a post-fork child before exit.
    unsafe fn report_err_and_exit(err_w: libc::c_int, stage: u8) -> ! {
        let errno = io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO);
        let errno_bytes = errno.to_be_bytes();
        let payload = [
            stage,
            errno_bytes[0],
            errno_bytes[1],
            errno_bytes[2],
            errno_bytes[3],
        ];
        // SAFETY: `err_w` is an open pipe write fd and `payload` is a 5-byte stack buffer.
        unsafe {
            let _ = libc::write(err_w, payload.as_ptr().cast(), payload.len());
            libc::_exit(125);
        }
    }

    fn stage_name(stage: u8) -> &'static str {
        match stage {
            STAGE_UNSHARE => "unshare",
            STAGE_MOUNT_PRIVATE => "mount(MS_PRIVATE)",
            STAGE_DEV_MOUNT => "mount(/dev)",
            STAGE_FORK2 => "fork(pid1)",
            STAGE_CHDIR_ROOT => "chdir(root)",
            STAGE_CHROOT => "chroot",
            STAGE_MOUNT_PROC => "mount(/proc)",
            STAGE_WORKDIR => "chdir(workdir)",
            STAGE_EXEC => "execve",
            STAGE_SETNS => "setns",
            _ => "setup",
        }
    }

    fn drain_fd(fd: libc::c_int, dst: &mut Vec<u8>, cap: usize, closed: &mut bool) {
        if *closed {
            return;
        }
        let mut buf = [0u8; 4096];
        loop {
            // SAFETY: `fd` is a valid non-blocking pipe read descriptor and `buf` is writable.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                let n = n as usize;
                if dst.len() < cap {
                    let take = n.min(cap - dst.len());
                    dst.extend_from_slice(&buf[..take]);
                }
            } else if n == 0 {
                *closed = true;
                return;
            } else {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if err.kind() == io::ErrorKind::WouldBlock {
                    return;
                }
                *closed = true;
                return;
            }
        }
    }

    fn read_fd_until_eof_bounded(fd: libc::c_int, max_bytes: usize, timeout: Duration) -> Vec<u8> {
        let mut out = Vec::new();
        let deadline = Instant::now() + timeout;
        let mut buf = [0u8; 64];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = remaining.as_millis().clamp(1, 50) as libc::c_int;
            // SAFETY: `fd` is a live owned pipe read descriptor and `pfd` is valid.
            let ready = unsafe { libc::poll(&mut pfd, 1, ms) };
            if ready < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if ready == 0 {
                continue;
            }
            // SAFETY: `fd` is live and `buf` is writable.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                let take = (n as usize).min(max_bytes.saturating_sub(out.len()));
                out.extend_from_slice(&buf[..take]);
            } else if n == 0 {
                break;
            } else {
                let kind = io::Error::last_os_error().kind();
                if !matches!(kind, io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) {
                    break;
                }
            }
        }
        out
    }

    fn clear_cloexec(fd: libc::c_int) {
        // SAFETY: `fd` is an open file descriptor in the post-fork child.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 {
                let _ = libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
            }
        }
    }

    fn collect_child_io_and_wait(
        child_pid: libc::pid_t,
        stdout_r: OwnedFd,
        stderr_r: OwnedFd,
        err_r: OwnedFd,
        exec_start: Instant,
        timeout_ms: u32,
        max_output_bytes: u32,
    ) -> io::Result<(i32, Vec<u8>, Vec<u8>, u64)> {
        let out_r_fd = stdout_r.as_raw_fd();
        let err_stream_r_fd = stderr_r.as_raw_fd();
        let err_pipe_r_fd = err_r.as_raw_fd();
        set_nonblocking(out_r_fd)?;
        set_nonblocking(err_stream_r_fd)?;
        set_nonblocking(err_pipe_r_fd)?;

        let stream_cap = (max_output_bytes as usize).min(MAX_COMBINED_OUTPUT_BYTES);
        let mut stdout_buf = Vec::new();
        let mut stderr_buf = Vec::new();
        let mut err_buf = Vec::new();
        let mut out_closed = false;
        let mut err_stream_closed = false;
        let mut err_pipe_closed = false;

        let deadline = exec_start + Duration::from_millis(u64::from(timeout_ms));
        let mut child_status: Option<libc::c_int> = None;
        let mut timed_out = false;

        loop {
            drain_fd(out_r_fd, &mut stdout_buf, stream_cap, &mut out_closed);
            drain_fd(
                err_stream_r_fd,
                &mut stderr_buf,
                stream_cap,
                &mut err_stream_closed,
            );
            drain_fd(err_pipe_r_fd, &mut err_buf, 8, &mut err_pipe_closed);

            if child_status.is_none() {
                let mut st: libc::c_int = 0;
                // SAFETY: `child_pid` is our unreaped child process.
                let rc = unsafe { libc::waitpid(child_pid, &mut st, libc::WNOHANG) };
                if rc == child_pid {
                    child_status = Some(st);
                } else if rc < 0 {
                    let err = io::Error::last_os_error();
                    if err.raw_os_error() == Some(libc::ECHILD) {
                        child_status = Some(0);
                    }
                }
            }

            if child_status.is_some() && out_closed && err_stream_closed && err_pipe_closed {
                break;
            }

            let now = Instant::now();
            if child_status.is_none() && now >= deadline {
                timed_out = true;
                // Kill both the process group (-child_pid) and child A directly;
                // grandchild B also receives SIGKILL via PR_SET_PDEATHSIG.
                // SAFETY: `child_pid` is strictly positive and owned/unreaped by us.
                unsafe {
                    let _ = libc::kill(-child_pid, libc::SIGKILL);
                    let _ = libc::kill(child_pid, libc::SIGKILL);
                }
                let mut st: libc::c_int = 0;
                loop {
                    // SAFETY: Reaping our killed child process.
                    let rc = unsafe { libc::waitpid(child_pid, &mut st, 0) };
                    if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    child_status = Some(st);
                    break;
                }
                drain_fd(out_r_fd, &mut stdout_buf, stream_cap, &mut out_closed);
                drain_fd(
                    err_stream_r_fd,
                    &mut stderr_buf,
                    stream_cap,
                    &mut err_stream_closed,
                );
                drain_fd(err_pipe_r_fd, &mut err_buf, 8, &mut err_pipe_closed);
                break;
            }

            let poll_ms: libc::c_int = if child_status.is_some() {
                5
            } else {
                deadline
                    .saturating_duration_since(now)
                    .as_millis()
                    .clamp(1, 10) as libc::c_int
            };
            let mut pfds = [
                libc::pollfd {
                    fd: if out_closed { -1 } else { out_r_fd },
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: if err_stream_closed {
                        -1
                    } else {
                        err_stream_r_fd
                    },
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: if err_pipe_closed { -1 } else { err_pipe_r_fd },
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: `pfds` is a valid 3-element array with owned/negative fds.
            let ready =
                unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, poll_ms) };
            if ready == 0 && child_status.is_some() {
                break;
            }
        }

        let exec_us = exec_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;

        let exit_code = if timed_out {
            if stderr_buf.is_empty() {
                stderr_buf.extend_from_slice(b"container execution timed out\n");
            }
            124
        } else if err_buf.len() >= 5 {
            let stage = err_buf[0];
            let errno = i32::from_be_bytes([err_buf[1], err_buf[2], err_buf[3], err_buf[4]]);
            if stderr_buf.is_empty() {
                let msg = format!(
                    "container {} failed: {}\n",
                    stage_name(stage),
                    io::Error::from_raw_os_error(errno)
                );
                stderr_buf.extend_from_slice(msg.as_bytes());
            }
            if stage == STAGE_EXEC && errno == libc::ENOENT {
                127
            } else if stage == STAGE_EXEC && errno == libc::EACCES {
                126
            } else {
                125
            }
        } else if let Some(st) = child_status {
            decode_wait_status(st)
        } else {
            1
        };

        Ok((exit_code, stdout_buf, stderr_buf, exec_us))
    }

    fn wait_cgroup_frozen_state(
        cgroup_dir: &Path,
        expected: bool,
        timeout: Duration,
    ) -> io::Result<bool> {
        let events_path = cgroup_dir.join("cgroup.events");
        let deadline = Instant::now() + timeout;
        loop {
            let content = fs::read_to_string(&events_path)?;
            if let Some(actual) = parse_cgroup_frozen_state(&content)
                && actual == expected
            {
                return Ok(actual);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for cgroup.events frozen state",
                ));
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn stop_persistent_container(
        mut ctr: PersistentContainer,
        grace_ms: u32,
    ) -> ContainerStopOutcome {
        let stop_start = Instant::now();
        ctr.refresh_exit_status();

        if ctr.exit_code.is_none() {
            // If frozen, thaw first so SIGTERM/SIGKILL can be delivered promptly.
            if ctr.frozen
                && let Some(ref cg) = ctr.cgroup_dir
            {
                let _ = fs::write(cg.join("cgroup.freeze"), b"0\n");
                let _ = wait_cgroup_frozen_state(cg, false, Duration::from_millis(200));
                ctr.frozen = false;
            }

            if grace_ms > 0 {
                // Deliver SIGTERM to container PID 1 and any other PIDs in its cgroup.
                // SAFETY: `ctr.container_pid` is positive and belongs to our unreaped container.
                if ctr.container_pid > 0 {
                    unsafe {
                        let _ = libc::kill(ctr.container_pid, libc::SIGTERM);
                    }
                }
                if let Some(ref cg) = ctr.cgroup_dir
                    && let Ok(procs) = fs::read_to_string(cg.join("cgroup.procs"))
                {
                    for line in procs.lines() {
                        if let Ok(pid) = line.trim().parse::<libc::pid_t>()
                            && pid > 0
                        {
                            // SAFETY: `pid` is read from this container's own cgroup.procs.
                            unsafe {
                                let _ = libc::kill(pid, libc::SIGTERM);
                            }
                        }
                    }
                }

                let deadline = Instant::now() + Duration::from_millis(u64::from(grace_ms));
                while Instant::now() < deadline {
                    ctr.refresh_exit_status();
                    if ctr.exit_code.is_some() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
            }

            if ctr.exit_code.is_none() {
                if let Some(ref cg) = ctr.cgroup_dir {
                    let _ = fs::write(cg.join("cgroup.kill"), b"1\n");
                }
                // SAFETY: `ctr.monitor_pid` is our unreaped child; killing it also kills
                // container PID 1 via PR_SET_PDEATHSIG and tears down its PID namespace.
                unsafe {
                    if ctr.container_pid > 0 {
                        let _ = libc::kill(ctr.container_pid, libc::SIGKILL);
                    }
                    let _ = libc::kill(-ctr.monitor_pid, libc::SIGKILL);
                    let _ = libc::kill(ctr.monitor_pid, libc::SIGKILL);
                }
                let mut st: libc::c_int = 0;
                loop {
                    // SAFETY: Reaping our killed monitor process.
                    let rc = unsafe { libc::waitpid(ctr.monitor_pid, &mut st, 0) };
                    if rc < 0 {
                        let err = io::Error::last_os_error();
                        if err.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        ctr.exit_code = Some(137);
                        break;
                    }
                    ctr.exit_code = Some(decode_wait_status(st));
                    break;
                }
            }
        }

        cleanup_mounts_and_dirs(&mut ctr.mounts, &ctr.base_dir, ctr.cgroup_dir.as_deref());
        let stop_us = stop_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        ContainerStopOutcome {
            exit_code: ctr.exit_code.unwrap_or(0),
            stop_us,
        }
    }

    impl OsContainerRuntime {
        fn set_cgroup_frozen(
            &self,
            id: &str,
            target_frozen: bool,
        ) -> io::Result<ContainerFreezeOutcome> {
            let start = Instant::now();
            let cgroup_dir = {
                let mut slots = self
                    .slots
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(slot) = slots.get_mut(id) else {
                    return Err(io::Error::from(io::ErrorKind::NotFound));
                };
                let ContainerSlot::Active(ctr) = slot else {
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                };
                ctr.refresh_exit_status();
                if ctr.exit_code.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "container has already exited",
                    ));
                }
                ctr.cgroup_dir
                    .clone()
                    .ok_or_else(|| io::Error::from(io::ErrorKind::Unsupported))?
            };

            let val = if target_frozen { b"1\n" } else { b"0\n" };
            fs::write(cgroup_dir.join("cgroup.freeze"), val)?;
            let actual =
                wait_cgroup_frozen_state(&cgroup_dir, target_frozen, Duration::from_secs(2))?;

            {
                let mut slots = self
                    .slots
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(ContainerSlot::Active(ctr)) = slots.get_mut(id) {
                    ctr.frozen = actual;
                }
            }

            let elapsed_us = start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            Ok(ContainerFreezeOutcome {
                frozen: actual,
                elapsed_us,
            })
        }
    }

    impl ContainerOps for OsContainerRuntime {
        fn run_container(&self, input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
            let total_start = Instant::now();
            let seq = CONTAINER_RUN_SEQ.fetch_add(1, Ordering::Relaxed);
            let base_dir = PathBuf::from(format!("/run/hack-containers/{}-{seq}", input.id));
            fs::create_dir_all(&base_dir)?;
            let mut guard = ContainerCleanupGuard::new(base_dir.clone());

            let (merged_dir, merged_cstr, erofs_mount_us, overlay_mount_us) =
                mount_erofs_and_overlay(&base_dir, &input.erofs_devices, &mut guard)?;

            // Optional cgroup v2 memory.max leaf.
            let cgroup_procs_cstr = if let Some(max_bytes) = input.memory_max_bytes {
                if let Some((leaf, procs_cstr)) =
                    setup_cgroup_leaf("hack", &input.id, seq, Some(max_bytes))
                {
                    guard.set_cgroup_dir(leaf);
                    Some(procs_cstr)
                } else {
                    None
                }
            } else {
                None
            };

            // Prepare all C strings and pointer arrays BEFORE fork() so post-fork code
            // calls strictly async-signal-safe syscalls with zero heap allocations.
            let resolved_exec =
                resolve_container_exec_path(&merged_dir, &input.argv[0], &input.env);
            let exec_cstr = CString::new(resolved_exec)
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let argv_cstrings: Vec<CString> = input
                .argv
                .iter()
                .map(|a| CString::new(a.as_str()))
                .collect::<Result<_, _>>()
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let mut argv_ptrs: Vec<*const libc::c_char> =
                argv_cstrings.iter().map(|s| s.as_ptr()).collect();
            argv_ptrs.push(std::ptr::null());

            let effective_env = build_container_env(&input.env);
            let env_cstrings: Vec<CString> = effective_env
                .iter()
                .map(|e| CString::new(e.as_str()))
                .collect::<Result<_, _>>()
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let mut env_ptrs: Vec<*const libc::c_char> =
                env_cstrings.iter().map(|s| s.as_ptr()).collect();
            env_ptrs.push(std::ptr::null());

            let id_cstr = CString::new(input.id.as_str())
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let id_len = input.id.len();
            let workdir_cstr = CString::new(input.workdir.as_str())
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let merged_dev = merged_dir.join("dev");
            let merged_dev_cstr = path_to_cstring(&merged_dev)?;
            let dev_null_cstr = path_to_cstring(&merged_dev.join("null"))?;
            let dev_zero_cstr = path_to_cstring(&merged_dev.join("zero"))?;
            let dev_full_cstr = path_to_cstring(&merged_dev.join("full"))?;
            let dev_random_cstr = path_to_cstring(&merged_dev.join("random"))?;
            let dev_urandom_cstr = path_to_cstring(&merged_dev.join("urandom"))?;
            let dev_fd_cstr = path_to_cstring(&merged_dev.join("fd"))?;
            let dev_stdin_cstr = path_to_cstring(&merged_dev.join("stdin"))?;
            let dev_stdout_cstr = path_to_cstring(&merged_dev.join("stdout"))?;
            let dev_stderr_cstr = path_to_cstring(&merged_dev.join("stderr"))?;

            let (stdout_r, stdout_w) = create_cloexec_pipe()?;
            let (stderr_r, stderr_w) = create_cloexec_pipe()?;
            let (err_r, err_w) = create_cloexec_pipe()?;

            let exec_start = Instant::now();
            // SAFETY: Immediately after `fork()`, the child executes only async-signal-safe
            // Linux syscalls using pre-allocated buffers owned by this stack frame.
            let child_pid = unsafe { libc::fork() };
            if child_pid < 0 {
                return Err(io::Error::last_os_error());
            }

            if child_pid == 0 {
                let out_w_fd = stdout_w.as_raw_fd();
                let err_stream_w_fd = stderr_w.as_raw_fd();
                let err_pipe_w_fd = err_w.as_raw_fd();

                // SAFETY: Child A is now single-threaded and only invokes raw POSIX/Linux syscalls.
                unsafe {
                    let _ = libc::setpgid(0, 0);
                    let _ = libc::close(stdout_r.as_raw_fd());
                    let _ = libc::close(stderr_r.as_raw_fd());
                    let _ = libc::close(err_r.as_raw_fd());

                    if let Some(ref cg_procs) = cgroup_procs_cstr {
                        let fd = libc::open(cg_procs.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                        if fd >= 0 {
                            let _ = libc::write(fd, b"0\n".as_ptr().cast(), 2);
                            let _ = libc::close(fd);
                        }
                    }

                    if libc::unshare(
                        libc::CLONE_NEWPID
                            | libc::CLONE_NEWNS
                            | libc::CLONE_NEWUTS
                            | libc::CLONE_NEWIPC,
                    ) != 0
                    {
                        report_err_and_exit(err_pipe_w_fd, STAGE_UNSHARE);
                    }

                    if libc::mount(
                        std::ptr::null(),
                        c"/".as_ptr(),
                        std::ptr::null(),
                        libc::MS_REC | libc::MS_PRIVATE,
                        std::ptr::null(),
                    ) != 0
                    {
                        report_err_and_exit(err_pipe_w_fd, STAGE_MOUNT_PRIVATE);
                    }

                    let _ = libc::sethostname(id_cstr.as_ptr(), id_len);

                    if libc::mount(
                        c"tmpfs".as_ptr(),
                        merged_dev_cstr.as_ptr(),
                        c"tmpfs".as_ptr(),
                        libc::MS_NOSUID,
                        c"mode=0755,size=65536".as_ptr().cast(),
                    ) != 0
                    {
                        report_err_and_exit(err_pipe_w_fd, STAGE_DEV_MOUNT);
                    }

                    let prev_umask = libc::umask(0);
                    let char_mode = (libc::S_IFCHR | 0o666) as libc::mode_t;
                    let _ = libc::mknod(dev_null_cstr.as_ptr(), char_mode, linux_makedev(1, 3));
                    let _ = libc::mknod(dev_zero_cstr.as_ptr(), char_mode, linux_makedev(1, 5));
                    let _ = libc::mknod(dev_full_cstr.as_ptr(), char_mode, linux_makedev(1, 7));
                    let _ = libc::mknod(dev_random_cstr.as_ptr(), char_mode, linux_makedev(1, 8));
                    let _ = libc::mknod(dev_urandom_cstr.as_ptr(), char_mode, linux_makedev(1, 9));
                    let _ = libc::symlink(c"/proc/self/fd".as_ptr(), dev_fd_cstr.as_ptr());
                    let _ = libc::symlink(c"/proc/self/fd/0".as_ptr(), dev_stdin_cstr.as_ptr());
                    let _ = libc::symlink(c"/proc/self/fd/1".as_ptr(), dev_stdout_cstr.as_ptr());
                    let _ = libc::symlink(c"/proc/self/fd/2".as_ptr(), dev_stderr_cstr.as_ptr());
                    let _ = libc::umask(prev_umask);

                    let gpid = libc::fork();
                    if gpid < 0 {
                        report_err_and_exit(err_pipe_w_fd, STAGE_FORK2);
                    }
                    if gpid == 0 {
                        let _ = libc::prctl(
                            libc::PR_SET_PDEATHSIG,
                            libc::SIGKILL as libc::c_ulong,
                            0,
                            0,
                            0,
                        );

                        if libc::chdir(merged_cstr.as_ptr()) != 0 {
                            report_err_and_exit(err_pipe_w_fd, STAGE_CHDIR_ROOT);
                        }
                        if libc::chroot(c".".as_ptr()) != 0 {
                            report_err_and_exit(err_pipe_w_fd, STAGE_CHROOT);
                        }
                        if libc::chdir(c"/".as_ptr()) != 0 {
                            report_err_and_exit(err_pipe_w_fd, STAGE_CHDIR_ROOT);
                        }

                        if libc::mount(
                            c"proc".as_ptr(),
                            c"/proc".as_ptr(),
                            c"proc".as_ptr(),
                            libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
                            std::ptr::null(),
                        ) != 0
                        {
                            report_err_and_exit(err_pipe_w_fd, STAGE_MOUNT_PROC);
                        }

                        if libc::chdir(workdir_cstr.as_ptr()) != 0 {
                            report_err_and_exit(err_pipe_w_fd, STAGE_WORKDIR);
                        }

                        let devnull_fd = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY);
                        if devnull_fd > 0 {
                            let _ = libc::dup2(devnull_fd, 0);
                            let _ = libc::close(devnull_fd);
                        }
                        if out_w_fd != 1 {
                            let _ = libc::dup2(out_w_fd, 1);
                            let _ = libc::close(out_w_fd);
                        } else {
                            clear_cloexec(1);
                        }
                        if err_stream_w_fd != 2 {
                            let _ = libc::dup2(err_stream_w_fd, 2);
                            let _ = libc::close(err_stream_w_fd);
                        } else {
                            clear_cloexec(2);
                        }

                        let _ = libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                        let _ = libc::signal(libc::SIGINT, libc::SIG_DFL);
                        let _ = libc::signal(libc::SIGTERM, libc::SIG_DFL);
                        let _ = libc::signal(libc::SIGCHLD, libc::SIG_DFL);

                        libc::execve(exec_cstr.as_ptr(), argv_ptrs.as_ptr(), env_ptrs.as_ptr());
                        report_err_and_exit(err_pipe_w_fd, STAGE_EXEC);
                    }

                    let _ = libc::close(out_w_fd);
                    let _ = libc::close(err_stream_w_fd);
                    let _ = libc::close(err_pipe_w_fd);

                    let mut status: libc::c_int = 0;
                    loop {
                        let waited = libc::waitpid(gpid, &mut status, 0);
                        if waited < 0 {
                            let err = io::Error::last_os_error();
                            if err.kind() == io::ErrorKind::Interrupted {
                                continue;
                            }
                            libc::_exit(1);
                        }
                        break;
                    }
                    libc::_exit(decode_wait_status(status));
                }
            }

            drop(stdout_w);
            drop(stderr_w);
            drop(err_w);

            let (exit_code, stdout_buf, stderr_buf, exec_us) = collect_child_io_and_wait(
                child_pid,
                stdout_r,
                stderr_r,
                err_r,
                exec_start,
                input.timeout_ms,
                input.max_output_bytes,
            )?;

            guard.cleanup();
            let total_us = total_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;

            Ok(ContainerRunOutcome {
                exit_code,
                stdout: stdout_buf,
                stderr: stderr_buf,
                erofs_mount_us,
                overlay_mount_us,
                exec_us,
                total_us,
            })
        }

        fn start_container(
            &self,
            input: &ContainerStartInput,
        ) -> io::Result<ContainerStartOutcome> {
            let start_time = Instant::now();
            {
                let mut slots = self
                    .slots
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if slots.contains_key(&input.id) {
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                }
                if slots.len() >= MAX_PERSISTENT_CONTAINERS {
                    return Err(io::Error::from(io::ErrorKind::OutOfMemory));
                }
                slots.insert(input.id.clone(), ContainerSlot::Starting);
            }
            let mut reservation = SlotReservationGuard::new(&self.slots, input.id.clone());

            let seq = CONTAINER_RUN_SEQ.fetch_add(1, Ordering::Relaxed);
            let base_dir = PathBuf::from(format!("/run/hack-containers/ctr-{}-{seq}", input.id));
            fs::create_dir_all(&base_dir)?;
            let mut guard = ContainerCleanupGuard::new(base_dir.clone());

            let (merged_dir, merged_cstr, erofs_mount_us, overlay_mount_us) =
                mount_erofs_and_overlay(&base_dir, &input.erofs_devices, &mut guard)?;

            // Always create a cgroup v2 leaf for persistent containers so freeze/thaw and
            // memory.current accounting work even when memory_max_mib == 0.
            let mem_limit = (input.memory_max_mib > 0)
                .then(|| u64::from(input.memory_max_mib).saturating_mul(1024 * 1024));
            let cgroup_procs_cstr = if let Some((leaf, procs_cstr)) =
                setup_cgroup_leaf("hack-ctr", &input.id, seq, mem_limit)
            {
                guard.set_cgroup_dir(leaf);
                Some(procs_cstr)
            } else {
                None
            };

            let resolved_exec =
                resolve_container_exec_path(&merged_dir, &input.argv[0], &input.env);
            let exec_cstr = CString::new(resolved_exec)
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let argv_cstrings: Vec<CString> = input
                .argv
                .iter()
                .map(|a| CString::new(a.as_str()))
                .collect::<Result<_, _>>()
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let mut argv_ptrs: Vec<*const libc::c_char> =
                argv_cstrings.iter().map(|s| s.as_ptr()).collect();
            argv_ptrs.push(std::ptr::null());

            let effective_env = build_container_env(&input.env);
            let env_cstrings: Vec<CString> = effective_env
                .iter()
                .map(|e| CString::new(e.as_str()))
                .collect::<Result<_, _>>()
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let mut env_ptrs: Vec<*const libc::c_char> =
                env_cstrings.iter().map(|s| s.as_ptr()).collect();
            env_ptrs.push(std::ptr::null());

            let id_cstr = CString::new(input.id.as_str())
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let id_len = input.id.len();
            let workdir_cstr = CString::new(input.workdir.as_str())
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let merged_dev = merged_dir.join("dev");
            let merged_dev_cstr = path_to_cstring(&merged_dev)?;
            let dev_null_cstr = path_to_cstring(&merged_dev.join("null"))?;
            let dev_zero_cstr = path_to_cstring(&merged_dev.join("zero"))?;
            let dev_full_cstr = path_to_cstring(&merged_dev.join("full"))?;
            let dev_random_cstr = path_to_cstring(&merged_dev.join("random"))?;
            let dev_urandom_cstr = path_to_cstring(&merged_dev.join("urandom"))?;
            let dev_fd_cstr = path_to_cstring(&merged_dev.join("fd"))?;
            let dev_stdin_cstr = path_to_cstring(&merged_dev.join("stdin"))?;
            let dev_stdout_cstr = path_to_cstring(&merged_dev.join("stdout"))?;
            let dev_stderr_cstr = path_to_cstring(&merged_dev.join("stderr"))?;

            let (pid_r, pid_w) = create_cloexec_pipe()?;
            let (err_r, err_w) = create_cloexec_pipe()?;

            // SAFETY: Post-fork child invokes only async-signal-safe syscalls on pre-allocated data.
            let monitor_pid = unsafe { libc::fork() };
            if monitor_pid < 0 {
                return Err(io::Error::last_os_error());
            }

            if monitor_pid == 0 {
                let pid_w_fd = pid_w.as_raw_fd();
                let err_w_fd = err_w.as_raw_fd();

                // SAFETY: Child A is single-threaded and only invokes raw POSIX/Linux syscalls.
                unsafe {
                    let _ = libc::setpgid(0, 0);
                    let _ = libc::close(pid_r.as_raw_fd());
                    let _ = libc::close(err_r.as_raw_fd());

                    // Unshare PID/MNT/UTS/IPC (intentionally sharing guest NET for 127.0.0.1).
                    if libc::unshare(
                        libc::CLONE_NEWPID
                            | libc::CLONE_NEWNS
                            | libc::CLONE_NEWUTS
                            | libc::CLONE_NEWIPC,
                    ) != 0
                    {
                        report_err_and_exit(err_w_fd, STAGE_UNSHARE);
                    }

                    if libc::mount(
                        std::ptr::null(),
                        c"/".as_ptr(),
                        std::ptr::null(),
                        libc::MS_REC | libc::MS_PRIVATE,
                        std::ptr::null(),
                    ) != 0
                    {
                        report_err_and_exit(err_w_fd, STAGE_MOUNT_PRIVATE);
                    }

                    let _ = libc::sethostname(id_cstr.as_ptr(), id_len);

                    if libc::mount(
                        c"tmpfs".as_ptr(),
                        merged_dev_cstr.as_ptr(),
                        c"tmpfs".as_ptr(),
                        libc::MS_NOSUID,
                        c"mode=0755,size=65536".as_ptr().cast(),
                    ) != 0
                    {
                        report_err_and_exit(err_w_fd, STAGE_DEV_MOUNT);
                    }

                    let prev_umask = libc::umask(0);
                    let char_mode = (libc::S_IFCHR | 0o666) as libc::mode_t;
                    let _ = libc::mknod(dev_null_cstr.as_ptr(), char_mode, linux_makedev(1, 3));
                    let _ = libc::mknod(dev_zero_cstr.as_ptr(), char_mode, linux_makedev(1, 5));
                    let _ = libc::mknod(dev_full_cstr.as_ptr(), char_mode, linux_makedev(1, 7));
                    let _ = libc::mknod(dev_random_cstr.as_ptr(), char_mode, linux_makedev(1, 8));
                    let _ = libc::mknod(dev_urandom_cstr.as_ptr(), char_mode, linux_makedev(1, 9));
                    let _ = libc::symlink(c"/proc/self/fd".as_ptr(), dev_fd_cstr.as_ptr());
                    let _ = libc::symlink(c"/proc/self/fd/0".as_ptr(), dev_stdin_cstr.as_ptr());
                    let _ = libc::symlink(c"/proc/self/fd/1".as_ptr(), dev_stdout_cstr.as_ptr());
                    let _ = libc::symlink(c"/proc/self/fd/2".as_ptr(), dev_stderr_cstr.as_ptr());
                    let _ = libc::umask(prev_umask);

                    let gpid = libc::fork();
                    if gpid < 0 {
                        report_err_and_exit(err_w_fd, STAGE_FORK2);
                    }
                    if gpid == 0 {
                        let _ = libc::close(pid_w_fd);
                        let _ = libc::prctl(
                            libc::PR_SET_PDEATHSIG,
                            libc::SIGKILL as libc::c_ulong,
                            0,
                            0,
                            0,
                        );

                        // Attach ONLY grandchild B (container PID 1) to the container cgroup so
                        // freezing the cgroup never freezes monitor Child A.
                        if let Some(ref cg_procs) = cgroup_procs_cstr {
                            let fd =
                                libc::open(cg_procs.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                            if fd >= 0 {
                                let _ = libc::write(fd, b"0\n".as_ptr().cast(), 2);
                                let _ = libc::close(fd);
                            }
                        }

                        if libc::chdir(merged_cstr.as_ptr()) != 0 {
                            report_err_and_exit(err_w_fd, STAGE_CHDIR_ROOT);
                        }
                        if libc::chroot(c".".as_ptr()) != 0 {
                            report_err_and_exit(err_w_fd, STAGE_CHROOT);
                        }
                        if libc::chdir(c"/".as_ptr()) != 0 {
                            report_err_and_exit(err_w_fd, STAGE_CHDIR_ROOT);
                        }

                        if libc::mount(
                            c"proc".as_ptr(),
                            c"/proc".as_ptr(),
                            c"proc".as_ptr(),
                            libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
                            std::ptr::null(),
                        ) != 0
                        {
                            report_err_and_exit(err_w_fd, STAGE_MOUNT_PROC);
                        }

                        if libc::chdir(workdir_cstr.as_ptr()) != 0 {
                            report_err_and_exit(err_w_fd, STAGE_WORKDIR);
                        }

                        let devnull_fd = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
                        if devnull_fd >= 0 {
                            let _ = libc::dup2(devnull_fd, 0);
                            let _ = libc::dup2(devnull_fd, 1);
                            let _ = libc::dup2(devnull_fd, 2);
                            if devnull_fd > 2 {
                                let _ = libc::close(devnull_fd);
                            }
                        }

                        let _ = libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                        let _ = libc::signal(libc::SIGINT, libc::SIG_DFL);
                        let _ = libc::signal(libc::SIGTERM, libc::SIG_DFL);
                        let _ = libc::signal(libc::SIGCHLD, libc::SIG_DFL);

                        libc::execve(exec_cstr.as_ptr(), argv_ptrs.as_ptr(), env_ptrs.as_ptr());
                        report_err_and_exit(err_w_fd, STAGE_EXEC);
                    }

                    // Child A: report grandchild B's host PID to parent, close CLOEXEC pipe ends,
                    // then wait on grandchild B until it exits.
                    let pid_bytes = (gpid as i32).to_be_bytes();
                    let _ = libc::write(pid_w_fd, pid_bytes.as_ptr().cast(), pid_bytes.len());
                    let _ = libc::close(pid_w_fd);
                    let _ = libc::close(err_w_fd);

                    let mut status: libc::c_int = 0;
                    loop {
                        let waited = libc::waitpid(gpid, &mut status, 0);
                        if waited < 0 {
                            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                                continue;
                            }
                            libc::_exit(1);
                        }
                        break;
                    }
                    libc::_exit(decode_wait_status(status));
                }
            }

            drop(pid_w);
            drop(err_w);

            let pid_bytes =
                read_fd_until_eof_bounded(pid_r.as_raw_fd(), 4, Duration::from_secs(10));
            let err_bytes =
                read_fd_until_eof_bounded(err_r.as_raw_fd(), 8, Duration::from_secs(10));

            if pid_bytes.len() != 4 || !err_bytes.is_empty() {
                // SAFETY: Reap failed monitor child before returning error.
                unsafe {
                    let _ = libc::kill(-monitor_pid, libc::SIGKILL);
                    let _ = libc::kill(monitor_pid, libc::SIGKILL);
                    let mut st: libc::c_int = 0;
                    let _ = libc::waitpid(monitor_pid, &mut st, 0);
                }
                if err_bytes.len() >= 5 {
                    let errno = i32::from_be_bytes([
                        err_bytes[1],
                        err_bytes[2],
                        err_bytes[3],
                        err_bytes[4],
                    ]);
                    return Err(io::Error::from_raw_os_error(errno));
                }
                return Err(io::Error::other("persistent container startup failed"));
            }

            let container_pid =
                i32::from_be_bytes([pid_bytes[0], pid_bytes[1], pid_bytes[2], pid_bytes[3]])
                    as libc::pid_t;
            if container_pid <= 0 {
                return Err(io::Error::other("invalid container pid reported"));
            }

            let (mounts, disarmed_base, cgroup_dir) = guard.disarm();
            let slot = PersistentContainer {
                monitor_pid,
                container_pid,
                merged_dir,
                base_dir: disarmed_base,
                mounts,
                cgroup_dir,
                frozen: false,
                exit_code: None,
            };

            {
                let mut slots = self
                    .slots
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                slots.insert(input.id.clone(), ContainerSlot::Active(slot));
                reservation.disarm();
            }

            let start_us = start_time.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            Ok(ContainerStartOutcome {
                pid: container_pid as u32,
                erofs_mount_us,
                overlay_mount_us,
                start_us,
            })
        }

        fn exec_container(&self, input: &ContainerExecInput) -> io::Result<ContainerExecOutcome> {
            let (container_pid, merged_dir, cgroup_dir) = {
                let mut slots = self
                    .slots
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(slot) = slots.get_mut(&input.id) else {
                    return Err(io::Error::from(io::ErrorKind::NotFound));
                };
                let ContainerSlot::Active(ctr) = slot else {
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                };
                ctr.refresh_exit_status();
                if ctr.exit_code.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "container has already exited",
                    ));
                }
                if ctr.frozen {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "container is frozen",
                    ));
                }
                (
                    ctr.container_pid,
                    ctr.merged_dir.clone(),
                    ctr.cgroup_dir.clone(),
                )
            };

            let proc_base = PathBuf::from(format!("/proc/{container_pid}"));
            let open_ns = |rel: &str, is_dir: bool| -> io::Result<OwnedFd> {
                open_readonly_cloexec(&proc_base.join(rel), is_dir).map_err(|err| {
                    if err.kind() == io::ErrorKind::NotFound {
                        io::Error::new(io::ErrorKind::BrokenPipe, "container exited before setns")
                    } else {
                        err
                    }
                })
            };

            let ipc_fd = open_ns("ns/ipc", false)?;
            let uts_fd = open_ns("ns/uts", false)?;
            let pid_fd = open_ns("ns/pid", false)?;
            let mnt_fd = open_ns("ns/mnt", false)?;
            let root_fd = open_ns("root", true)?;

            let cgroup_procs_cstr = cgroup_dir
                .as_ref()
                .and_then(|cg| path_to_cstring(&cg.join("cgroup.procs")).ok());

            let resolved_exec =
                resolve_container_exec_path(&merged_dir, &input.argv[0], &input.env);
            let exec_cstr = CString::new(resolved_exec)
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let argv_cstrings: Vec<CString> = input
                .argv
                .iter()
                .map(|a| CString::new(a.as_str()))
                .collect::<Result<_, _>>()
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let mut argv_ptrs: Vec<*const libc::c_char> =
                argv_cstrings.iter().map(|s| s.as_ptr()).collect();
            argv_ptrs.push(std::ptr::null());

            let effective_env = build_container_env(&input.env);
            let env_cstrings: Vec<CString> = effective_env
                .iter()
                .map(|e| CString::new(e.as_str()))
                .collect::<Result<_, _>>()
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let mut env_ptrs: Vec<*const libc::c_char> =
                env_cstrings.iter().map(|s| s.as_ptr()).collect();
            env_ptrs.push(std::ptr::null());

            let workdir_cstr = CString::new(input.workdir.as_str())
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;

            let (stdout_r, stdout_w) = create_cloexec_pipe()?;
            let (stderr_r, stderr_w) = create_cloexec_pipe()?;
            let (err_r, err_w) = create_cloexec_pipe()?;

            let exec_start = Instant::now();
            // SAFETY: Post-fork child executes only async-signal-safe syscalls on pre-allocated data.
            let child_pid = unsafe { libc::fork() };
            if child_pid < 0 {
                return Err(io::Error::last_os_error());
            }

            if child_pid == 0 {
                let out_w_fd = stdout_w.as_raw_fd();
                let err_stream_w_fd = stderr_w.as_raw_fd();
                let err_pipe_w_fd = err_w.as_raw_fd();

                // SAFETY: Child A is single-threaded and only invokes raw POSIX/Linux syscalls.
                unsafe {
                    let _ = libc::setpgid(0, 0);
                    let _ = libc::close(stdout_r.as_raw_fd());
                    let _ = libc::close(stderr_r.as_raw_fd());
                    let _ = libc::close(err_r.as_raw_fd());

                    if let Some(ref cg_procs) = cgroup_procs_cstr {
                        let fd = libc::open(cg_procs.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                        if fd >= 0 {
                            let _ = libc::write(fd, b"0\n".as_ptr().cast(), 2);
                            let _ = libc::close(fd);
                        }
                    }

                    if libc::setns(ipc_fd.as_raw_fd(), libc::CLONE_NEWIPC) != 0
                        || libc::setns(uts_fd.as_raw_fd(), libc::CLONE_NEWUTS) != 0
                        || libc::setns(pid_fd.as_raw_fd(), libc::CLONE_NEWPID) != 0
                        || libc::setns(mnt_fd.as_raw_fd(), libc::CLONE_NEWNS) != 0
                    {
                        report_err_and_exit(err_pipe_w_fd, STAGE_SETNS);
                    }

                    // Enter the container's chroot rootfs (fs_struct is not inherited from mount ns).
                    if libc::fchdir(root_fd.as_raw_fd()) != 0 {
                        report_err_and_exit(err_pipe_w_fd, STAGE_CHDIR_ROOT);
                    }
                    if libc::chroot(c".".as_ptr()) != 0 {
                        report_err_and_exit(err_pipe_w_fd, STAGE_CHROOT);
                    }
                    if libc::chdir(c"/".as_ptr()) != 0 {
                        report_err_and_exit(err_pipe_w_fd, STAGE_CHDIR_ROOT);
                    }

                    // Fork again so grandchild B joins the target PID namespace.
                    let gpid = libc::fork();
                    if gpid < 0 {
                        report_err_and_exit(err_pipe_w_fd, STAGE_FORK2);
                    }
                    if gpid == 0 {
                        let _ = libc::prctl(
                            libc::PR_SET_PDEATHSIG,
                            libc::SIGKILL as libc::c_ulong,
                            0,
                            0,
                            0,
                        );

                        if libc::chdir(workdir_cstr.as_ptr()) != 0 {
                            report_err_and_exit(err_pipe_w_fd, STAGE_WORKDIR);
                        }

                        let devnull_fd = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY);
                        if devnull_fd > 0 {
                            let _ = libc::dup2(devnull_fd, 0);
                            let _ = libc::close(devnull_fd);
                        }
                        if out_w_fd != 1 {
                            let _ = libc::dup2(out_w_fd, 1);
                            let _ = libc::close(out_w_fd);
                        } else {
                            clear_cloexec(1);
                        }
                        if err_stream_w_fd != 2 {
                            let _ = libc::dup2(err_stream_w_fd, 2);
                            let _ = libc::close(err_stream_w_fd);
                        } else {
                            clear_cloexec(2);
                        }

                        let _ = libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                        let _ = libc::signal(libc::SIGINT, libc::SIG_DFL);
                        let _ = libc::signal(libc::SIGTERM, libc::SIG_DFL);
                        let _ = libc::signal(libc::SIGCHLD, libc::SIG_DFL);

                        libc::execve(exec_cstr.as_ptr(), argv_ptrs.as_ptr(), env_ptrs.as_ptr());
                        report_err_and_exit(err_pipe_w_fd, STAGE_EXEC);
                    }

                    let _ = libc::close(out_w_fd);
                    let _ = libc::close(err_stream_w_fd);
                    let _ = libc::close(err_pipe_w_fd);

                    let mut status: libc::c_int = 0;
                    loop {
                        let waited = libc::waitpid(gpid, &mut status, 0);
                        if waited < 0 {
                            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                                continue;
                            }
                            libc::_exit(1);
                        }
                        break;
                    }
                    libc::_exit(decode_wait_status(status));
                }
            }

            drop(stdout_w);
            drop(stderr_w);
            drop(err_w);
            drop(ipc_fd);
            drop(uts_fd);
            drop(pid_fd);
            drop(mnt_fd);
            drop(root_fd);

            let (exit_code, stdout, stderr, exec_us) = collect_child_io_and_wait(
                child_pid,
                stdout_r,
                stderr_r,
                err_r,
                exec_start,
                input.timeout_ms,
                input.max_output_bytes,
            )?;

            Ok(ContainerExecOutcome {
                exit_code,
                stdout,
                stderr,
                exec_us,
            })
        }

        fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
            let mut slots = self
                .slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut out = Vec::with_capacity(slots.len());
            for (id, slot) in slots.iter_mut() {
                let ContainerSlot::Active(ctr) = slot else {
                    continue;
                };
                ctr.refresh_exit_status();
                let state = if ctr.exit_code.is_some() {
                    "exited"
                } else if ctr.frozen {
                    "frozen"
                } else {
                    "running"
                };
                let memory_current_bytes = ctr
                    .cgroup_dir
                    .as_ref()
                    .and_then(|cg| fs::read_to_string(cg.join("memory.current")).ok())
                    .map(|content| parse_cgroup_memory_current(&content))
                    .unwrap_or(0);
                out.push(ContainerSummary {
                    id: id.clone(),
                    pid: ctr.container_pid as u32,
                    state: state.to_owned(),
                    exit_code: ctr.exit_code.unwrap_or(0),
                    memory_current_bytes,
                });
            }
            Ok(out)
        }

        fn freeze_container(&self, id: &str) -> io::Result<ContainerFreezeOutcome> {
            self.set_cgroup_frozen(id, true)
        }

        fn thaw_container(&self, id: &str) -> io::Result<ContainerFreezeOutcome> {
            self.set_cgroup_frozen(id, false)
        }

        fn stop_container(&self, id: &str, grace_ms: u32) -> io::Result<ContainerStopOutcome> {
            let removed = {
                let mut slots = self
                    .slots
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match slots.get(id) {
                    None => return Err(io::Error::from(io::ErrorKind::NotFound)),
                    Some(ContainerSlot::Starting) => {
                        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                    }
                    Some(ContainerSlot::Active(_)) => slots.remove(id),
                }
            };
            let Some(ContainerSlot::Active(ctr)) = removed else {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            };
            Ok(stop_persistent_container(ctr, grace_ms))
        }

        fn stop_all_containers(&self) {
            let drained: Vec<PersistentContainer> = {
                let mut slots = self
                    .slots
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let keys: Vec<String> = slots.keys().cloned().collect();
                let mut active = Vec::new();
                for key in keys {
                    if let Some(ContainerSlot::Active(ctr)) = slots.remove(&key) {
                        active.push(ctr);
                    }
                }
                active
            };
            for ctr in drained {
                let _ = stop_persistent_container(ctr, 500);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::Mutex};

    fn sample_input() -> ContainerRunInput {
        ContainerRunInput {
            id: "ctr-test_01".to_owned(),
            erofs_devices: vec!["/dev/vda".to_owned()],
            argv: vec!["/bin/sh".to_owned(), "-c".to_owned(), "echo hi".to_owned()],
            env: vec!["FOO=bar".to_owned()],
            workdir: "/".to_owned(),
            memory_max_bytes: Some(64 * 1024 * 1024),
            timeout_ms: 5_000,
            max_output_bytes: 16_384,
        }
    }

    #[test]
    fn validates_container_inputs_strictly() {
        assert!(validate_container_input(&sample_input()).is_ok());

        for bad_id in ["", "../x", "a/b", "bad.id", "space id"] {
            let mut input = sample_input();
            input.id = bad_id.to_owned();
            assert!(validate_container_input(&input).is_err());
        }
        let mut long_id = sample_input();
        long_id.id = "x".repeat(65);
        assert!(validate_container_input(&long_id).is_err());

        for bad_dev in ["", "/dev/vda1", "/dev/sda", "/dev/vdA", "/etc/passwd"] {
            let mut input = sample_input();
            input.erofs_devices = vec![bad_dev.to_owned()];
            assert!(validate_container_input(&input).is_err());
        }
        let mut empty_devs = sample_input();
        empty_devs.erofs_devices.clear();
        assert!(validate_container_input(&empty_devs).is_err());

        let mut empty_argv = sample_input();
        empty_argv.argv.clear();
        assert!(validate_container_input(&empty_argv).is_err());

        let mut bad_wd = sample_input();
        bad_wd.workdir = "/app/../etc".to_owned();
        assert!(validate_container_input(&bad_wd).is_err());

        let mut zero_mem = sample_input();
        zero_mem.memory_max_bytes = Some(0);
        assert!(validate_container_input(&zero_mem).is_err());

        let mut zero_timeout = sample_input();
        zero_timeout.timeout_ms = 0;
        assert!(validate_container_input(&zero_timeout).is_err());
    }

    #[test]
    fn parses_cgroup_events_and_memory_current() {
        assert_eq!(
            parse_cgroup_frozen_state("populated 1\nfrozen 1\n"),
            Some(true)
        );
        assert_eq!(
            parse_cgroup_frozen_state("populated 1\nfrozen 0\n"),
            Some(false)
        );
        assert_eq!(parse_cgroup_frozen_state("populated 1\n"), None);
        assert_eq!(parse_cgroup_memory_current("4194304\n"), 4_194_304);
        assert_eq!(parse_cgroup_memory_current("not-a-number"), 0);
    }

    #[test]
    fn bounds_and_sanitizes_stdout_and_stderr_safely() {
        // Replaces interior NUL bytes and invalid UTF-8 without panicking.
        let cleaned = sanitize_and_truncate_output(b"hi\0\xffworld", 64);
        assert!(!cleaned.contains('\0'));
        assert!(cleaned.starts_with("hi"));
        assert!(cleaned.ends_with("world"));

        // Combined stdout + stderr stay strictly below MAX_CONTAINER_OUTPUT_BYTES.
        let big_out = vec![b'a'; 50_000];
        let big_err = vec![b'b'; 50_000];
        let (out, err) = bound_container_outputs(&big_out, &big_err, 65_536);
        assert!(out.len() + err.len() <= MAX_COMBINED_OUTPUT_BYTES);
        assert!(out.len() > 20_000);
        assert!(err.len() > 20_000);

        // Raw byte bounding preserves binary bytes while respecting combined frame headroom.
        let (raw_out, raw_err) = bound_container_output_bytes(&big_out, &big_err, 65_536);
        assert!(raw_out.len() + raw_err.len() <= MAX_COMBINED_OUTPUT_BYTES);
        let (bin_out, bin_err) = bound_container_output_bytes(b"\x00\xffok", b"err", 64);
        assert_eq!(bin_out, b"\x00\xffok");
        assert_eq!(bin_err, b"err");
    }

    #[test]
    fn resolves_bare_program_names_inside_staged_rootfs() {
        let dir = std::env::temp_dir().join(format!(
            "hack-vm-agent-container-path-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("usr/bin")).unwrap();
        fs::write(dir.join("usr/bin/mytool"), b"#!/bin/sh\n").unwrap();

        assert_eq!(
            resolve_container_exec_path(&dir, "mytool", &[]),
            "/usr/bin/mytool"
        );
        assert_eq!(resolve_container_exec_path(&dir, "/bin/sh", &[]), "/bin/sh");
        assert_eq!(
            resolve_container_exec_path(&dir, "missing-bin", &[]),
            "missing-bin"
        );

        let env_with_default = build_container_env(&["FOO=1".to_owned()]);
        assert!(env_with_default.iter().any(|e| e.starts_with("PATH=")));
        let env_with_custom = build_container_env(&["PATH=/custom".to_owned()]);
        assert_eq!(env_with_custom, vec!["PATH=/custom".to_owned()]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn handle_container_run_dispatches_and_bounds_output() {
        struct RecordingRuntime {
            seen: Mutex<Vec<ContainerRunInput>>,
        }
        impl ContainerOps for RecordingRuntime {
            fn run_container(&self, input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                self.seen.lock().unwrap().push(input.clone());
                Ok(ContainerRunOutcome {
                    exit_code: 0,
                    stdout: b"hello\0container\n".to_vec(),
                    stderr: b"warn\n".to_vec(),
                    erofs_mount_us: 320,
                    overlay_mount_us: 180,
                    exec_us: 1_200,
                    total_us: 1_900,
                })
            }
        }

        let runtime = RecordingRuntime {
            seen: Mutex::new(Vec::new()),
        };
        let reply = handle_container_run(&runtime, sample_input());
        assert_eq!(
            reply,
            Response::ContainerRunResult {
                id: "ctr-test_01".to_owned(),
                exit_code: 0,
                stdout: "hello\u{FFFD}container\n".to_owned(),
                stderr: "warn\n".to_owned(),
                erofs_mount_us: 320,
                overlay_mount_us: 180,
                exec_us: 1_200,
                total_us: 1_900,
            }
        );
        assert_eq!(runtime.seen.lock().unwrap().len(), 1);

        let mut bad = sample_input();
        bad.id = "../bad".to_owned();
        assert_eq!(handle_container_run(&runtime, bad), Response::Invalid {});
        assert_eq!(runtime.seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn handle_persistent_container_handlers_validate_and_map_errors() {
        struct MockPersistent;
        impl ContainerOps for MockPersistent {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                if input.id == "dup" {
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                }
                if input.id == "full" {
                    return Err(io::Error::from(io::ErrorKind::OutOfMemory));
                }
                Ok(ContainerStartOutcome {
                    pid: 42,
                    erofs_mount_us: 200,
                    overlay_mount_us: 150,
                    start_us: 800,
                })
            }
            fn exec_container(
                &self,
                input: &ContainerExecInput,
            ) -> io::Result<ContainerExecOutcome> {
                if input.id == "missing" {
                    return Err(io::Error::from(io::ErrorKind::NotFound));
                }
                if input.id == "frozen" {
                    return Err(io::Error::from(io::ErrorKind::WouldBlock));
                }
                Ok(ContainerExecOutcome {
                    exit_code: 0,
                    stdout: b"ok\n".to_vec(),
                    stderr: Vec::new(),
                    exec_us: 333,
                })
            }
            fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
                Ok(vec![ContainerSummary {
                    id: "web".into(),
                    pid: 42,
                    state: "running".into(),
                    exit_code: 0,
                    memory_current_bytes: 2_097_152,
                }])
            }
            fn freeze_container(&self, id: &str) -> io::Result<ContainerFreezeOutcome> {
                if id == "missing" {
                    return Err(io::Error::from(io::ErrorKind::NotFound));
                }
                Ok(ContainerFreezeOutcome {
                    frozen: true,
                    elapsed_us: 45,
                })
            }
            fn thaw_container(&self, _id: &str) -> io::Result<ContainerFreezeOutcome> {
                Ok(ContainerFreezeOutcome {
                    frozen: false,
                    elapsed_us: 30,
                })
            }
            fn stop_container(&self, id: &str, _grace_ms: u32) -> io::Result<ContainerStopOutcome> {
                if id == "missing" {
                    return Err(io::Error::from(io::ErrorKind::NotFound));
                }
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 900,
                })
            }
        }

        let rt = MockPersistent;
        let start_in = |id: &str| ContainerStartInput {
            id: id.into(),
            erofs_devices: vec!["/dev/vda".into()],
            argv: vec!["/bin/sh".into()],
            env: vec![],
            workdir: "/".into(),
            memory_max_mib: 64,
        };
        assert_eq!(
            handle_container_start(&rt, start_in("web")),
            Response::ContainerStarted {
                id: "web".into(),
                pid: 42,
                erofs_mount_us: 200,
                overlay_mount_us: 150,
                start_us: 800,
            }
        );
        assert_eq!(
            handle_container_start(&rt, start_in("dup")),
            Response::Conflict {}
        );
        assert_eq!(
            handle_container_start(&rt, start_in("full")),
            Response::Full {}
        );
        assert_eq!(
            handle_container_start(&rt, start_in("../bad")),
            Response::Invalid {}
        );

        let exec_in = |id: &str| ContainerExecInput {
            id: id.into(),
            argv: vec!["/bin/echo".into(), "ok".into()],
            env: vec![],
            workdir: "/".into(),
            timeout_ms: 1_000,
            max_output_bytes: 1_024,
        };
        assert_eq!(
            handle_container_exec(&rt, exec_in("web")),
            Response::ContainerExecResult {
                exit_code: 0,
                stdout: b"ok\n".to_vec(),
                stderr: Vec::new(),
                exec_us: 333,
            }
        );
        assert_eq!(
            handle_container_exec(&rt, exec_in("missing")),
            Response::Absent {}
        );
        assert_eq!(
            handle_container_exec(&rt, exec_in("frozen")),
            Response::Conflict {}
        );

        assert_eq!(
            handle_container_ps(&rt),
            Response::ContainerPsResult {
                containers: vec![ContainerSummary {
                    id: "web".into(),
                    pid: 42,
                    state: "running".into(),
                    exit_code: 0,
                    memory_current_bytes: 2_097_152,
                }],
            }
        );
        assert_eq!(
            handle_container_freeze(&rt, "web".into()),
            Response::ContainerFreezeResult {
                id: "web".into(),
                frozen: true,
                elapsed_us: 45,
            }
        );
        assert_eq!(
            handle_container_freeze(&rt, "missing".into()),
            Response::Absent {}
        );
        assert_eq!(
            handle_container_thaw(&rt, "web".into()),
            Response::ContainerThawResult {
                id: "web".into(),
                frozen: false,
                elapsed_us: 30,
            }
        );
        assert_eq!(
            handle_container_stop(&rt, "web".into(), 1_000),
            Response::ContainerStopped {
                id: "web".into(),
                exit_code: 0,
                stop_us: 900,
            }
        );
        assert_eq!(
            handle_container_stop(&rt, "web".into(), 60_001),
            Response::Invalid {}
        );
        assert_eq!(
            handle_container_stop(&rt, "missing".into(), 0),
            Response::Absent {}
        );
    }
}
