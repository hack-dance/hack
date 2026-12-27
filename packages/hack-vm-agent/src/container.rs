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

use hack_vm_protocol::{
    ContainerBindMount, ContainerStopSignal, ContainerSummary, MAX_CONTAINER_HOSTS,
    MAX_CONTAINER_LOG_TAIL_LINES, MAX_CONTAINER_MOUNTS, MAX_CONTAINER_OUTPUT_BYTES, Response,
    is_valid_container_host, is_valid_container_mount_source, is_valid_container_mount_target,
    is_valid_container_user,
};
use std::{
    collections::{HashMap, VecDeque},
    io,
    path::{Path, PathBuf},
};

/// Default `PATH` injected inside a container when the caller omits `PATH=...`.
const DEFAULT_CONTAINER_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// Maximum combined stdout + stderr bytes packed into one container response frame,
/// leaving headroom below `MAX_FRAME` for the header, container ID, and timing fields.
const MAX_COMBINED_OUTPUT_BYTES: usize = MAX_CONTAINER_OUTPUT_BYTES - 1024;
/// Maximum concurrent persistent containers managed by the runtime.
pub const MAX_PERSISTENT_CONTAINERS: usize = 32;
/// Maximum graceful stop wait budget in milliseconds (`0..=60_000`).
pub const MAX_CONTAINER_GRACE_MS: u32 = 60_000;
/// Maximum per-call blocking wait window in milliseconds accepted by `ContainerWait` and `ContainerWaitReady`.
pub const MAX_CONTAINER_WAIT_TIMEOUT_MS: u32 = 30_000;
/// Minimum in-guest health probe retry interval in milliseconds (`ContainerWaitReady`).
pub const MIN_CONTAINER_HEALTH_INTERVAL_MS: u32 = 10;
/// Maximum in-guest health probe retry interval in milliseconds (`ContainerWaitReady`).
pub const MAX_CONTAINER_HEALTH_INTERVAL_MS: u32 = 1_000;
/// Minimum per-probe execution timeout in milliseconds (`ContainerWaitReady`).
pub const MIN_CONTAINER_HEALTH_PROBE_TIMEOUT_MS: u32 = 50;
/// Maximum per-probe execution timeout in milliseconds (`ContainerWaitReady`).
pub const MAX_CONTAINER_HEALTH_PROBE_TIMEOUT_MS: u32 = 5_000;
/// Maximum simultaneous blocking `ContainerWait` RPCs permitted by the runtime (8, below the
/// 16-peer listener connection cap so blocking waits alone cannot exhaust peer admission;
/// other active or idle sessions still share the overall peer limit).
#[cfg(target_os = "linux")]
pub const MAX_CONCURRENT_CONTAINER_WAITERS: usize = 8;
/// Default unprivileged workload UID (`nobody`) applied before container `execve`.
pub const DEFAULT_WORKLOAD_UID: u32 = 65_534;
/// Default unprivileged workload GID (`nogroup`) applied before container `execve`.
pub const DEFAULT_WORKLOAD_GID: u32 = 65_534;
/// Default retained ring buffer size per stream (`stdout` and `stderr`) for each persistent
/// container (`128 KiB` per stream = `256 KiB` per container, `<= 8 MiB` across 32 containers).
pub const DEFAULT_CONTAINER_LOG_RING_BYTES: usize = 128 * 1024;
/// Maximum bytes read from a container's `/etc/passwd` or `/etc/group` when resolving non-root users.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const MAX_ROOTFS_IDENTITY_FILE_BYTES: usize = 256 * 1024;
/// Maximum bytes drained from one pipe descriptor per poll pass so continuously readable pipes
/// cannot starve deadline enforcement.
pub const MAX_DRAIN_BYTES_PER_PASS: usize = 64 * 1024;

/// Explicit credential and Linux capability policy applied to every container workload
/// (`ContainerRun`, `ContainerStart`, and `ContainerExec`) immediately before `execve`.
///
/// Because direct containers share the guest loopback network namespace while setup runs as guest
/// root, every workload drops to an unprivileged UID/GID with all supplementary groups cleared,
/// all Linux capabilities cleared (bounding, ambient, effective, permitted, inheritable), and
/// `PR_SET_NO_NEW_PRIVS` enabled so privileges cannot be regained across `execve`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkloadPrivilegePolicy {
    /// Real, effective, and saved user ID for the container workload.
    pub uid: u32,
    /// Real, effective, and saved group ID for the container workload.
    pub gid: u32,
    /// Drop all Linux capability sets (bounding, ambient, effective, permitted, inheritable).
    pub drop_all_capabilities: bool,
    /// Set `PR_SET_NO_NEW_PRIVS` to prevent setuid/setgid/file-cap privilege regain.
    pub no_new_privs: bool,
    /// Clear supplementary groups via `setgroups(0, NULL)`.
    pub clear_supplementary_groups: bool,
}

impl WorkloadPrivilegePolicy {
    /// Default hardened policy enforced for all direct container workloads.
    pub const fn default_unprivileged() -> Self {
        Self {
            uid: DEFAULT_WORKLOAD_UID,
            gid: DEFAULT_WORKLOAD_GID,
            drop_all_capabilities: true,
            no_new_privs: true,
            clear_supplementary_groups: true,
        }
    }

    /// Returns `true` if this policy drops guest-root credentials (refusing both `0` and Linux's
    /// `u32::MAX` / `(uid_t)-1` no-op sentinel), clears all capabilities and supplementary groups,
    /// and blocks privilege regain.
    pub const fn is_fully_unprivileged(self) -> bool {
        self.uid != 0
            && self.uid != u32::MAX
            && self.gid != 0
            && self.gid != u32::MAX
            && self.drop_all_capabilities
            && self.no_new_privs
            && self.clear_supplementary_groups
    }
}

/// Validated inputs for a single `ContainerRun` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerRunInput {
    /// Strict container identifier (`[a-zA-Z0-9_-]{1,64}`).
    pub id: String,
    /// Topmost-first ordered EROFS block devices (`/dev/vd[a-z]`); index 0 is the highest
    /// OverlayFS `lowerdir` layer and the final entry is the base image layer.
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

/// Authoritative guest mount record published atomically by `ConfigureMount` / `MountDisk` for
/// container bind-mount authorization (`CAP_CONTAINER_MOUNTS`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredGuestMount {
    /// Canonical guest mountpoint directory path.
    pub guest_path: PathBuf,
    /// Effective read-only policy for this registered guest mount.
    pub readonly: bool,
    /// Captured `(st_dev, st_ino)` of `guest_path` when mounted on disk (verified post-fork).
    pub dev_ino: Option<(u64, u64)>,
}

/// Validated per-container directory bind mount resolved against a registered guest mount root
/// (`CAP_CONTAINER_MOUNTS`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerBindMountInput {
    /// Registered canonical guest mount root (from `ConfigureMount` / `MountDisk`) containing
    /// `source`. Guest setup walks from `/` through every segment of `allowed_root` and `source`
    /// with `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`.
    pub allowed_root: PathBuf,
    /// Expected `(st_dev, st_ino)` of `allowed_root` captured at mount registration time.
    pub expected_root_dev_ino: Option<(u64, u64)>,
    /// Canonical absolute guest directory path inside `allowed_root`.
    pub source: String,
    /// Canonical absolute destination directory path inside the container rootfs.
    pub target: String,
    /// When `true`, apply `MOUNT_ATTR_RDONLY` to the detached bind mount before attaching it.
    pub readonly: bool,
}

/// Validated inputs for starting a persistent container (`ContainerStart`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerStartInput {
    /// Strict container identifier (`[a-zA-Z0-9_-]{1,64}`).
    pub id: String,
    /// Topmost-first ordered EROFS block devices (`/dev/vd[a-z]`); index 0 is the highest
    /// OverlayFS `lowerdir` layer and the final entry is the base image layer.
    pub erofs_devices: Vec<String>,
    /// Program and arguments (`argv[0]` non-empty).
    pub argv: Vec<String>,
    /// Environment entries in `KEY=VALUE` format.
    pub env: Vec<String>,
    /// Absolute working directory inside the container rootfs.
    pub workdir: String,
    /// Optional cgroup v2 `memory.max` limit in MiB (`0` means unlimited).
    pub memory_max_mib: u32,
    /// When `true`, run a minimal built-in PID 1 init shim inside the container PID namespace
    /// that forwards graceful stop signals to the workload (PID 2) and reaps orphan zombies
    /// (`CAP_CONTAINER_INIT`).
    pub init: bool,
    /// Per-container directory bind mounts from registered guest shares/volumes into the
    /// container rootfs (`CAP_CONTAINER_MOUNTS`).
    pub mounts: Vec<ContainerBindMountInput>,
    /// Optional non-root user specification (`uid`, `uid:gid`, `name`, or `name:group`) resolved
    /// inside the container rootfs (`/etc/passwd`, `/etc/group`). Root (`0`) is always rejected.
    pub user: Option<String>,
    /// Loopback `/etc/hosts` service aliases (`127.0.0.1 <host>`) synthesized into the container's
    /// OverlayFS upperdir (`CAP_CONTAINER_CONFIG`).
    pub hosts: Vec<String>,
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

/// Outcome returned by [`ContainerOps::start_container_gen`] (`CAP_CONTAINER | CAP_CONTAINER_WAIT`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerStartGenOutcome {
    /// Host/root-namespace PID of container PID 1.
    pub pid: u32,
    /// Monotonic, strictly positive boot-scoped container generation (`>= 1`).
    pub generation: u64,
    /// Microseconds spent mounting EROFS layers.
    pub erofs_mount_us: u64,
    /// Microseconds spent mounting tmpfs + OverlayFS.
    pub overlay_mount_us: u64,
    /// Total elapsed microseconds to launch the container.
    pub start_us: u64,
}

/// Outcome returned by [`ContainerOps::wait_container`] (`CAP_CONTAINER | CAP_CONTAINER_WAIT`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerWaitOutcome {
    /// `true` if the exact `(id, generation)` exited before `timeout_ms`; `false` on timeout.
    pub exited: bool,
    /// Decoded exit code when `exited` is `true` (`0` when `exited` is `false`).
    pub exit_code: i32,
    /// Elapsed microseconds spent waiting.
    pub wait_us: u64,
}

/// Validated inputs for generation-bound in-guest readiness orchestration
/// (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_WAIT_READY`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerWaitReadyInput {
    /// Strict container identifier (`[a-zA-Z0-9_-]{1,64}`).
    pub id: String,
    /// Monotonic boot-scoped generation captured at container start (`>= 1`).
    pub generation: u64,
    /// Health probe program and arguments (`argv[0]` non-empty).
    pub argv: Vec<String>,
    /// Environment entries in `KEY=VALUE` format.
    pub env: Vec<String>,
    /// Absolute working directory inside the container rootfs.
    pub workdir: String,
    /// Aggregate wait window in milliseconds (`1..=30_000`).
    pub timeout_ms: u32,
    /// Delay between failed probes in milliseconds (`10..=1_000`).
    pub interval_ms: u32,
    /// Maximum runtime of a single probe in milliseconds (`50..=5_000`).
    pub probe_timeout_ms: u32,
}

/// Outcome returned by [`ContainerOps::wait_container_ready`]
/// (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_WAIT_READY`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerWaitReadyOutcome {
    /// `true` iff the probe exited `0` while `(id, generation)` remained live.
    pub ready: bool,
    /// `true` iff `(id, generation)` exited before passing readiness.
    pub container_exited: bool,
    /// Container exit code if `container_exited`, last failed probe exit code on timeout, or `0`.
    pub exit_code: i32,
    /// Number of health probe executions attempted in this call.
    pub attempts: u32,
    /// Elapsed microseconds spent waiting.
    pub wait_us: u64,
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

/// Validated inputs for one generation-bound single-shot container health probe
/// (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerHealthProbeInput {
    /// Strict container identifier (`[a-zA-Z0-9_-]{1,64}`).
    pub id: String,
    /// Monotonic boot-scoped generation captured at container start (`>= 1`).
    pub generation: u64,
    /// Health probe program and arguments (`argv[0]` non-empty).
    pub argv: Vec<String>,
    /// Environment entries in `KEY=VALUE` format.
    pub env: Vec<String>,
    /// Absolute working directory inside the container rootfs, or empty to inherit container workdir.
    pub workdir: String,
    /// Single-probe execution timeout in milliseconds (`1..=600_000`).
    pub timeout_ms: u32,
}

/// Outcome returned by [`ContainerOps::health_probe_container`] and
/// [`ContainerOps::health_probe_container_cancellable`]
/// (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerHealthProbeOutcome {
    /// Observed probe exit code, or the container's exit code when `container_exited` is `true`.
    pub exit_code: i32,
    /// `true` iff the guest enforced the configured probe timeout (distinct from an application
    /// process explicitly exiting with code `124`).
    pub timed_out: bool,
    /// `true` iff container `(id, generation)` exited before or during the health probe.
    pub container_exited: bool,
    /// Microseconds spent executing the probe.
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

/// Outcome returned by [`ContainerOps::logs_container`] (`CAP_CONTAINER | CAP_CONTAINER_LOGS`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerLogsOutcome {
    /// Bounded recent standard output bytes.
    pub stdout: Vec<u8>,
    /// Bounded recent standard error bytes.
    pub stderr: Vec<u8>,
    /// `true` if earlier stdout history was dropped or omitted by tail/byte limits.
    pub stdout_truncated: bool,
    /// `true` if earlier stderr history was dropped or omitted by tail/byte limits.
    pub stderr_truncated: bool,
    /// Total stdout bytes evicted from the ring buffer prior to this snapshot.
    pub stdout_dropped_bytes: u64,
    /// Total stderr bytes evicted from the ring buffer prior to this snapshot.
    pub stderr_dropped_bytes: u64,
}

/// Validated, private command for a single dedicated connection.
pub struct AttachedCommand {
    /// Service command and fresh environment.
    pub command: ContainerExecInput,
    /// Boot-scoped generation, checked again at launch.
    pub generation: u64,
    /// Allocate a separate writable layer for a one-off command.
    pub one_off: bool,
    /// Initial PTY dimensions (columns, rows), or ordinary pipes.
    pub terminal: Option<(u16, u16)>,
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

    /// Start a persistent container and return its monotonic boot-scoped `generation`
    /// (`CAP_CONTAINER | CAP_CONTAINER_WAIT`).
    fn start_container_gen(
        &self,
        _input: &ContainerStartInput,
    ) -> io::Result<ContainerStartGenOutcome> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// Block up to `timeout_ms` (`1..=30_000`) waiting for exact container `(id, generation)`
    /// (`generation >= 1`) to exit (`CAP_CONTAINER | CAP_CONTAINER_WAIT`).
    fn wait_container(
        &self,
        _id: &str,
        _generation: u64,
        _timeout_ms: u32,
    ) -> io::Result<ContainerWaitOutcome> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// Run bounded generation-bound in-guest health probes until the probe exits `0`, the
    /// container exits, or `timeout_ms` elapses
    /// (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_WAIT_READY`).
    fn wait_container_ready(
        &self,
        _input: &ContainerWaitReadyInput,
    ) -> io::Result<ContainerWaitReadyOutcome> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// Resolve the live service before accepting an attached command.
    fn attachment_generation(&self, _id: &str, _pid: u32, _one_off: bool) -> io::Result<u64> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// Run exactly one command and relay I/O until it exits or the peer goes away.
    fn attach(
        &self,
        _request: &AttachedCommand,
        _peer: std::os::fd::BorrowedFd<'_>,
    ) -> io::Result<i32> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// Execute a command inside a running persistent container via `setns`.
    fn exec_container(&self, _input: &ContainerExecInput) -> io::Result<ContainerExecOutcome> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// Execute one generation-bound single-shot container health probe without exposing
    /// stdout/stderr (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING`).
    fn health_probe_container(
        &self,
        _input: &ContainerHealthProbeInput,
    ) -> io::Result<ContainerHealthProbeOutcome> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// Execute one generation-bound single-shot container health probe that cancels and reaps the
    /// probe process group promptly if `cancel_peer_fd` disconnects.
    fn health_probe_container_cancellable(
        &self,
        input: &ContainerHealthProbeInput,
        _cancel_peer_fd: Option<libc::c_int>,
    ) -> io::Result<ContainerHealthProbeOutcome> {
        self.health_probe_container(input)
    }

    /// List persistent managed containers and their live status/memory usage.
    fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// Snapshot bounded recent stdout and stderr logs for a managed persistent container
    /// (running or exited, `CAP_CONTAINER | CAP_CONTAINER_LOGS`).
    fn logs_container(
        &self,
        _id: &str,
        _tail_lines: u32,
        _max_bytes: u32,
    ) -> io::Result<ContainerLogsOutcome> {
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

    /// Gracefully stop using an allowlisted OCI stop signal (`CAP_CONTAINER_STOP_SIGNAL`),
    /// reap, and unmount a persistent container.
    fn stop_container_with_signal(
        &self,
        id: &str,
        grace_ms: u32,
        signal: ContainerStopSignal,
    ) -> io::Result<ContainerStopOutcome> {
        if signal == ContainerStopSignal::Term {
            self.stop_container(id, grace_ms)
        } else {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    }

    /// Stop once, optionally reporting the measured wait before a confirmed escalation.
    /// Older runtimes cannot prove escalation from an exit status or cleanup duration.
    fn stop_container_report(
        &self,
        id: &str,
        grace_ms: u32,
        signal: ContainerStopSignal,
    ) -> io::Result<(ContainerStopOutcome, Option<u64>)> {
        self.stop_container_with_signal(id, grace_ms, signal)
            .map(|outcome| (outcome, None))
    }

    /// Gracefully stop (`SIGTERM` then `SIGKILL`), reap, and unmount a persistent container
    /// while retaining its writable overlay upper layer for the next [`Self::start_container`]
    /// of the same container ID (`CAP_CONTAINER | CAP_CONTAINER_PERSIST`).
    fn stop_container_keep_state(
        &self,
        _id: &str,
        _grace_ms: u32,
    ) -> io::Result<ContainerStopOutcome> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// Gracefully stop using an allowlisted OCI stop signal while retaining the container's
    /// writable overlay upper layer (`CAP_CONTAINER | CAP_CONTAINER_PERSIST | CAP_CONTAINER_STOP_SIGNAL`).
    fn stop_container_keep_state_with_signal(
        &self,
        id: &str,
        grace_ms: u32,
        signal: ContainerStopSignal,
    ) -> io::Result<ContainerStopOutcome> {
        if signal == ContainerStopSignal::Term {
            self.stop_container_keep_state(id, grace_ms)
        } else {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    }

    /// Atomically close admission for new container runs/starts/execs during shutdown.
    fn close_admission(&self) {}

    /// Stop all persistent containers and cancel/reap admitted one-shot runs during shutdown.
    /// Returns `true` only if all container work settled within the shutdown budget.
    fn stop_all_containers(&self) -> bool {
        true
    }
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

/// Check whether canonical path `path` equals `root` or is a strict path-segment subpath under `root`.
pub(crate) fn path_is_under_canonical_root(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Inspect `guest_path` by walking from `/` with `O_NOFOLLOW | O_DIRECTORY` on Unix to capture
/// its exact `(st_dev, st_ino)` at mount registration time.
///
/// Fails closed with `Err` if `guest_path` does not exist (`ENOENT`), or if any component is a
/// symlink or non-directory.
pub fn capture_registered_mount_dev_ino(guest_path: &str) -> io::Result<(u64, u64)> {
    let trimmed = guest_path.trim_end_matches('/');
    if !is_valid_container_mount_source(trimmed) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    #[cfg(unix)]
    {
        use std::ffi::CString;
        let dir_flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: Opening `/` and walking canonical non-`..` segments with `openat` + `O_NOFOLLOW`.
        unsafe {
            let mut cur = libc::open(
                c"/".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            );
            if cur < 0 {
                return Err(io::Error::last_os_error());
            }
            for seg in trimmed[1..].split('/') {
                let seg_c =
                    CString::new(seg).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
                let next = libc::openat(cur, seg_c.as_ptr(), dir_flags);
                let err = io::Error::last_os_error();
                let _ = libc::close(cur);
                if next < 0 {
                    return Err(err);
                }
                cur = next;
            }
            let mut st: libc::stat = std::mem::zeroed();
            let rc = libc::fstat(cur, &mut st);
            let err = io::Error::last_os_error();
            let _ = libc::close(cur);
            if rc != 0 {
                return Err(err);
            }
            Ok((st.st_dev as u64, st.st_ino as u64))
        }
    }
    #[cfg(not(unix))]
    {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// Resolve and authorize wire [`ContainerBindMount`] entries against the guest agent's dedicated
/// atomic mount authorization registry (populated exclusively by `ConfigureMount` / `MountDisk`).
pub fn resolve_container_bind_mounts(
    mounts: Vec<ContainerBindMount>,
    registered: &HashMap<String, RegisteredGuestMount>,
) -> Result<Vec<ContainerBindMountInput>, &'static str> {
    if mounts.len() > MAX_CONTAINER_MOUNTS {
        return Err("too many container bind mounts");
    }
    // Fold canonical registered roots; if multiple keys target the exact same root, stricter
    // read-only wins and conflicting `dev_ino` identities invalidate the root.
    #[derive(Clone, Copy)]
    struct RootPolicy {
        readonly: bool,
        dev_ino: Option<(u64, u64)>,
        identity_conflict: bool,
    }
    let mut normalized_roots: HashMap<String, RootPolicy> = HashMap::new();
    for entry in registered.values() {
        let Some(raw) = entry.guest_path.to_str() else {
            continue;
        };
        let trimmed = raw.trim_end_matches('/');
        if !is_valid_container_mount_source(trimmed) {
            continue;
        }
        normalized_roots
            .entry(trimmed.to_owned())
            .and_modify(|existing| {
                existing.readonly |= entry.readonly;
                match (existing.dev_ino, entry.dev_ino) {
                    (Some(a), Some(b)) if a != b => existing.identity_conflict = true,
                    (None, Some(b)) => existing.dev_ino = Some(b),
                    _ => {}
                }
            })
            .or_insert(RootPolicy {
                readonly: entry.readonly,
                dev_ino: entry.dev_ino,
                identity_conflict: false,
            });
    }

    let mut resolved = Vec::with_capacity(mounts.len());
    for (idx, mount) in mounts.iter().enumerate() {
        if !is_valid_container_mount_source(&mount.source) {
            return Err("invalid container bind mount source");
        }
        if !is_valid_container_mount_target(&mount.target) {
            return Err("invalid container bind mount target");
        }
        if mounts[..idx].iter().any(|prev| prev.target == mount.target) {
            return Err("duplicate container bind mount target");
        }
        let Some((matched_root, policy)) = normalized_roots
            .iter()
            .filter(|(root, _)| path_is_under_canonical_root(&mount.source, root))
            .max_by_key(|(root, _)| root.len())
        else {
            return Err("container bind mount source is not under a registered guest mount");
        };
        if policy.identity_conflict {
            return Err("conflicting mount identities for registered guest root");
        }
        if policy.readonly && !mount.readonly {
            return Err("read-write container bind mount cannot target a read-only guest mount");
        }
        resolved.push(ContainerBindMountInput {
            allowed_root: PathBuf::from(matched_root),
            expected_root_dev_ino: policy.dev_ino,
            source: mount.source.clone(),
            target: mount.target.clone(),
            readonly: mount.readonly,
        });
    }
    Ok(resolved)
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
    if input.mounts.len() > MAX_CONTAINER_MOUNTS {
        return Err("container bind mounts exceed maximum");
    }
    for (idx, mount) in input.mounts.iter().enumerate() {
        if !is_valid_container_mount_source(&mount.source) {
            return Err("invalid container bind mount source");
        }
        if !is_valid_container_mount_target(&mount.target) {
            return Err("invalid container bind mount target");
        }
        let Some(root) = mount.allowed_root.to_str() else {
            return Err("non-UTF8 container bind mount root");
        };
        if !is_valid_container_mount_source(root)
            || !path_is_under_canonical_root(&mount.source, root)
        {
            return Err("container bind mount source escapes allowed root");
        }
        if input.mounts[..idx]
            .iter()
            .any(|prev| prev.target == mount.target)
        {
            return Err("duplicate container bind mount target");
        }
    }
    if let Some(ref user) = input.user
        && !is_valid_container_user(user)
    {
        return Err("invalid container user specification");
    }
    if input.hosts.len() > MAX_CONTAINER_HOSTS {
        return Err("container hosts exceed maximum");
    }
    for (idx, host) in input.hosts.iter().enumerate() {
        if !is_valid_container_host(host) {
            return Err("invalid container host alias");
        }
        if input.hosts[..idx]
            .iter()
            .any(|prev| prev.eq_ignore_ascii_case(host))
        {
            return Err("duplicate container host alias");
        }
    }
    if !input.hosts.is_empty()
        && input
            .mounts
            .iter()
            .any(|m| m.target == "/etc" || m.target == "/etc/hosts")
    {
        return Err("container bind mount targeting /etc conflicts with configured /etc/hosts");
    }
    validate_argv_env_workdir(&input.argv, &input.env, &input.workdir)
}

/// Validate all fields of a [`ContainerExecInput`] before performing any OS side effects.
///
/// An empty `workdir` inherits the target container's configured startup working directory.
pub fn validate_container_exec_input(input: &ContainerExecInput) -> Result<(), &'static str> {
    if !is_valid_container_id(&input.id) {
        return Err("invalid container id");
    }
    let workdir_for_check = if input.workdir.is_empty() {
        "/"
    } else {
        input.workdir.as_str()
    };
    validate_argv_env_workdir(&input.argv, &input.env, workdir_for_check)?;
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

/// Build ordered candidate executable paths inside the container chroot from `argv[0]` and `PATH`
/// (or [`DEFAULT_CONTAINER_PATH`]).
///
/// Pre-allocating these candidates before `fork()` allows the container process to resolve bare
/// executable names inside the final chroot **after** private per-container bind mounts are active.
pub fn build_container_exec_candidates(program: &str, env: &[String]) -> Vec<String> {
    if program.contains('/') {
        return vec![program.to_owned()];
    }
    let path_value = env
        .iter()
        .find_map(|entry| entry.strip_prefix("PATH="))
        .unwrap_or(DEFAULT_CONTAINER_PATH);

    let mut candidates = Vec::new();
    for dir in path_value.split(':') {
        if dir.is_empty() {
            candidates.push(format!("./{program}"));
        } else if dir.ends_with('/') {
            candidates.push(format!("{dir}{program}"));
        } else {
            candidates.push(format!("{dir}/{program}"));
        }
    }
    candidates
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

/// Merge a running container's startup/OCI environment (`base_env`) with explicit per-exec
/// overrides (`override_env`), preserving base ordering while letting `override_env` replace
/// matching keys (last value wins) and guaranteeing `PATH` is populated.
pub fn merge_container_exec_env(base_env: &[String], override_env: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(base_env.len() + override_env.len() + 1);
    let mut upsert = |entry: &str| {
        if let Some((key, _)) = entry.split_once('=')
            && let Some(existing) = out
                .iter_mut()
                .find(|prev| prev.split_once('=').is_some_and(|(k, _)| k == key))
        {
            *existing = entry.to_owned();
            return;
        }
        out.push(entry.to_owned());
    };
    for entry in base_env {
        upsert(entry);
    }
    for entry in override_env {
        upsert(entry);
    }
    build_container_env(&out)
}

/// Select the effective `ContainerExec` working directory: inherit `container_workdir` when
/// `exec_workdir` is empty, otherwise use `exec_workdir`.
pub fn resolve_container_exec_workdir<'a>(
    container_workdir: &'a str,
    exec_workdir: &'a str,
) -> &'a str {
    if exec_workdir.is_empty() {
        container_workdir
    } else {
        exec_workdir
    }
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

/// Handle `Request::ContainerStopWithSignal` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_stop_with_signal(
    ops: &dyn ContainerOps,
    id: String,
    grace_ms: u32,
    signal: ContainerStopSignal,
) -> Response {
    if !is_valid_container_id(&id) || grace_ms > MAX_CONTAINER_GRACE_MS {
        return Response::Invalid {};
    }
    match ops.stop_container_with_signal(&id, grace_ms, signal) {
        Ok(outcome) => Response::ContainerStopped {
            id,
            exit_code: outcome.exit_code.clamp(-128, 255),
            stop_us: outcome.stop_us,
        },
        Err(err) => map_container_error(err),
    }
}

/// Handle `Request::ContainerStopReport` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_stop_report(
    ops: &dyn ContainerOps,
    id: String,
    grace_ms: u32,
    signal: ContainerStopSignal,
) -> Response {
    if !is_valid_container_id(&id) || grace_ms > MAX_CONTAINER_GRACE_MS {
        return Response::Invalid {};
    }
    match ops.stop_container_report(&id, grace_ms, signal) {
        Ok((outcome, kill_timeout_ms)) => Response::ContainerStopReported {
            id,
            exit_code: outcome.exit_code.clamp(-128, 255),
            stop_us: outcome.stop_us,
            kill_timeout_ms,
        },
        Err(err) => map_container_error(err),
    }
}

/// Handle `Request::ContainerStartGen` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_start_gen(ops: &dyn ContainerOps, input: ContainerStartInput) -> Response {
    if validate_container_start_input(&input).is_err() {
        return Response::Invalid {};
    }
    match ops.start_container_gen(&input) {
        Ok(outcome) if outcome.generation >= 1 => Response::ContainerStartedGen {
            id: input.id,
            pid: outcome.pid,
            generation: outcome.generation,
            erofs_mount_us: outcome.erofs_mount_us,
            overlay_mount_us: outcome.overlay_mount_us,
            start_us: outcome.start_us,
        },
        Ok(_) => Response::Unknown {},
        Err(err) => map_container_error(err),
    }
}

/// Handle `Request::ContainerWait` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_wait(
    ops: &dyn ContainerOps,
    id: String,
    generation: u64,
    timeout_ms: u32,
) -> Response {
    if !is_valid_container_id(&id)
        || generation == 0
        || !(1..=MAX_CONTAINER_WAIT_TIMEOUT_MS).contains(&timeout_ms)
    {
        return Response::Invalid {};
    }
    match ops.wait_container(&id, generation, timeout_ms) {
        Ok(outcome) => Response::ContainerWaitResult {
            id,
            generation,
            exited: outcome.exited,
            exit_code: if outcome.exited {
                outcome.exit_code.clamp(-128, 255)
            } else {
                0
            },
            wait_us: outcome.wait_us,
        },
        Err(err) => map_container_error(err),
    }
}

/// Handle `Request::ContainerWaitReady` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_wait_ready(
    ops: &dyn ContainerOps,
    input: ContainerWaitReadyInput,
) -> Response {
    if !is_valid_container_id(&input.id)
        || input.generation == 0
        || validate_argv_env_workdir(&input.argv, &input.env, &input.workdir).is_err()
        || !(1..=MAX_CONTAINER_WAIT_TIMEOUT_MS).contains(&input.timeout_ms)
        || !(MIN_CONTAINER_HEALTH_INTERVAL_MS..=MAX_CONTAINER_HEALTH_INTERVAL_MS)
            .contains(&input.interval_ms)
        || !(MIN_CONTAINER_HEALTH_PROBE_TIMEOUT_MS..=MAX_CONTAINER_HEALTH_PROBE_TIMEOUT_MS)
            .contains(&input.probe_timeout_ms)
    {
        return Response::Invalid {};
    }
    match ops.wait_container_ready(&input) {
        Ok(outcome)
            if !(outcome.ready && outcome.container_exited)
                && (!outcome.ready || (outcome.exit_code == 0 && outcome.attempts > 0)) =>
        {
            Response::ContainerWaitReadyResult {
                id: input.id,
                generation: input.generation,
                ready: outcome.ready,
                container_exited: outcome.container_exited,
                exit_code: outcome.exit_code.clamp(-128, 255),
                attempts: outcome.attempts,
                wait_us: outcome.wait_us,
            }
        }
        Ok(_) => Response::Unknown {},
        Err(err) => map_container_error(err),
    }
}

/// Handle `Request::ContainerHealthProbe` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_health_probe(
    ops: &dyn ContainerOps,
    input: ContainerHealthProbeInput,
    cancel_peer_fd: Option<libc::c_int>,
) -> Response {
    let workdir_for_check = if input.workdir.is_empty() {
        "/"
    } else {
        input.workdir.as_str()
    };
    if !is_valid_container_id(&input.id)
        || input.generation == 0
        || validate_argv_env_workdir(&input.argv, &input.env, workdir_for_check).is_err()
        || !(1..=600_000).contains(&input.timeout_ms)
    {
        return Response::Invalid {};
    }
    match ops.health_probe_container_cancellable(&input, cancel_peer_fd) {
        Ok(outcome)
            if !(outcome.timed_out && outcome.container_exited)
                && !(outcome.timed_out && outcome.exit_code == 0) =>
        {
            Response::ContainerHealthProbeResult {
                id: input.id,
                generation: input.generation,
                exit_code: outcome.exit_code.clamp(-128, 255),
                timed_out: outcome.timed_out,
                container_exited: outcome.container_exited,
                exec_us: outcome.exec_us,
            }
        }
        Ok(_) => Response::Unknown {},
        Err(err) => map_container_error(err),
    }
}

/// Handle `Request::ContainerStopKeepState` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_stop_keep_state(
    ops: &dyn ContainerOps,
    id: String,
    grace_ms: u32,
) -> Response {
    if !is_valid_container_id(&id) || grace_ms > MAX_CONTAINER_GRACE_MS {
        return Response::Invalid {};
    }
    match ops.stop_container_keep_state(&id, grace_ms) {
        Ok(outcome) => Response::ContainerStopped {
            id,
            exit_code: outcome.exit_code.clamp(-128, 255),
            stop_us: outcome.stop_us,
        },
        Err(err) => map_container_error(err),
    }
}

/// Handle `Request::ContainerStopKeepStateWithSignal` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_stop_keep_state_with_signal(
    ops: &dyn ContainerOps,
    id: String,
    grace_ms: u32,
    signal: ContainerStopSignal,
) -> Response {
    if !is_valid_container_id(&id) || grace_ms > MAX_CONTAINER_GRACE_MS {
        return Response::Invalid {};
    }
    match ops.stop_container_keep_state_with_signal(&id, grace_ms, signal) {
        Ok(outcome) => Response::ContainerStopped {
            id,
            exit_code: outcome.exit_code.clamp(-128, 255),
            stop_us: outcome.stop_us,
        },
        Err(err) => map_container_error(err),
    }
}

/// Bound raw `stdout` and `stderr` log slices so their **combined** length fits strictly within
/// `min(requested_max_bytes, MAX_COMBINED_OUTPUT_BYTES)` while preserving the most recent (tail)
/// bytes of each stream.
pub fn bound_container_log_tail_bytes(
    raw_stdout: &[u8],
    raw_stderr: &[u8],
    requested_max_bytes: u32,
) -> (Vec<u8>, bool, Vec<u8>, bool) {
    let total_budget = (requested_max_bytes as usize).min(MAX_COMBINED_OUTPUT_BYTES);
    let half_budget = total_budget / 2;

    let mut out_trimmed = raw_stdout.len() > total_budget;
    let mut err_trimmed = raw_stderr.len() > total_budget;
    let mut stdout = if out_trimmed {
        raw_stdout[raw_stdout.len() - total_budget..].to_vec()
    } else {
        raw_stdout.to_vec()
    };
    let mut stderr = if err_trimmed {
        raw_stderr[raw_stderr.len() - total_budget..].to_vec()
    } else {
        raw_stderr.to_vec()
    };

    if stdout.len() + stderr.len() > total_budget {
        let stdout_budget = if stderr.len() < half_budget {
            total_budget.saturating_sub(stderr.len())
        } else if stdout.len() < total_budget.saturating_sub(half_budget) {
            stdout.len()
        } else {
            total_budget.saturating_sub(half_budget)
        };
        let stderr_budget = total_budget.saturating_sub(stdout_budget.min(stdout.len()));
        if stdout.len() > stdout_budget {
            let start = stdout.len() - stdout_budget;
            stdout.drain(..start);
            out_trimmed = true;
        }
        if stderr.len() > stderr_budget {
            let start = stderr.len() - stderr_budget;
            stderr.drain(..start);
            err_trimmed = true;
        }
    }

    (stdout, out_trimmed, stderr, err_trimmed)
}

/// Handle `Request::ContainerLogs` via an injectable [`ContainerOps`] runtime boundary.
pub fn handle_container_logs(
    ops: &dyn ContainerOps,
    id: String,
    tail_lines: u32,
    max_bytes: u32,
) -> Response {
    if !is_valid_container_id(&id)
        || tail_lines > MAX_CONTAINER_LOG_TAIL_LINES
        || !(1..=MAX_CONTAINER_OUTPUT_BYTES as u32).contains(&max_bytes)
    {
        return Response::Invalid {};
    }
    match ops.logs_container(&id, tail_lines, max_bytes) {
        Ok(outcome) => {
            let (stdout, out_trimmed, stderr, err_trimmed) =
                bound_container_log_tail_bytes(&outcome.stdout, &outcome.stderr, max_bytes);
            Response::ContainerLogsResult {
                id,
                stdout,
                stderr,
                stdout_truncated: outcome.stdout_truncated || out_trimmed,
                stderr_truncated: outcome.stderr_truncated || err_trimmed,
                stdout_dropped_bytes: outcome.stdout_dropped_bytes,
                stderr_dropped_bytes: outcome.stderr_dropped_bytes,
            }
        }
        Err(err) => map_container_error(err),
    }
}

/// Fixed-capacity byte ring buffer storing the most recent output of one container stdio stream.
#[derive(Debug)]
pub struct BoundedLogRing {
    buf: VecDeque<u8>,
    capacity: usize,
    dropped_bytes: u64,
}

impl BoundedLogRing {
    /// Create an empty ring retaining at most `capacity` most recent bytes.
    pub fn new(capacity: usize) -> Self {
        Self {
            buf: VecDeque::new(),
            capacity,
            dropped_bytes: 0,
        }
    }

    /// Append `data`, evicting oldest bytes when capacity would be exceeded.
    pub fn push(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        if self.capacity == 0 {
            self.dropped_bytes = self.dropped_bytes.saturating_add(data.len() as u64);
            return;
        }
        if data.len() >= self.capacity {
            let evicted =
                (self.buf.len() as u64).saturating_add((data.len() - self.capacity) as u64);
            self.dropped_bytes = self.dropped_bytes.saturating_add(evicted);
            self.buf.clear();
            self.buf.extend(&data[data.len() - self.capacity..]);
            return;
        }
        let overflow = (self.buf.len() + data.len()).saturating_sub(self.capacity);
        if overflow > 0 {
            self.buf.drain(..overflow);
            self.dropped_bytes = self.dropped_bytes.saturating_add(overflow as u64);
        }
        self.buf.extend(data);
    }

    /// Total bytes evicted prior to the current retained window.
    pub const fn dropped_bytes(&self) -> u64 {
        self.dropped_bytes
    }

    /// Snapshot the retained tail bounded by `tail_lines` (`0` = all retained lines) and
    /// `max_bytes`, returning `(bytes, truncated, dropped_bytes)`.
    pub fn snapshot(&self, tail_lines: u32, max_bytes: usize) -> (Vec<u8>, bool, u64) {
        let mut raw = Vec::with_capacity(self.buf.len());
        let (a, b) = self.buf.as_slices();
        raw.extend_from_slice(a);
        raw.extend_from_slice(b);

        let mut truncated = self.dropped_bytes > 0;
        let mut start = 0usize;

        if tail_lines > 0 && !raw.is_empty() {
            // Treat a final trailing '\n' as terminating the last line rather than starting an
            // empty extra line so `tail_lines = 1` on `b"a\nb\n"` returns `b"b\n"`.
            let search_end = if raw.last() == Some(&b'\n') {
                raw.len() - 1
            } else {
                raw.len()
            };
            let mut newlines_seen = 0u32;
            for idx in (0..search_end).rev() {
                if raw[idx] == b'\n' {
                    newlines_seen += 1;
                    if newlines_seen == tail_lines {
                        start = idx + 1;
                        break;
                    }
                }
            }
            if start > 0 {
                truncated = true;
            }
        }

        let sliced = &raw[start..];
        let out = if max_bytes == 0 {
            if !sliced.is_empty() {
                truncated = true;
            }
            Vec::new()
        } else if sliced.len() > max_bytes {
            truncated = true;
            sliced[sliced.len() - max_bytes..].to_vec()
        } else {
            sliced.to_vec()
        };
        (out, truncated, self.dropped_bytes)
    }
}

/// Pair of bounded stdout/stderr ring buffers owned by one persistent container.
#[derive(Debug)]
pub struct ContainerLogBuffers {
    pub stdout: BoundedLogRing,
    pub stderr: BoundedLogRing,
}

impl ContainerLogBuffers {
    /// Allocate empty stdout and stderr rings each bounded to `per_stream_bytes`.
    pub fn new(per_stream_bytes: usize) -> Self {
        Self {
            stdout: BoundedLogRing::new(per_stream_bytes),
            stderr: BoundedLogRing::new(per_stream_bytes),
        }
    }

    /// Snapshot both streams into a [`ContainerLogsOutcome`].
    pub fn snapshot(&self, tail_lines: u32, max_bytes: usize) -> ContainerLogsOutcome {
        let (stdout, stdout_truncated, stdout_dropped_bytes) =
            self.stdout.snapshot(tail_lines, max_bytes);
        let (stderr, stderr_truncated, stderr_dropped_bytes) =
            self.stderr.snapshot(tail_lines, max_bytes);
        ContainerLogsOutcome {
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            stdout_dropped_bytes,
            stderr_dropped_bytes,
        }
    }
}

fn lookup_passwd_by_name(passwd: &str, username: &str) -> Option<(u32, u32)> {
    for raw_line in passwd.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split(':');
        let name = fields.next()?;
        if name != username {
            continue;
        }
        let _pw = fields.next()?;
        let uid = fields.next()?.parse::<u32>().ok()?;
        let gid = fields.next()?.parse::<u32>().ok()?;
        return Some((uid, gid));
    }
    None
}

fn lookup_passwd_by_uid(passwd: &str, target_uid: u32) -> Option<u32> {
    for raw_line in passwd.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split(':');
        let _name = fields.next()?;
        let _pw = fields.next()?;
        let Ok(uid) = fields.next()?.parse::<u32>() else {
            continue;
        };
        if uid != target_uid {
            continue;
        }
        let gid = fields.next()?.parse::<u32>().ok()?;
        return Some(gid);
    }
    None
}

fn lookup_group_by_name(group: &str, groupname: &str) -> Option<u32> {
    for raw_line in group.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split(':');
        let name = fields.next()?;
        if name != groupname {
            continue;
        }
        let _pw = fields.next()?;
        let gid = fields.next()?.parse::<u32>().ok()?;
        return Some(gid);
    }
    None
}

/// Resolve an optional non-root container user specification (`uid`, `uid:gid`, `name`, or
/// `name:group`) against optional container `/etc/passwd` and `/etc/group` contents.
///
/// Always fails closed with `InvalidInput` if the resolved UID or GID is `0` (`root`), if a named
/// account/group cannot be found, or if the specification is malformed.
pub fn resolve_user_spec_from_files(
    user_spec: Option<&str>,
    passwd_content: Option<&str>,
    group_content: Option<&str>,
) -> io::Result<WorkloadPrivilegePolicy> {
    let Some(spec) = user_spec.filter(|s| !s.is_empty()) else {
        return Ok(WorkloadPrivilegePolicy::default_unprivileged());
    };
    if !is_valid_container_user(spec) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid container user specification",
        ));
    }
    let (user_part, group_part) = match spec.split_once(':') {
        Some((u, g)) => (u, Some(g)),
        None => (spec, None),
    };

    let (uid, primary_gid) = if user_part.bytes().all(|b| b.is_ascii_digit()) {
        let uid = user_part.parse::<u32>().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "container uid out of range")
        })?;
        if uid == 0 || uid == u32::MAX {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "uid 0 and u32::MAX sentinel are forbidden for direct containers",
            ));
        }
        let gid = if group_part.is_none() {
            match passwd_content.and_then(|p| lookup_passwd_by_uid(p, uid)) {
                Some(0) | Some(u32::MAX) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "container user primary gid 0 or u32::MAX sentinel is forbidden",
                    ));
                }
                Some(g) => g,
                None => uid,
            }
        } else {
            0
        };
        (uid, gid)
    } else {
        let Some(passwd) = passwd_content else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "container /etc/passwd missing for named user",
            ));
        };
        let Some((uid, gid)) = lookup_passwd_by_name(passwd, user_part) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "container user not found in /etc/passwd",
            ));
        };
        if uid == 0 || uid == u32::MAX {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "uid 0 and u32::MAX sentinel are forbidden for direct containers",
            ));
        }
        (uid, gid)
    };

    let gid = match group_part {
        Some(gp) if gp.bytes().all(|b| b.is_ascii_digit()) => gp.parse::<u32>().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "container gid out of range")
        })?,
        Some(gp) => {
            let Some(group) = group_content else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "container /etc/group missing for named group",
                ));
            };
            lookup_group_by_name(group, gp).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "container group not found in /etc/group",
                )
            })?
        }
        None => primary_gid,
    };

    if gid == 0 || gid == u32::MAX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "gid 0 and u32::MAX sentinel are forbidden for direct containers",
        ));
    }

    let policy = WorkloadPrivilegePolicy {
        uid,
        gid,
        drop_all_capabilities: true,
        no_new_privs: true,
        clear_supplementary_groups: true,
    };
    if !policy.is_fully_unprivileged() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "container privilege policy must be fully unprivileged",
        ));
    }
    Ok(policy)
}

/// Render a loopback `/etc/hosts` file mapping `localhost`, the container `id`, and each
/// validated service alias in `hosts` to `127.0.0.1` (one alias per line to stay strictly
/// within small musl/glibc line buffers).
pub fn render_container_etc_hosts(id: &str, hosts: &[String]) -> io::Result<String> {
    let mut out = String::from("127.0.0.1 localhost\n::1 localhost ip6-localhost ip6-loopback\n");
    let mut seen: Vec<String> = vec!["localhost".to_owned()];

    let mut push_alias = |alias: &str| -> io::Result<()> {
        if !is_valid_container_host(alias) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid container host alias",
            ));
        }
        if seen.iter().any(|prev| prev.eq_ignore_ascii_case(alias)) {
            return Ok(());
        }
        seen.push(alias.to_owned());
        out.push_str("127.0.0.1 ");
        out.push_str(alias);
        out.push('\n');
        Ok(())
    };

    if is_valid_container_host(id) {
        push_alias(id)?;
    }
    for host in hosts {
        push_alias(host)?;
    }
    Ok(out)
}

/// Prepare the OverlayFS `upper/` and `work/` directories inside a writable tmpfs directory.
/// When `reusing` is `true`, preserves existing contents under `upper/` while resetting `work/`
/// so Linux OverlayFS always mounts against a clean workdir on the same filesystem.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn prepare_overlay_rw_dirs(
    rw_dir: &Path,
    reusing: bool,
) -> io::Result<(std::path::PathBuf, std::path::PathBuf)> {
    let upper_dir = rw_dir.join("upper");
    let work_dir = rw_dir.join("work");
    if reusing {
        match std::fs::remove_dir_all(&work_dir) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    std::fs::create_dir_all(&upper_dir)?;
    std::fs::create_dir_all(&work_dir)?;
    Ok((upper_dir, work_dir))
}

#[cfg(all(unix, any(target_os = "linux", test)))]
mod unix_helpers {
    use super::*;
    use std::{
        ffi::{CStr, CString},
        os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        time::{Duration, Instant},
    };

    /// Distinct result of reading a startup status/error pipe until EOF or timeout.
    #[derive(Debug)]
    pub(super) enum PipeReadOutcome {
        /// Pipe reached clean EOF (all write ends closed, e.g. `O_CLOEXEC` closed on `execve`).
        Eof(Vec<u8>),
        /// Timeout elapsed before EOF was observed.
        TimedOut,
        /// Underlying `poll`/`read` failed with an OS error.
        IoError(io::Error),
    }

    /// Open a directory without following a trailing symlink.
    pub(super) fn open_dir_nofollow_cloexec(path: &Path) -> io::Result<OwnedFd> {
        let cpath = CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `cpath` is a valid NUL-terminated C string.
        let fd = unsafe { libc::open(cpath.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is a newly opened valid file descriptor owned exclusively here.
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        verify_is_dir(&owned)?;
        Ok(owned)
    }

    fn verify_is_dir(fd: &OwnedFd) -> io::Result<()> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is a live open descriptor and `st` is writable.
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
            return Err(io::Error::from(io::ErrorKind::NotADirectory));
        }
        Ok(())
    }

    /// Ensure direct child `name` under `root_fd` exists as a real non-symlink directory and
    /// return a pinned directory descriptor to it.
    pub(super) fn ensure_pinned_subdir(root_fd: RawFd, name: &CStr) -> io::Result<OwnedFd> {
        // SAFETY: `root_fd` is a live directory descriptor and `name` is a NUL-terminated single component.
        let mk_rc = unsafe { libc::mkdirat(root_fd, name.as_ptr(), 0o755) };
        if mk_rc != 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(err);
            }
        }
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `root_fd` is a live directory descriptor and `name` is NUL-terminated.
        let fd = unsafe { libc::openat(root_fd, name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is newly opened and owned exclusively here.
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        verify_is_dir(&owned)?;
        Ok(owned)
    }

    /// Drain at most `pass_budget` bytes from a non-blocking pipe descriptor in one pass so a
    /// continuously readable pipe cannot starve outer timeout enforcement.
    pub(super) fn drain_fd_bounded(
        fd: libc::c_int,
        dst: &mut Vec<u8>,
        cap: usize,
        pass_budget: usize,
        closed: &mut bool,
    ) -> usize {
        if *closed || pass_budget == 0 {
            return 0;
        }
        let mut buf = [0u8; 4096];
        let mut drained = 0usize;
        while drained < pass_budget {
            let want = buf.len().min(pass_budget - drained);
            // SAFETY: `fd` is a valid non-blocking pipe read descriptor and `buf[..want]` is writable.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), want) };
            if n > 0 {
                let n = n as usize;
                drained += n;
                if dst.len() < cap {
                    let take = n.min(cap - dst.len());
                    dst.extend_from_slice(&buf[..take]);
                }
            } else if n == 0 {
                *closed = true;
                break;
            } else {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if err.kind() == io::ErrorKind::WouldBlock {
                    break;
                }
                *closed = true;
                break;
            }
        }
        drained
    }

    /// Read from `fd` until clean EOF, timeout, or OS error, distinguishing all three outcomes.
    pub(super) fn read_fd_until_eof_outcome(
        fd: libc::c_int,
        max_bytes: usize,
        timeout: Duration,
    ) -> PipeReadOutcome {
        let mut out = Vec::new();
        let deadline = Instant::now() + timeout;
        let mut buf = [0u8; 64];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return PipeReadOutcome::TimedOut;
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
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return PipeReadOutcome::IoError(err);
            }
            if ready == 0 {
                continue;
            }
            if (pfd.revents & (libc::POLLERR | libc::POLLNVAL)) != 0 {
                return PipeReadOutcome::IoError(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "pipe descriptor error while reading child status",
                ));
            }
            // SAFETY: `fd` is live and `buf` is writable.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                let take = (n as usize).min(max_bytes.saturating_sub(out.len()));
                out.extend_from_slice(&buf[..take]);
            } else if n == 0 {
                return PipeReadOutcome::Eof(out);
            } else {
                let err = io::Error::last_os_error();
                if !matches!(
                    err.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) {
                    return PipeReadOutcome::IoError(err);
                }
            }
        }
    }

    /// Outcome of waiting for a descriptor to signal readability up to a monotonic deadline.
    #[derive(Debug)]
    pub(super) enum FdPollOutcome {
        /// Descriptor signaled readiness (`POLLIN`, `POLLHUP`, or `POLLERR`).
        Ready,
        /// Monotonic deadline elapsed without readiness.
        TimedOut,
        /// `poll(2)` failed with a non-`EINTR` OS error or reported `POLLNVAL`.
        Error(#[cfg_attr(not(test), allow(dead_code))] io::Error),
    }

    /// Block in `poll(2)` until `fd` signals readability (`POLLIN`) or `deadline` elapses,
    /// retrying `EINTR` against the remaining monotonic deadline.
    pub(super) fn poll_fd_readable_until(fd: RawFd, deadline: Instant) -> FdPollOutcome {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return FdPollOutcome::TimedOut;
            }
            let timeout_ms =
                remaining.as_millis().clamp(1, libc::c_int::MAX as u128) as libc::c_int;
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pfd` is a valid single-element `pollfd` slice for `poll(2)`.
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if rc > 0 {
                if (pfd.revents & libc::POLLNVAL) != 0 {
                    return FdPollOutcome::Error(io::Error::from_raw_os_error(libc::EBADF));
                }
                return FdPollOutcome::Ready;
            }
            if rc == 0 {
                if Instant::now() >= deadline {
                    return FdPollOutcome::TimedOut;
                }
                continue;
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return FdPollOutcome::Error(err);
        }
    }

    /// Parse `PPid:` from Linux `/proc/<pid>/status`.
    pub(super) fn parse_proc_ppid(status: &str) -> Option<libc::pid_t> {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("PPid:") {
                return rest.trim().parse::<libc::pid_t>().ok();
            }
        }
        None
    }

    /// Check whether `child_pid` has exited WITHOUT reaping it (`WNOWAIT`), keeping its PID and
    /// process-group ID owned and unrecyclable until final group cleanup and explicit `waitpid`.
    pub(super) fn child_exited_without_reap(child_pid: libc::pid_t) -> bool {
        // SAFETY: Zeroed `siginfo_t` is valid for `waitid(2)`; POSIX guarantees `si_signo == 0`
        // when `WNOHANG` returns 0 without an exit event.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                child_pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            info.si_signo != 0
        } else {
            io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
        }
    }

    /// Async-signal-safe helper that attaches the calling process (`"0\n"`) to a cgroup v2
    /// `cgroup.procs` file. Returns `Ok(())` only if `open`, full 2-byte `write`, and `close`
    /// all succeed; otherwise returns the raw errno so the post-fork child can fail closed before
    /// `execve`.
    pub(super) unsafe fn write_self_to_cgroup_procs(cg_procs: &CStr) -> Result<(), libc::c_int> {
        // SAFETY: `cg_procs` is a pre-allocated NUL-terminated path and only async-signal-safe
        // POSIX syscalls are invoked here.
        let fd = unsafe { libc::open(cg_procs.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO));
        }
        let written = unsafe { libc::write(fd, b"0\n".as_ptr().cast(), 2) };
        if written != 2 {
            let saved = io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO);
            let _ = unsafe { libc::close(fd) };
            return Err(saved);
        }
        if unsafe { libc::close(fd) } != 0 {
            return Err(io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO));
        }
        Ok(())
    }

    fn set_fd_nonblock(fd: RawFd) -> io::Result<()> {
        // SAFETY: `fd` is a valid open file descriptor.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: Preserving existing flags while adding `O_NONBLOCK`.
        if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Read a small regular file directly under `<merged_fd>/etc/<name>` without following any
    /// symlink at `etc` or `<name>`. Returns `Ok(None)` if `etc` or `<name>` does not exist, and
    /// fails closed with `InvalidInput` on symlinks, non-regular files, oversized files, or NULs.
    pub(super) fn read_rootfs_etc_file(
        merged_fd: RawFd,
        name: &CStr,
    ) -> io::Result<Option<String>> {
        use std::io::Read as _;

        let dir_flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `merged_fd` is a live pinned directory fd and `c"etc"` is NUL-terminated.
        let etc_raw = unsafe { libc::openat(merged_fd, c"etc".as_ptr(), dir_flags) };
        if etc_raw < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::NotFound {
                return Ok(None);
            }
            if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "container /etc must be a real directory",
                ));
            }
            return Err(err);
        }
        // SAFETY: `etc_raw` is newly opened and exclusively owned here.
        let etc_fd = unsafe { OwnedFd::from_raw_fd(etc_raw) };

        let file_flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        // SAFETY: `etc_fd` is a live directory fd and `name` is a single NUL-terminated filename.
        let file_raw = unsafe { libc::openat(etc_fd.as_raw_fd(), name.as_ptr(), file_flags) };
        if file_raw < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::NotFound {
                return Ok(None);
            }
            if err.raw_os_error() == Some(libc::ELOOP) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "container /etc identity file must not be a symlink",
                ));
            }
            return Err(err);
        }
        // SAFETY: `file_raw` is newly opened and exclusively owned here.
        let file_fd = unsafe { OwnedFd::from_raw_fd(file_raw) };

        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `file_fd` is live and `st` is writable.
        if unsafe { libc::fstat(file_fd.as_raw_fd(), &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "container /etc identity file must be a regular file",
            ));
        }
        if st.st_size < 0 || (st.st_size as u64) > MAX_ROOTFS_IDENTITY_FILE_BYTES as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "container /etc identity file exceeds size limit",
            ));
        }

        let file = std::fs::File::from(file_fd);
        let mut buf = Vec::with_capacity((st.st_size as usize).min(MAX_ROOTFS_IDENTITY_FILE_BYTES));
        file.take((MAX_ROOTFS_IDENTITY_FILE_BYTES as u64) + 1)
            .read_to_end(&mut buf)?;
        if buf.len() > MAX_ROOTFS_IDENTITY_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "container /etc identity file exceeds size limit",
            ));
        }
        if buf.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "container /etc identity file contains NUL byte",
            ));
        }
        Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
    }

    /// Resolve `user_spec` strictly inside the container's mounted rootfs (`merged_fd`), refusing
    /// symlinks, root (`uid == 0` or `gid == 0`), and unknown names.
    pub(super) fn resolve_container_user_in_rootfs(
        merged_fd: RawFd,
        user_spec: Option<&str>,
    ) -> io::Result<WorkloadPrivilegePolicy> {
        let Some(spec) = user_spec.filter(|s| !s.is_empty()) else {
            return Ok(WorkloadPrivilegePolicy::default_unprivileged());
        };
        if !is_valid_container_user(spec) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid container user specification",
            ));
        }
        let (user_part, group_part) = match spec.split_once(':') {
            Some((u, g)) => (u, Some(g)),
            None => (spec, None),
        };
        let need_passwd = !user_part.bytes().all(|b| b.is_ascii_digit()) || group_part.is_none();
        let need_group = group_part.is_some_and(|g| !g.bytes().all(|b| b.is_ascii_digit()));

        let passwd = if need_passwd {
            read_rootfs_etc_file(merged_fd, c"passwd")?
        } else {
            None
        };
        let group = if need_group {
            read_rootfs_etc_file(merged_fd, c"group")?
        } else {
            None
        };
        resolve_user_spec_from_files(Some(spec), passwd.as_deref(), group.as_deref())
    }

    /// Atomically write loopback service-name aliases to `<merged_fd>/etc/hosts` with mode `0o644`
    /// while strictly rejecting symlinked `/etc` or symlinked/directory `/etc/hosts`.
    pub(super) fn write_container_etc_hosts(
        merged_fd: RawFd,
        id: &str,
        hosts: &[String],
        seq: u64,
    ) -> io::Result<()> {
        let content = render_container_etc_hosts(id, hosts)?;
        let etc_fd = ensure_pinned_subdir(merged_fd, c"etc").map_err(|err| {
            if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "container /etc must be a real directory",
                )
            } else {
                err
            }
        })?;

        let mut existing: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `etc_fd` is a live pinned directory fd and `c"hosts"` is NUL-terminated.
        let stat_rc = unsafe {
            libc::fstatat(
                etc_fd.as_raw_fd(),
                c"hosts".as_ptr(),
                &mut existing,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if stat_rc == 0 {
            if (existing.st_mode & libc::S_IFMT) != libc::S_IFREG {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "container /etc/hosts must not be a symlink or directory",
                ));
            }
        } else {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::NotFound {
                return Err(err);
            }
        }

        let tmp_name = CString::new(format!(".hack-hosts.{seq}.tmp"))
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let flags =
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: Creating a fresh unique temp file directly inside pinned `etc_fd`.
        let tmp_raw = unsafe { libc::openat(etc_fd.as_raw_fd(), tmp_name.as_ptr(), flags, 0o644) };
        if tmp_raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `tmp_raw` is newly opened and exclusively owned here.
        let tmp_fd = unsafe { OwnedFd::from_raw_fd(tmp_raw) };

        let write_result = (|| -> io::Result<()> {
            // Ensure world-readable mode regardless of process umask so non-root UIDs can read it.
            // SAFETY: `tmp_fd` is a live regular file descriptor.
            if unsafe { libc::fchmod(tmp_fd.as_raw_fd(), 0o644) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let bytes = content.as_bytes();
            let mut written = 0usize;
            while written < bytes.len() {
                // SAFETY: `tmp_fd` is writable and `bytes[written..]` is valid readable memory.
                let n = unsafe {
                    libc::write(
                        tmp_fd.as_raw_fd(),
                        bytes[written..].as_ptr().cast(),
                        bytes.len() - written,
                    )
                };
                if n > 0 {
                    written += n as usize;
                } else if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "short write to container /etc/hosts",
                    ));
                } else {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }
            }
            Ok(())
        })();
        drop(tmp_fd);

        if let Err(err) = write_result {
            // SAFETY: Removing our failed temp file under pinned `etc_fd`.
            unsafe {
                let _ = libc::unlinkat(etc_fd.as_raw_fd(), tmp_name.as_ptr(), 0);
            }
            return Err(err);
        }

        // SAFETY: Atomically publishing our temp file to `hosts` inside pinned `etc_fd`.
        if unsafe {
            libc::renameat(
                etc_fd.as_raw_fd(),
                tmp_name.as_ptr(),
                etc_fd.as_raw_fd(),
                c"hosts".as_ptr(),
            )
        } != 0
        {
            let err = io::Error::last_os_error();
            unsafe {
                let _ = libc::unlinkat(etc_fd.as_raw_fd(), tmp_name.as_ptr(), 0);
            }
            return Err(err);
        }
        Ok(())
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum LogStreamKind {
        Stdout,
        Stderr,
    }

    struct LogPipeEntry {
        reg_id: u64,
        stream: LogStreamKind,
        fd: OwnedFd,
        buffers: std::sync::Arc<std::sync::Mutex<ContainerLogBuffers>>,
    }

    struct LogWakePipe {
        read: OwnedFd,
        write: OwnedFd,
    }

    impl LogWakePipe {
        fn new() -> io::Result<Self> {
            let mut fds = [0 as libc::c_int; 2];
            // SAFETY: `fds` is a valid 2-element writable array for `pipe(2)`.
            if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: Both descriptors are fresh valid pipe fds exclusively owned here.
            let read = unsafe { OwnedFd::from_raw_fd(fds[0]) };
            let write = unsafe { OwnedFd::from_raw_fd(fds[1]) };
            for fd in [read.as_raw_fd(), write.as_raw_fd()] {
                // SAFETY: Setting CLOEXEC and NONBLOCK on our freshly created pipe fds.
                unsafe {
                    let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                }
                set_fd_nonblock(fd)?;
            }
            Ok(Self { read, write })
        }

        fn read_fd(&self) -> RawFd {
            self.read.as_raw_fd()
        }

        fn signal(&self) {
            let b = [1u8];
            loop {
                // SAFETY: `self.write` is a live nonblocking pipe descriptor.
                let rc = unsafe { libc::write(self.write.as_raw_fd(), b.as_ptr().cast(), 1) };
                if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
        }

        fn drain(&self) {
            let mut buf = [0u8; 64];
            loop {
                // SAFETY: `self.read` is a live nonblocking pipe descriptor.
                let rc = unsafe {
                    libc::read(self.read.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len())
                };
                if rc > 0 {
                    continue;
                }
                if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
        }
    }

    #[derive(Default)]
    struct LogDrainerControl {
        next_reg_id: u64,
        pending_add: Vec<LogPipeEntry>,
        pending_remove: Vec<u64>,
        flush_requested_seq: u64,
        flush_completed_seq: u64,
        stop: bool,
        stopped: bool,
    }

    struct LogDrainerShared {
        wake: Option<LogWakePipe>,
        control: std::sync::Mutex<LogDrainerControl>,
        cv: std::sync::Condvar,
    }

    /// Single shared `poll(2)` background thread draining persistent container stdout/stderr pipes
    /// into bounded per-container ring buffers without spawning a thread per container.
    pub(super) struct ContainerLogDrainer {
        shared: std::sync::Arc<LogDrainerShared>,
        thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    }

    impl std::fmt::Debug for ContainerLogDrainer {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("ContainerLogDrainer")
                .finish_non_exhaustive()
        }
    }

    impl Default for ContainerLogDrainer {
        fn default() -> Self {
            Self::new()
        }
    }

    impl ContainerLogDrainer {
        pub(super) fn new() -> Self {
            Self {
                shared: std::sync::Arc::new(LogDrainerShared {
                    wake: LogWakePipe::new().ok(),
                    control: std::sync::Mutex::default(),
                    cv: std::sync::Condvar::new(),
                }),
                thread: std::sync::Mutex::new(None),
            }
        }

        fn ensure_thread_started(&self) -> io::Result<()> {
            let mut slot = self
                .thread
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if slot.is_some() {
                return Ok(());
            }
            if self.shared.wake.is_none() {
                return Err(io::Error::other(
                    "container log drainer wake pipe unavailable",
                ));
            }
            {
                let ctl = self
                    .shared
                    .control
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if ctl.stop || ctl.stopped {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "container log drainer stopped",
                    ));
                }
            }
            let shared = std::sync::Arc::clone(&self.shared);
            let handle = std::thread::Builder::new()
                .name("hack-ctr-logs".to_owned())
                .spawn(move || run_log_drainer_loop(shared))?;
            *slot = Some(handle);
            Ok(())
        }

        pub(super) fn register(
            &self,
            stdout_r: OwnedFd,
            stderr_r: OwnedFd,
            buffers: std::sync::Arc<std::sync::Mutex<ContainerLogBuffers>>,
        ) -> io::Result<u64> {
            set_fd_nonblock(stdout_r.as_raw_fd())?;
            set_fd_nonblock(stderr_r.as_raw_fd())?;
            self.ensure_thread_started()?;

            let reg_id = {
                let mut ctl = self
                    .shared
                    .control
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if ctl.stop || ctl.stopped {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "container log drainer stopped",
                    ));
                }
                ctl.next_reg_id = ctl.next_reg_id.wrapping_add(1).max(1);
                let id = ctl.next_reg_id;
                ctl.pending_add.push(LogPipeEntry {
                    reg_id: id,
                    stream: LogStreamKind::Stdout,
                    fd: stdout_r,
                    buffers: std::sync::Arc::clone(&buffers),
                });
                ctl.pending_add.push(LogPipeEntry {
                    reg_id: id,
                    stream: LogStreamKind::Stderr,
                    fd: stderr_r,
                    buffers,
                });
                id
            };
            if let Some(ref wake) = self.shared.wake {
                wake.signal();
            }
            Ok(reg_id)
        }

        pub(super) fn unregister(&self, reg_id: u64) {
            {
                let mut ctl = self
                    .shared
                    .control
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                ctl.pending_remove.push(reg_id);
            }
            if let Some(ref wake) = self.shared.wake {
                wake.signal();
            }
        }

        /// Wait for the drainer thread to complete one bounded non-blocking pass across all
        /// registered pipes so recently-written bytes (including final lines from an exited
        /// container) are visible before snapshotting.
        pub(super) fn flush(&self, timeout: Duration) {
            {
                let slot = self
                    .thread
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if slot.is_none() {
                    return;
                }
            }
            let deadline = Instant::now() + timeout;
            let mut ctl = self
                .shared
                .control
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if ctl.stopped {
                return;
            }
            ctl.flush_requested_seq = ctl.flush_requested_seq.saturating_add(1);
            let target = ctl.flush_requested_seq;
            if let Some(ref wake) = self.shared.wake {
                wake.signal();
            }
            while ctl.flush_completed_seq < target && !ctl.stopped {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                let (next, _) = self
                    .shared
                    .cv
                    .wait_timeout(ctl, rem)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                ctl = next;
            }
        }

        pub(super) fn shutdown(&self) {
            {
                let mut ctl = self
                    .shared
                    .control
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                ctl.stop = true;
                self.shared.cv.notify_all();
            }
            if let Some(ref wake) = self.shared.wake {
                wake.signal();
            }
            let handle = self
                .thread
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(handle) = handle {
                let _ = handle.join();
            }
        }
    }

    impl Drop for ContainerLogDrainer {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    /// RAII guard unregistering a container's log pipes if startup fails before slot publication.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(super) struct LogRegistrationGuard<'a> {
        drainer: &'a ContainerLogDrainer,
        reg_id: Option<u64>,
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    impl<'a> LogRegistrationGuard<'a> {
        pub(super) fn new(drainer: &'a ContainerLogDrainer, reg_id: u64) -> Self {
            Self {
                drainer,
                reg_id: Some(reg_id),
            }
        }

        pub(super) fn disarm(&mut self) -> Option<u64> {
            self.reg_id.take()
        }
    }

    impl Drop for LogRegistrationGuard<'_> {
        fn drop(&mut self) {
            if let Some(id) = self.reg_id.take() {
                self.drainer.unregister(id);
            }
        }
    }

    fn drain_entry_nonblock(entry: &LogPipeEntry, pass_budget: usize) -> bool {
        let mut buf = [0u8; 4096];
        let mut drained = 0usize;
        let mut eof = false;
        while drained < pass_budget {
            let want = buf.len().min(pass_budget - drained);
            // SAFETY: `entry.fd` is a valid non-blocking pipe read fd and `buf[..want]` is writable.
            let n = unsafe { libc::read(entry.fd.as_raw_fd(), buf.as_mut_ptr().cast(), want) };
            if n > 0 {
                let n = n as usize;
                drained += n;
                let mut locked = entry
                    .buffers
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match entry.stream {
                    LogStreamKind::Stdout => locked.stdout.push(&buf[..n]),
                    LogStreamKind::Stderr => locked.stderr.push(&buf[..n]),
                }
            } else if n == 0 {
                eof = true;
                break;
            } else {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if err.kind() == io::ErrorKind::WouldBlock {
                    break;
                }
                eof = true;
                break;
            }
        }
        eof
    }

    fn run_log_drainer_loop(shared: std::sync::Arc<LogDrainerShared>) {
        // Bound per-fd flush pass to 256 KiB (>= Linux default 64 KiB pipe buffer) so exited
        // containers drain to EOF in one pass while noisy live writers cannot starve flushes.
        const FLUSH_PASS_BUDGET: usize = 256 * 1024;
        let Some(ref wake) = shared.wake else {
            let mut ctl = shared
                .control
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            ctl.stopped = true;
            shared.cv.notify_all();
            return;
        };

        let mut active: Vec<LogPipeEntry> = Vec::new();
        let mut pfds: Vec<libc::pollfd> = Vec::new();

        loop {
            let (stop, flush_target) = {
                let mut ctl = shared
                    .control
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if !ctl.pending_add.is_empty() {
                    active.append(&mut ctl.pending_add);
                }
                if !ctl.pending_remove.is_empty() {
                    let removed = std::mem::take(&mut ctl.pending_remove);
                    active.retain(|entry| !removed.contains(&entry.reg_id));
                }
                let target = if ctl.flush_requested_seq > ctl.flush_completed_seq {
                    Some(ctl.flush_requested_seq)
                } else {
                    None
                };
                (ctl.stop, target)
            };

            if stop {
                break;
            }

            if let Some(target) = flush_target {
                let mut idx = 0usize;
                while idx < active.len() {
                    if drain_entry_nonblock(&active[idx], FLUSH_PASS_BUDGET) {
                        active.swap_remove(idx);
                    } else {
                        idx += 1;
                    }
                }
                let mut ctl = shared
                    .control
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if ctl.flush_completed_seq < target {
                    ctl.flush_completed_seq = target;
                }
                shared.cv.notify_all();
                continue;
            }

            pfds.clear();
            pfds.push(libc::pollfd {
                fd: wake.read_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            for entry in &active {
                pfds.push(libc::pollfd {
                    fd: entry.fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }

            // SAFETY: `pfds` holds live owned descriptors for the duration of `poll(2)`.
            let ready = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, -1) };
            if ready < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if (pfds[0].revents & libc::POLLIN) != 0 {
                wake.drain();
            }

            for idx in (0..active.len()).rev() {
                let revents = pfds[idx + 1].revents;
                if (revents & libc::POLLNVAL) != 0 {
                    active.swap_remove(idx);
                    continue;
                }
                if (revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0
                    && drain_entry_nonblock(&active[idx], MAX_DRAIN_BYTES_PER_PASS)
                {
                    active.swap_remove(idx);
                }
            }
        }

        drop(active);
        let mut ctl = shared
            .control
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ctl.pending_add.clear();
        ctl.stopped = true;
        shared.cv.notify_all();
    }
}

#[cfg(any(target_os = "linux", test))]
mod shared_erofs {
    use super::{Path, io, is_valid_erofs_device};
    use std::{
        collections::BTreeMap,
        path::PathBuf,
        sync::{Condvar, Mutex},
    };

    /// Maximum cached read-only EROFS lower mounts retained per VM boot (matches max virtio-blk count).
    const MAX_CACHED_EROFS_MOUNTS: usize = 32;

    /// Verified kernel block-device identity for an immutable EROFS lower layer.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) struct BlockDeviceIdentity {
        pub(crate) dev: u64,
        pub(crate) ino: u64,
        pub(crate) rdev: u64,
    }

    /// Verified directory identity for a mounted read-only EROFS lower root.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) struct MountDirIdentity {
        pub(crate) dev: u64,
        pub(crate) ino: u64,
    }

    /// Operating-system seam for inspecting and mounting boot-scoped immutable EROFS lower layers.
    pub(crate) trait ErofsMountBackend: Send + Sync {
        /// Inspect `dev_path` without following symlinks and verify it is a block device.
        fn inspect_block_device(&self, dev_path: &str) -> io::Result<BlockDeviceIdentity>;

        /// Inspect an already-mounted EROFS lower directory without following symlinks.
        fn inspect_mount_dir(&self, mount_path: &Path) -> io::Result<MountDirIdentity>;

        /// Prepare a verified, unmounted target directory and execute `mount(2)` read-only
        /// (`MS_RDONLY | MS_NOSUID | MS_NODEV`) for `dev_path` at `mount_path`.
        ///
        /// Once this returns `Ok(())`, rollback ownership belongs to the caller's
        /// `ErofsMountingGuard` until cache publication succeeds.
        fn mount_readonly(&self, dev_path: &str, mount_path: &Path) -> io::Result<()>;

        /// Roll back an installed mount whose post-mount verification failed or panicked.
        /// Returns `Ok(())` only when the rollback unmount succeeded; failure causes the registry
        /// to quarantine the target for the rest of the boot so retries cannot stack mounts.
        fn unmount_failed(&self, mount_path: &Path) -> io::Result<()>;
    }

    #[derive(Debug, Clone)]
    struct CachedErofsEntry {
        mount_path: PathBuf,
        device_id: BlockDeviceIdentity,
        mount_id: MountDirIdentity,
    }

    #[derive(Debug)]
    enum ErofsSlot {
        Mounting,
        Mounted(CachedErofsEntry),
        /// Post-mount verification failed and rollback unmount could not be confirmed;
        /// refuse further mount attempts at this target for the rest of the boot.
        Quarantined,
    }

    struct ErofsMountingGuard<'a, B: ErofsMountBackend> {
        registry: &'a SharedErofsRegistry<B>,
        dev_key: String,
        installed_mount_path: Option<PathBuf>,
        armed: bool,
    }

    impl<'a, B: ErofsMountBackend> ErofsMountingGuard<'a, B> {
        fn new(registry: &'a SharedErofsRegistry<B>, dev_key: String) -> Self {
            Self {
                registry,
                dev_key,
                installed_mount_path: None,
                armed: true,
            }
        }

        fn mark_mount_installed(&mut self, mount_path: PathBuf) {
            self.installed_mount_path = Some(mount_path);
        }

        fn disarm(&mut self) {
            self.installed_mount_path = None;
            self.armed = false;
        }
    }

    impl<B: ErofsMountBackend> Drop for ErofsMountingGuard<'_, B> {
        fn drop(&mut self) {
            if !self.armed {
                return;
            }
            // Perform any required rollback unmount BEFORE releasing the `Mounting` slot and
            // waking blocked waiters so a replacement mounter can never race with rollback cleanup.
            let quarantine = match self.installed_mount_path.take() {
                Some(path) => self.registry.backend.unmount_failed(&path).is_err(),
                None => false,
            };
            let mut entries = self
                .registry
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if matches!(entries.get(&self.dev_key), Some(ErofsSlot::Mounting)) {
                if quarantine {
                    entries.insert(self.dev_key.clone(), ErofsSlot::Quarantined);
                } else {
                    entries.remove(&self.dev_key);
                }
            }
            self.registry.changed.notify_all();
        }
    }

    /// Guest-owned, single-flight, boot-scoped registry of immutable read-only EROFS lower mounts.
    ///
    /// Keyed by validated canonical device path (`/dev/vd[a-z]`) and verified on every cache hit
    /// against both the live block device `(st_dev, st_ino, st_rdev)` and the mounted directory
    /// `(st_dev, st_ino)`. Cached lower mounts live outside per-container cleanup guards so
    /// container starts and restarts share immutable lower mounts without repeated `mount`/`umount`.
    #[derive(Debug)]
    pub(crate) struct SharedErofsRegistry<B: ErofsMountBackend> {
        root_dir: PathBuf,
        entries: Mutex<BTreeMap<String, ErofsSlot>>,
        changed: Condvar,
        #[cfg(test)]
        blocked_waiters: std::sync::atomic::AtomicUsize,
        backend: B,
    }

    impl<B: ErofsMountBackend> SharedErofsRegistry<B> {
        pub(crate) fn new(root_dir: PathBuf, backend: B) -> Self {
            Self {
                root_dir,
                entries: Mutex::new(BTreeMap::new()),
                changed: Condvar::new(),
                #[cfg(test)]
                blocked_waiters: std::sync::atomic::AtomicUsize::new(0),
                backend,
            }
        }

        /// Deterministically wait (under `entries` lock) until at least `expected` callers have
        /// registered as waiters on an in-flight `Mounting` slot.
        #[cfg(test)]
        pub(crate) fn wait_until_blocked_waiters(&self, expected: usize) {
            let mut entries = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while self
                .blocked_waiters
                .load(std::sync::atomic::Ordering::SeqCst)
                < expected
            {
                entries = self
                    .changed
                    .wait(entries)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        }

        /// Resolve and (if needed) mount each EROFS device once for this boot, preserving exact
        /// caller-supplied `lowerdir` precedence. Never caches failed mounts and fails closed if
        /// device or mountpoint identity drifts or a failed mount rollback cannot be confirmed.
        pub(crate) fn resolve_lower_dirs(
            &self,
            erofs_devices: &[String],
        ) -> io::Result<Vec<PathBuf>> {
            let mut lowers = Vec::with_capacity(erofs_devices.len());
            for dev in erofs_devices {
                lowers.push(self.resolve_one(dev)?);
            }
            Ok(lowers)
        }

        fn resolve_one(&self, dev: &str) -> io::Result<PathBuf> {
            if !is_valid_erofs_device(dev) {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            let dev_name = dev
                .strip_prefix("/dev/")
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;

            let cached_opt = {
                let mut entries = self
                    .entries
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                loop {
                    match entries.get(dev) {
                        Some(ErofsSlot::Mounting) => {
                            #[cfg(test)]
                            {
                                self.blocked_waiters
                                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                self.changed.notify_all();
                            }
                            entries = self
                                .changed
                                .wait(entries)
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            #[cfg(test)]
                            {
                                self.blocked_waiters
                                    .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                            }
                        }
                        Some(ErofsSlot::Quarantined) => {
                            return Err(io::Error::new(
                                io::ErrorKind::WouldBlock,
                                "shared erofs mount target is quarantined after failed rollback",
                            ));
                        }
                        Some(ErofsSlot::Mounted(entry)) => break Some(entry.clone()),
                        None => {
                            if entries.len() >= MAX_CACHED_EROFS_MOUNTS {
                                return Err(io::Error::from(io::ErrorKind::OutOfMemory));
                            }
                            entries.insert(dev.to_owned(), ErofsSlot::Mounting);
                            break None;
                        }
                    }
                }
            };

            if let Some(entry) = cached_opt {
                // Capture a fresh live device inspection AFTER waking from any single-flight wait
                // so a waiter can never accept a device whose identity drifted while it waited.
                let live_dev_id = self.backend.inspect_block_device(dev)?;
                if entry.device_id != live_dev_id {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "erofs block device identity drifted from cached mount",
                    ));
                }
                let current_mount_id = self.backend.inspect_mount_dir(&entry.mount_path)?;
                if current_mount_id != entry.mount_id {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "cached erofs lower mountpoint identity drifted",
                    ));
                }
                return Ok(entry.mount_path);
            }

            let mut mounting_guard = ErofsMountingGuard::new(self, dev.to_owned());
            let pre_dev_id = self.backend.inspect_block_device(dev)?;
            let mount_path = self.root_dir.join(dev_name);
            self.backend.mount_readonly(dev, &mount_path)?;
            // Establish rollback ownership immediately once `mount(2)` has succeeded; any error
            // or panic during inspection, post-mount identity verification, or publication rolls
            // back the mount (or quarantines the target if rollback cannot be confirmed).
            mounting_guard.mark_mount_installed(mount_path.clone());

            let mount_id = self.backend.inspect_mount_dir(&mount_path)?;

            // Re-verify the block device identity after mounting so a device swap racing with
            // `mount(2)` cannot be published into the boot cache.
            let post_dev_id = self.backend.inspect_block_device(dev)?;
            if post_dev_id != pre_dev_id {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "erofs block device identity changed during mount",
                ));
            }

            let entry = CachedErofsEntry {
                mount_path: mount_path.clone(),
                device_id: pre_dev_id,
                mount_id,
            };
            {
                let mut entries = self
                    .entries
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                entries.insert(dev.to_owned(), ErofsSlot::Mounted(entry));
                mounting_guard.disarm();
                self.changed.notify_all();
            }
            Ok(mount_path)
        }
    }
}

#[cfg(any(target_os = "linux", test))]
use shared_erofs::{BlockDeviceIdentity, ErofsMountBackend, MountDirIdentity, SharedErofsRegistry};

/// Default root directory for guest-owned boot-scoped immutable EROFS lower mounts.
#[cfg(target_os = "linux")]
const SHARED_EROFS_MOUNT_ROOT: &str = "/run/hack-erofs";

/// Production Linux container runtime executing directly on EROFS + OverlayFS + namespaces.
#[derive(Debug)]
#[cfg_attr(not(target_os = "linux"), derive(Default))]
pub struct OsContainerRuntime {
    #[cfg(target_os = "linux")]
    state: std::sync::Mutex<linux_runtime::ContainerRegistryState>,
    #[cfg(target_os = "linux")]
    changed: std::sync::Condvar,
    #[cfg(target_os = "linux")]
    shutdown_flag: std::sync::atomic::AtomicBool,
    /// Boot-scoped immutable EROFS lower mount cache (`/run/hack-erofs/<dev>`).
    /// Always resolved BEFORE acquiring `ns_mount_lock`; never acquires `state` or `ns_mount_lock`.
    #[cfg(target_os = "linux")]
    erofs_mounts: SharedErofsRegistry<linux_runtime::OsErofsMountBackend>,
    /// Permanent level-triggered shutdown wakeup pipe (`O_CLOEXEC | O_NONBLOCK`). Signaled once
    /// by `close_admission()` and never drained so every blocked `ContainerWait` wakes immediately.
    #[cfg(target_os = "linux")]
    shutdown_wake: Option<linux_runtime::ContainerWakePipe>,
    /// Tracks all active per-container mounts (`/run/hack-containers/...`) and serializes
    /// overlay mount + `fork()` so newly forked containers always snapshot and detach every
    /// unrelated sibling container's writable mounts inside their private mount namespace.
    /// Never acquired while holding `state` (and vice versa).
    #[cfg(target_os = "linux")]
    ns_mount_lock: std::sync::Mutex<std::collections::BTreeSet<std::path::PathBuf>>,
    /// Single shared `poll(2)` drainer thread capturing bounded persistent container stdout/stderr
    /// logs (`CAP_CONTAINER_LOGS`). Never acquires `state` or `ns_mount_lock`.
    #[cfg(target_os = "linux")]
    log_drainer: unix_helpers::ContainerLogDrainer,
}

#[cfg(target_os = "linux")]
impl Default for OsContainerRuntime {
    fn default() -> Self {
        Self {
            state: std::sync::Mutex::default(),
            changed: std::sync::Condvar::new(),
            shutdown_flag: std::sync::atomic::AtomicBool::new(false),
            erofs_mounts: SharedErofsRegistry::new(
                std::path::PathBuf::from(SHARED_EROFS_MOUNT_ROOT),
                linux_runtime::OsErofsMountBackend,
            ),
            shutdown_wake: linux_runtime::ContainerWakePipe::new(),
            ns_mount_lock: std::sync::Mutex::default(),
            log_drainer: unix_helpers::ContainerLogDrainer::new(),
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl ContainerOps for OsContainerRuntime {
    fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

#[cfg(target_os = "linux")]
mod linux_runtime {
    mod stream;
    use super::unix_helpers::{
        FdPollOutcome, LogRegistrationGuard, PipeReadOutcome, child_exited_without_reap,
        drain_fd_bounded, ensure_pinned_subdir, open_dir_nofollow_cloexec, parse_proc_ppid,
        poll_fd_readable_until, read_fd_until_eof_outcome, resolve_container_user_in_rootfs,
        write_container_etc_hosts, write_self_to_cgroup_procs,
    };
    use super::*;
    use std::{
        collections::{BTreeMap, BTreeSet},
        ffi::{CStr, CString, OsStr},
        fs,
        io::Read,
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
            unix::ffi::OsStrExt,
        },
        path::PathBuf,
        sync::{
            Arc, Condvar, Mutex,
            atomic::{AtomicBool, AtomicU64, Ordering},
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
    pub(super) const STAGE_WORKDIR: u8 = 8;
    pub(super) const STAGE_EXEC: u8 = 9;
    const STAGE_SETNS: u8 = 10;
    const STAGE_PRIVILEGES: u8 = 11;
    const STAGE_CGROUP: u8 = 12;
    const STAGE_INIT_SETUP: u8 = 13;
    pub(super) const STAGE_BIND_MOUNT: u8 = 14;

    /// Linux `uapi/linux/openat2.h` `struct open_how`.
    #[repr(C)]
    struct LinuxOpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }

    const RESOLVE_NO_XDEV: u64 = 0x01;
    const RESOLVE_NO_SYMLINKS: u64 = 0x04;
    const RESOLVE_BENEATH: u64 = 0x08;

    /// Linux `uapi/linux/mount.h` `struct mount_attr` (`MOUNT_ATTR_SIZE_VER0 = 32`).
    #[repr(C)]
    struct LinuxMountAttr {
        attr_set: u64,
        attr_clr: u64,
        propagation: u64,
        userns_fd: u64,
    }

    const OPEN_TREE_CLONE: libc::c_uint = 1;
    const OPEN_TREE_CLOEXEC: libc::c_uint = libc::O_CLOEXEC as libc::c_uint;
    const MOVE_MOUNT_F_EMPTY_PATH: libc::c_uint = 0x0000_0004;
    const MOVE_MOUNT_T_EMPTY_PATH: libc::c_uint = 0x0000_0040;
    const MOUNT_ATTR_RDONLY: u64 = 0x0000_0001;
    const MOUNT_ATTR_NOSUID: u64 = 0x0000_0002;
    const MOUNT_ATTR_NODEV: u64 = 0x0000_0004;

    /// Pre-allocated C-string representation of one validated per-container directory bind mount
    /// ready for async-signal-safe execution inside the post-fork container mount namespace.
    pub(super) struct PreparedBindMount {
        allowed_root_segs: Vec<CString>,
        expected_root_dev_ino: Option<(u64, u64)>,
        source_rel_segs: Vec<CString>,
        target_segs: Vec<CString>,
        readonly: bool,
    }

    pub(super) fn prepare_bind_mounts(
        mounts: &[ContainerBindMountInput],
    ) -> io::Result<Vec<PreparedBindMount>> {
        // Sort shallowest target paths first so parent mounts always precede nested child mounts.
        let mut ordered: Vec<&ContainerBindMountInput> = mounts.iter().collect();
        ordered.sort_by(|a, b| {
            let depth_a = a.target[1..].split('/').count();
            let depth_b = b.target[1..].split('/').count();
            depth_a.cmp(&depth_b).then_with(|| a.target.cmp(&b.target))
        });

        let mut prepared = Vec::with_capacity(ordered.len());
        for mount in ordered {
            let root_str = mount
                .allowed_root
                .to_str()
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
            if !is_valid_container_mount_source(root_str)
                || !is_valid_container_mount_source(&mount.source)
                || !is_valid_container_mount_target(&mount.target)
                || !path_is_under_canonical_root(&mount.source, root_str)
            {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            let mut allowed_root_segs = Vec::new();
            for seg in root_str[1..].split('/') {
                allowed_root_segs.push(
                    CString::new(seg).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?,
                );
            }
            if allowed_root_segs.is_empty() {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            let rel_source = mount
                .source
                .strip_prefix(root_str)
                .unwrap_or("")
                .trim_start_matches('/');
            let mut source_rel_segs = Vec::new();
            if !rel_source.is_empty() {
                for seg in rel_source.split('/') {
                    source_rel_segs.push(
                        CString::new(seg)
                            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?,
                    );
                }
            }
            let mut target_segs = Vec::new();
            for seg in mount.target[1..].split('/') {
                target_segs.push(
                    CString::new(seg).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?,
                );
            }
            if target_segs.is_empty() {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            prepared.push(PreparedBindMount {
                allowed_root_segs,
                expected_root_dev_ino: mount.expected_root_dev_ino,
                source_rel_segs,
                target_segs,
                readonly: mount.readonly,
            });
        }
        Ok(prepared)
    }

    pub(super) fn prepare_exec_candidates(
        program: &str,
        env: &[String],
    ) -> io::Result<Vec<CString>> {
        build_container_exec_candidates(program, env)
            .into_iter()
            .map(CString::new)
            .collect::<Result<_, _>>()
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
    }

    /// Execute the first runnable `PATH` candidate inside the final container chroot (so binaries
    /// supplied by per-container bind mounts are discovered with exact `PATH` precedence).
    ///
    /// # Safety
    /// Must be called only in a single-threaded post-fork container process with pre-allocated
    /// C strings and valid `err_w_fd`.
    pub(super) unsafe fn exec_container_candidates(
        candidates: &[CString],
        argv_ptrs: &[*const libc::c_char],
        env_ptrs: &[*const libc::c_char],
        err_w_fd: libc::c_int,
    ) -> ! {
        unsafe {
            let mut saved_errno: libc::c_int = libc::ENOENT;
            for cand in candidates {
                libc::execve(cand.as_ptr(), argv_ptrs.as_ptr(), env_ptrs.as_ptr());
                let errno = io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(libc::ENOENT);
                if matches!(errno, libc::ENOENT | libc::ENOTDIR) {
                    continue;
                }
                if saved_errno == libc::ENOENT {
                    saved_errno = errno;
                }
                if !matches!(errno, libc::EACCES | libc::EISDIR | libc::ELOOP) {
                    report_raw_errno_and_exit(err_w_fd, STAGE_EXEC, errno);
                }
            }
            report_raw_errno_and_exit(err_w_fd, STAGE_EXEC, saved_errno);
        }
    }

    unsafe fn open_or_mkdir_pinned_dir(
        parent_fd: libc::c_int,
        seg: &CString,
    ) -> Result<libc::c_int, libc::c_int> {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let fd = unsafe { libc::openat(parent_fd, seg.as_ptr(), flags) };
        if fd >= 0 {
            return Ok(fd);
        }
        let errno = io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO);
        if errno != libc::ENOENT {
            return Err(errno);
        }
        if unsafe { libc::mkdirat(parent_fd, seg.as_ptr(), 0o755) } != 0 {
            let mk_err = io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO);
            if mk_err != libc::EEXIST {
                return Err(mk_err);
            }
        }
        let fd2 = unsafe { libc::openat(parent_fd, seg.as_ptr(), flags) };
        if fd2 >= 0 {
            Ok(fd2)
        } else {
            Err(io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO))
        }
    }

    /// Apply pre-validated per-container directory bind mounts inside the container's private
    /// `CLONE_NEWNS` mount namespace before `chroot(".")`.
    ///
    /// 1. Pins `allowed_root` by walking EVERY segment from `"/"` with
    ///    `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`, verifies its `(st_dev, st_ino)` against the
    ///    identity captured at mount registration time, and walks relative source segments with
    ///    `O_NOFOLLOW`.
    /// 2. Creates a detached non-recursive mount clone via `open_tree(OPEN_TREE_CLONE)` and
    ///    applies `MS_PRIVATE`, `MOUNT_ATTR_NOSUID`, `MOUNT_ATTR_NODEV`, and optional
    ///    `MOUNT_ATTR_RDONLY` atomically via `mount_setattr` BEFORE attaching the mount.
    /// 3. Pins/creates the target mountpoint inside `child_merged_fd` with `O_NOFOLLOW` and
    ///    attaches the configured detached tree directly via `move_mount` (zero reopen-by-name
    ///    and zero writable-before-readonly race window).
    ///
    /// # Safety
    /// Must be called only in the single-threaded post-fork container monitor child inside its
    /// private `CLONE_NEWNS` before `chroot(".")`, with `child_merged_fd` and `err_w_fd` open.
    pub(super) unsafe fn apply_container_bind_mounts(
        child_merged_fd: libc::c_int,
        mounts: &[PreparedBindMount],
        err_w_fd: libc::c_int,
    ) {
        let dir_flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        unsafe {
            for mount in mounts {
                // 1. Walk every segment of `allowed_root` from `/` with O_NOFOLLOW so no
                //    intermediate or final symlink can redirect resolution outside the mount root.
                let mut src_fd = libc::open(
                    c"/".as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                );
                if src_fd < 0 {
                    report_err_and_exit(err_w_fd, STAGE_BIND_MOUNT);
                }
                for seg in &mount.allowed_root_segs {
                    let next = libc::openat(src_fd, seg.as_ptr(), dir_flags);
                    let errno = io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or(libc::EIO);
                    let _ = libc::close(src_fd);
                    if next < 0 {
                        report_raw_errno_and_exit(err_w_fd, STAGE_BIND_MOUNT, errno);
                    }
                    src_fd = next;
                }
                let Some((exp_dev, exp_ino)) = mount.expected_root_dev_ino else {
                    let _ = libc::close(src_fd);
                    report_raw_errno_and_exit(err_w_fd, STAGE_BIND_MOUNT, libc::EXDEV);
                };
                let mut st: libc::stat = std::mem::zeroed();
                if libc::fstat(src_fd, &mut st) != 0 {
                    let errno = io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or(libc::EIO);
                    let _ = libc::close(src_fd);
                    report_raw_errno_and_exit(err_w_fd, STAGE_BIND_MOUNT, errno);
                }
                if (st.st_dev as u64, st.st_ino as u64) != (exp_dev, exp_ino) {
                    let _ = libc::close(src_fd);
                    report_raw_errno_and_exit(err_w_fd, STAGE_BIND_MOUNT, libc::EXDEV);
                }
                // Walk relative source segments strictly within the verified mount root using
                // `openat2(RESOLVE_NO_XDEV | RESOLVE_NO_SYMLINKS | RESOLVE_BENEATH)` so traversal
                // cannot follow symlinks or cross into any unregistered submount (including
                // same-filesystem bind submounts).
                let how = LinuxOpenHow {
                    flags: (libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64,
                    mode: 0,
                    resolve: RESOLVE_NO_XDEV | RESOLVE_NO_SYMLINKS | RESOLVE_BENEATH,
                };
                for seg in &mount.source_rel_segs {
                    let next = libc::syscall(
                        libc::SYS_openat2,
                        src_fd,
                        seg.as_ptr(),
                        &how as *const LinuxOpenHow,
                        std::mem::size_of::<LinuxOpenHow>(),
                    ) as libc::c_int;
                    let errno = io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or(libc::EIO);
                    let _ = libc::close(src_fd);
                    if next < 0 {
                        report_raw_errno_and_exit(err_w_fd, STAGE_BIND_MOUNT, errno);
                    }
                    src_fd = next;
                }

                // Refuse RW bind mount when underlying filesystem is already read-only.
                let mut vfs: libc::statvfs = std::mem::zeroed();
                if libc::fstatvfs(src_fd, &mut vfs) != 0 {
                    let errno = io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or(libc::EIO);
                    let _ = libc::close(src_fd);
                    report_raw_errno_and_exit(err_w_fd, STAGE_BIND_MOUNT, errno);
                }
                if !mount.readonly && (vfs.f_flag & libc::ST_RDONLY) != 0 {
                    let _ = libc::close(src_fd);
                    report_raw_errno_and_exit(err_w_fd, STAGE_BIND_MOUNT, libc::EROFS);
                }

                // 2. Clone a detached non-recursive mount from `src_fd` and lock down its
                //    attributes/propagation BEFORE attaching it to the container rootfs.
                let tree_fd = libc::syscall(
                    libc::SYS_open_tree,
                    src_fd,
                    c"".as_ptr(),
                    (libc::AT_EMPTY_PATH as libc::c_uint) | OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC,
                ) as libc::c_int;
                let tree_errno = io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(libc::EIO);
                let _ = libc::close(src_fd);
                if tree_fd < 0 {
                    report_raw_errno_and_exit(err_w_fd, STAGE_BIND_MOUNT, tree_errno);
                }

                let mut attr = LinuxMountAttr {
                    attr_set: MOUNT_ATTR_NOSUID
                        | MOUNT_ATTR_NODEV
                        | if mount.readonly { MOUNT_ATTR_RDONLY } else { 0 },
                    attr_clr: 0,
                    propagation: libc::MS_PRIVATE,
                    userns_fd: 0,
                };
                if libc::syscall(
                    libc::SYS_mount_setattr,
                    tree_fd,
                    c"".as_ptr(),
                    libc::AT_EMPTY_PATH as libc::c_uint,
                    (&mut attr as *mut LinuxMountAttr).cast::<libc::c_void>(),
                    std::mem::size_of::<LinuxMountAttr>(),
                ) != 0
                {
                    let errno = io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or(libc::EIO);
                    let _ = libc::close(tree_fd);
                    report_raw_errno_and_exit(err_w_fd, STAGE_BIND_MOUNT, errno);
                }

                // 3. Pin (creating missing directories) target mountpoint inside `child_merged_fd`,
                //    refusing any symlink or non-directory at every step.
                let mut cur_fd = child_merged_fd;
                let mut owns_cur = false;
                for seg in &mount.target_segs {
                    match open_or_mkdir_pinned_dir(cur_fd, seg) {
                        Ok(next) => {
                            if owns_cur {
                                let _ = libc::close(cur_fd);
                            }
                            cur_fd = next;
                            owns_cur = true;
                        }
                        Err(errno) => {
                            let _ = libc::close(tree_fd);
                            if owns_cur {
                                let _ = libc::close(cur_fd);
                            }
                            report_raw_errno_and_exit(err_w_fd, STAGE_BIND_MOUNT, errno);
                        }
                    }
                }

                // 4. Attach the already-private, already-restricted detached mount directly onto
                //    the pinned target fd via `move_mount`.
                let move_rc = libc::syscall(
                    libc::SYS_move_mount,
                    tree_fd,
                    c"".as_ptr(),
                    cur_fd,
                    c"".as_ptr(),
                    MOVE_MOUNT_F_EMPTY_PATH | MOVE_MOUNT_T_EMPTY_PATH,
                );
                let move_errno = io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(libc::EIO);
                let _ = libc::close(tree_fd);
                if owns_cur {
                    let _ = libc::close(cur_fd);
                }
                if move_rc != 0 {
                    report_raw_errno_and_exit(err_w_fd, STAGE_BIND_MOUNT, move_errno);
                }
            }
        }
    }

    /// Signals forwarded from the built-in container PID 1 init shim to the workload child (PID 2).
    const PID1_FORWARDED_SIGNALS: [libc::c_int; 7] = [
        libc::SIGTERM,
        libc::SIGINT,
        libc::SIGQUIT,
        libc::SIGHUP,
        libc::SIGUSR1,
        libc::SIGUSR2,
        libc::SIGALRM,
    ];

    /// Non-`SIG_DFL` no-op handler installed on container PID 1 before blocking signals for
    /// `signalfd(2)`.
    ///
    /// Linux marks PID 1 of a child PID namespace `SIGNAL_UNKILLABLE` and silently drops any
    /// non-`SIGKILL`/`SIGSTOP` signal whose disposition is `SIG_DFL`, even when blocked in
    /// `sigprocmask(2)`. Installing an explicit caught handler ensures the kernel queues these
    /// signals so `signalfd(2)` receives them synchronously without invoking this function.
    extern "C" fn pid1_noop_signal_handler(_sig: libc::c_int) {}

    const LINUX_CAPABILITY_VERSION_3: u32 = 0x2008_0522;

    #[repr(C)]
    struct CapUserHeader {
        version: u32,
        pid: i32,
    }

    #[repr(C)]
    struct CapUserData {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }

    #[derive(Debug)]
    pub(super) struct ContainerWakePipe {
        read: OwnedFd,
        write: OwnedFd,
    }

    impl ContainerWakePipe {
        pub(super) fn new() -> Option<Self> {
            let mut fds = [0 as libc::c_int; 2];
            // SAFETY: `fds` is a valid two-element writable array for `pipe2(2)`.
            if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
                return None;
            }
            // SAFETY: Both descriptors are fresh valid fds owned exclusively here.
            unsafe {
                Some(Self {
                    read: OwnedFd::from_raw_fd(fds[0]),
                    write: OwnedFd::from_raw_fd(fds[1]),
                })
            }
        }

        fn read_fd(&self) -> RawFd {
            self.read.as_raw_fd()
        }

        fn signal(&self) {
            let b = [1u8];
            loop {
                // SAFETY: `self.write` is a live nonblocking pipe descriptor.
                let rc = unsafe { libc::write(self.write.as_raw_fd(), b.as_ptr().cast(), 1) };
                if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                // `rc > 0` wrote a wake byte; `EAGAIN` means the pipe is already non-empty and
                // level-triggered readable for all waiters.
                break;
            }
        }
    }

    #[derive(Debug, Default)]
    pub(super) struct ContainerRegistryState {
        pub(super) slots: BTreeMap<String, ContainerSlot>,
        pub(super) preserved_rw: BTreeMap<String, PathBuf>,
        pub(super) quarantined_rw: BTreeMap<String, PathBuf>,
        pub(super) admission_closed: bool,
        pub(super) in_flight_starts: usize,
        pub(super) in_flight_runs: usize,
        pub(super) active_waiters: usize,
        pub(super) next_generation: u64,
    }

    impl ContainerRegistryState {
        pub(super) fn allocate_generation(&mut self) -> io::Result<u64> {
            let next = self
                .next_generation
                .checked_add(1)
                .ok_or_else(|| io::Error::other("container generation counter exhausted"))?;
            self.next_generation = next;
            Ok(next)
        }

        /// Finalize a `keep_state` stop by preserving `rw_dir` on a clean unmount, quarantining
        /// it when the overlay was still busy (blocking retry/restart until an explicit
        /// destructive stop), or returning it for immediate cleanup once shutdown closes admission.
        pub(super) fn record_keep_state_stop(
            &mut self,
            id: &str,
            rw_dir: PathBuf,
            clean_unmount: bool,
        ) -> Option<PathBuf> {
            let discard = if self.admission_closed {
                Some(rw_dir)
            } else if clean_unmount {
                self.preserved_rw.insert(id.to_owned(), rw_dir)
            } else {
                self.quarantined_rw.insert(id.to_owned(), rw_dir)
            };
            if matches!(self.slots.get(id), Some(ContainerSlot::Stopping { .. })) {
                self.slots.remove(id);
            }
            discard
        }
    }

    #[derive(Debug)]
    pub(super) enum ContainerSlot {
        Starting,
        Active(Box<PersistentContainer>),
        Stopping {
            active_execs: usize,
            generation: u64,
        },
    }

    /// Authoritative lifecycle state of a persistent container's monitor child.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum MonitorExitState {
        /// Monitor child is still owned and unreaped.
        Running,
        /// Monitor child was reaped authoritatively with this decoded exit code.
        Exited(i32),
        /// Reaper ownership was lost (`ECHILD`) without a captured exit status; the exit code is
        /// unknown and `monitor_pid` must never be signaled or waited again.
        Unknown,
    }

    impl MonitorExitState {
        fn is_running(self) -> bool {
            matches!(self, Self::Running)
        }

        fn ps_exit_code(self) -> i32 {
            match self {
                Self::Running => 0,
                Self::Exited(code) => code,
                Self::Unknown => -1,
            }
        }
    }

    #[derive(Debug)]
    pub(super) struct PersistentContainer {
        template: Option<stream::Template>,
        generation: u64,
        monitor_pid: libc::pid_t,
        monitor_pidfd: Option<OwnedFd>,
        container_pid: libc::pid_t,
        container_pidfd: Option<OwnedFd>,
        proc_dir_fd: Option<OwnedFd>,
        #[allow(dead_code)]
        merged_dir: PathBuf,
        base_dir: PathBuf,
        rw_dir: PathBuf,
        mounts: Vec<CString>,
        cgroup_dir: Option<PathBuf>,
        privilege_policy: WorkloadPrivilegePolicy,
        env: Vec<String>,
        workdir: String,
        log_buffers: Arc<Mutex<ContainerLogBuffers>>,
        log_reg_id: Option<u64>,
        frozen: bool,
        exit_state: MonitorExitState,
        active_execs: usize,
    }

    #[cfg(test)]
    impl PersistentContainer {
        pub(super) fn new_for_wait_ready_test(
            generation: u64,
            monitor_pid: libc::pid_t,
            monitor_pidfd: Option<OwnedFd>,
            container_pid: libc::pid_t,
            container_pidfd: Option<OwnedFd>,
        ) -> Self {
            Self {
                generation,
                monitor_pid,
                monitor_pidfd,
                container_pid,
                container_pidfd,
                proc_dir_fd: None,
                merged_dir: PathBuf::new(),
                base_dir: PathBuf::new(),
                rw_dir: PathBuf::new(),
                mounts: Vec::new(),
                cgroup_dir: None,
                privilege_policy: WorkloadPrivilegePolicy::default_unprivileged(),
                template: None,
                env: Vec::new(),
                workdir: "/".to_owned(),
                log_buffers: Arc::new(Mutex::new(ContainerLogBuffers::new(
                    DEFAULT_CONTAINER_LOG_RING_BYTES,
                ))),
                log_reg_id: None,
                frozen: false,
                exit_state: MonitorExitState::Running,
                active_execs: 0,
            }
        }

        pub(super) fn set_frozen_for_test(&mut self, frozen: bool) {
            self.frozen = frozen;
        }

        pub(super) fn new_for_wait_test(
            generation: u64,
            monitor_pid: libc::pid_t,
            monitor_pidfd: Option<OwnedFd>,
            exit_code: Option<i32>,
        ) -> Self {
            Self {
                generation,
                monitor_pid,
                monitor_pidfd,
                container_pid: monitor_pid,
                container_pidfd: None,
                proc_dir_fd: None,
                merged_dir: PathBuf::new(),
                base_dir: PathBuf::new(),
                rw_dir: PathBuf::new(),
                mounts: Vec::new(),
                cgroup_dir: None,
                privilege_policy: WorkloadPrivilegePolicy::default_unprivileged(),
                template: None,
                env: Vec::new(),
                workdir: "/".to_owned(),
                log_buffers: Arc::new(Mutex::new(ContainerLogBuffers::new(
                    DEFAULT_CONTAINER_LOG_RING_BYTES,
                ))),
                log_reg_id: None,
                frozen: false,
                exit_state: match exit_code {
                    Some(code) => MonitorExitState::Exited(code),
                    None => MonitorExitState::Running,
                },
                active_execs: 0,
            }
        }
    }

    /// RAII guard tracking an active blocking `ContainerWait` caller so `active_waiters` stays
    /// strictly bounded and shutdown settling observes waiter release on every exit path.
    struct WaiterSlotGuard<'a> {
        state: &'a Mutex<ContainerRegistryState>,
        changed: &'a Condvar,
    }

    impl Drop for WaiterSlotGuard<'_> {
        fn drop(&mut self) {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.active_waiters = guard.active_waiters.saturating_sub(1);
            self.changed.notify_all();
        }
    }

    fn dup_fd_cloexec(fd: &OwnedFd) -> io::Result<OwnedFd> {
        // SAFETY: `F_DUPFD_CLOEXEC` duplicates an open descriptor atomically with `FD_CLOEXEC`.
        let duped = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
        if duped < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `duped` is a newly created valid fd owned exclusively here.
        Ok(unsafe { OwnedFd::from_raw_fd(duped) })
    }

    impl PersistentContainer {
        #[cfg(test)]
        pub(super) fn new_for_test(
            monitor_pid: libc::pid_t,
            monitor_pidfd: Option<OwnedFd>,
            container_pid: libc::pid_t,
            container_pidfd: Option<OwnedFd>,
        ) -> Self {
            Self {
                generation: 1,
                monitor_pid,
                monitor_pidfd,
                container_pid,
                container_pidfd,
                proc_dir_fd: None,
                merged_dir: PathBuf::new(),
                base_dir: PathBuf::new(),
                rw_dir: PathBuf::new(),
                mounts: Vec::new(),
                cgroup_dir: None,
                privilege_policy: WorkloadPrivilegePolicy::default_unprivileged(),
                template: None,
                env: Vec::new(),
                workdir: "/".to_owned(),
                log_buffers: Arc::new(Mutex::new(ContainerLogBuffers::new(
                    DEFAULT_CONTAINER_LOG_RING_BYTES,
                ))),
                log_reg_id: None,
                frozen: false,
                exit_state: MonitorExitState::Running,
                active_execs: 0,
            }
        }

        #[cfg(test)]
        pub(super) const fn exit_code_for_test(&self) -> Option<i32> {
            match self.exit_state {
                MonitorExitState::Exited(code) => Some(code),
                MonitorExitState::Running | MonitorExitState::Unknown => None,
            }
        }

        fn refresh_exit_status(&mut self) {
            if !self.exit_state.is_running() {
                return;
            }
            let mut st: libc::c_int = 0;
            // SAFETY: `monitor_pid` is our unreaped child process.
            let rc = unsafe { libc::waitpid(self.monitor_pid, &mut st, libc::WNOHANG) };
            if rc == self.monitor_pid {
                self.exit_state = MonitorExitState::Exited(decode_wait_status(st));
                self.frozen = false;
            } else if rc < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD) {
                self.exit_state = MonitorExitState::Unknown;
                self.frozen = false;
            }
        }
    }

    pub(super) fn decode_wait_status(st: libc::c_int) -> i32 {
        if libc::WIFEXITED(st) {
            libc::WEXITSTATUS(st)
        } else if libc::WIFSIGNALED(st) {
            128 + libc::WTERMSIG(st)
        } else {
            1
        }
    }

    /// Finish the intermediate process after its workload has forked.
    ///
    /// # Safety
    /// The caller must be the single-threaded monitor with a private descriptor
    /// table. All reports are sent and only waiting for its own child remains.
    pub(super) unsafe fn wait_for_workload(child: libc::pid_t) -> ! {
        // SAFETY: The monitor never execs. Drop even unrelated CLOEXEC writers
        // inherited from concurrent starts before waiting, or a sibling can
        // wait for pipe EOF for the entire lifetime of this workload. The
        // agent and workload each have their own descriptor table.
        unsafe {
            close_fork_fds_from(0);

            let mut status = 0;
            loop {
                if libc::waitpid(child, &mut status, 0) == child {
                    libc::_exit(decode_wait_status(status));
                }
                if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                    libc::_exit(1);
                }
            }
        }
    }

    /// # Safety
    /// Only for a fork child with a private descriptor table. Everything at
    /// or above `first` must be disposable. Do not allocate or reopen /proc
    /// here because the child may already be inside a workload's root.
    unsafe fn close_fork_fds_from(first: libc::c_int) {
        // SAFETY: close_range operates only on this child's descriptor table.
        // Older kernels lack it, and filters may refuse it. Bound the fallback
        // by Linux's default nr_open even if the hard limit is unlimited.
        unsafe {
            if libc::syscall(libc::SYS_close_range, first as u32, u32::MAX, 0u32) == 0 {
                return;
            }
            let mut limits = libc::rlimit64 {
                rlim_cur: 0,
                rlim_max: 0,
            };
            let hard = if libc::syscall(
                libc::SYS_prlimit64,
                0,
                libc::RLIMIT_NOFILE,
                std::ptr::null::<libc::rlimit64>(),
                &mut limits,
            ) == 0
            {
                limits.rlim_max
            } else {
                u64::MAX
            };
            for fd in first..fallback_fd_end(hard) {
                let _ = libc::close(fd);
            }
        }
    }

    fn fallback_fd_end(hard: u64) -> libc::c_int {
        hard.min(1 << 20) as libc::c_int
    }

    #[test]
    fn monitor_fallback_bounds_even_an_unlimited_file_table() {
        assert_eq!(fallback_fd_end(4096), 4096);
        assert_eq!(fallback_fd_end(1_073_741_816), 1 << 20);
        assert_eq!(fallback_fd_end(u64::MAX), 1 << 20);
    }

    #[test]
    fn waiting_monitor_releases_a_sibling_startup_pipe_before_its_workload_exits() {
        use std::io::Write as _;

        let (reader, writer) = io::pipe().unwrap();
        let (gate, mut release) = io::pipe().unwrap();
        let blocked = gate.as_raw_fd();

        // SAFETY: Both children use only raw syscalls and _exit after fork.
        let monitor = unsafe { libc::fork() };
        assert!(monitor >= 0, "fork failed");
        if monitor == 0 {
            // SAFETY: The monitor has no other threads. Its child drops the
            // sibling writer, as a successful exec with CLOEXEC would do.
            unsafe {
                let child = libc::fork();
                if child < 0 {
                    libc::_exit(100);
                }
                if child == 0 {
                    // Keep only the release pipe. Other tests can have live
                    // CLOEXEC writers in the parent at the moment of fork.
                    if blocked != 0 && libc::dup2(blocked, 0) != 0 {
                        libc::_exit(102);
                    }
                    close_fork_fds_from(1);
                    let mut byte = 0u8;
                    loop {
                        let n = libc::read(0, (&mut byte as *mut u8).cast(), 1);
                        if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                            continue;
                        }
                        libc::_exit(if n == 1 && byte == 1 { 23 } else { 101 });
                    }
                }
                wait_for_workload(child);
            }
        }

        drop(gate);
        drop(writer);
        let result = read_fd_until_eof_outcome(reader.as_raw_fd(), 4, Duration::from_secs(2));
        // Always release and reap before asserting, including on the failing control.
        let sent = release.write_all(&[1]);
        drop(release);
        let mut status = 0;
        loop {
            // SAFETY: This test owns the unreaped monitor and the status slot.
            let waited = unsafe { libc::waitpid(monitor, &mut status, 0) };
            if waited < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            assert_eq!(waited, monitor);
            break;
        }
        sent.unwrap();
        assert_eq!(decode_wait_status(status), 23);
        assert!(matches!(result, PipeReadOutcome::Eof(data) if data.is_empty()));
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

    fn cstring_to_path(cstr: &CString) -> PathBuf {
        PathBuf::from(OsStr::from_bytes(cstr.as_bytes()))
    }

    fn register_live_mounts(
        live_mounts: &mut BTreeSet<PathBuf>,
        mounts: &[CString],
        rw_dir: Option<&Path>,
    ) {
        for target in mounts {
            live_mounts.insert(cstring_to_path(target));
        }
        if let Some(rw) = rw_dir {
            live_mounts.insert(rw.to_path_buf());
        }
    }

    fn unregister_live_mounts(
        ns_mount_lock: &Mutex<BTreeSet<PathBuf>>,
        mounts: &[CString],
        rw_dir: Option<&Path>,
    ) {
        let mut live = ns_mount_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for target in mounts {
            live.remove(&cstring_to_path(target));
        }
        if let Some(rw) = rw_dir {
            live.remove(rw);
        }
    }

    /// Snapshot all live mount paths belonging to other containers (excluding `own_mounts` and
    /// optional `own_rw_dir`), ordered deepest-first so child mounts (`merged`) detach before
    /// parent mounts (`layer-*` / `rw`).
    pub(super) fn snapshot_other_mounts(
        live_mounts: &BTreeSet<PathBuf>,
        own_mounts: &[CString],
        own_rw_dir: Option<&Path>,
    ) -> Vec<CString> {
        let mut own: BTreeSet<&[u8]> = own_mounts.iter().map(|c| c.as_bytes()).collect();
        if let Some(rw) = own_rw_dir {
            own.insert(rw.as_os_str().as_bytes());
        }
        let mut others: Vec<&PathBuf> = live_mounts
            .iter()
            .filter(|path| !own.contains(path.as_os_str().as_bytes()))
            .collect();
        others.sort_by(|a, b| {
            b.as_os_str()
                .len()
                .cmp(&a.as_os_str().len())
                .then_with(|| b.cmp(a))
        });
        others
            .into_iter()
            .filter_map(|path| path_to_cstring(path).ok())
            .collect()
    }

    /// Detach every mount inherited from other containers inside this child's private
    /// `MS_PRIVATE` mount namespace so surviving containers never pin a sibling's OverlayFS
    /// superblock or `upperdir`.
    ///
    /// # Safety
    /// Must be called only inside a freshly unshared `MS_PRIVATE` mount namespace with
    /// pre-allocated `CString` paths.
    pub(super) unsafe fn detach_other_mounts(other_mounts: &[CString]) {
        for target in other_mounts {
            // SAFETY: `target` is a valid NUL-terminated C string pre-allocated before `fork()`.
            unsafe {
                let _ = libc::umount2(target.as_ptr(), libc::MNT_DETACH);
            }
        }
    }

    /// Unmount container overlay/layer mounts and remove `base_dir` and `cgroup_dir`.
    /// Returns `true` when every mount unmounted synchronously without needing lazy `MNT_DETACH`.
    pub(super) fn cleanup_mounts_and_dirs(
        mounts: &mut Vec<CString>,
        base_dir: &Path,
        cgroup_dir: Option<&Path>,
    ) -> bool {
        let mut clean_unmount = true;
        while let Some(target) = mounts.pop() {
            // Attempt synchronous unmount so the superblock is released immediately before any
            // back-to-back warm repeat or keep-state restart. Briefly retry `EBUSY` (up to 100 ms)
            // in case a concurrently forked sibling is finishing its post-`unshare` mount detach;
            // fall back to `MNT_DETACH` and report `clean_unmount = false` if still busy.
            let mut unmounted = false;
            for attempt in 0..20 {
                // SAFETY: `target` is a valid NUL-terminated C string.
                let rc = unsafe { libc::umount2(target.as_ptr(), 0) };
                if rc == 0 {
                    unmounted = true;
                    break;
                }
                let err = io::Error::last_os_error();
                if matches!(err.raw_os_error(), Some(libc::EINVAL) | Some(libc::ENOENT)) {
                    unmounted = true;
                    break;
                }
                if err.raw_os_error() != Some(libc::EBUSY) || attempt == 19 {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            if !unmounted {
                clean_unmount = false;
                // SAFETY: `target` is a valid NUL-terminated C string.
                unsafe {
                    let _ = libc::umount2(target.as_ptr(), libc::MNT_DETACH);
                }
            }
        }
        let _ = fs::remove_dir_all(base_dir);
        if let Some(cg) = cgroup_dir {
            for _ in 0..20 {
                if let Ok(entries) = fs::read_dir(cg) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_dir() {
                            let _ = fs::remove_dir(&path);
                        }
                    }
                }
                match fs::remove_dir(cg) {
                    Ok(()) => break,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => break,
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
        }
        clean_unmount
    }

    fn cleanup_rw_dir(rw_dir: &Path) {
        if let Ok(target) = path_to_cstring(rw_dir) {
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
        let _ = fs::remove_dir_all(rw_dir);
    }

    /// RAII guard guaranteeing all mounts (LIFO), temp directories, optional standalone fresh rw
    /// tmpfs, and optional cgroup leaf are cleaned up on every exit path unless disarmed for a
    /// persistent container.
    struct ContainerCleanupGuard<'a> {
        mounts: Vec<CString>,
        base_dir: PathBuf,
        owned_rw_dir: Option<PathBuf>,
        cgroup_dir: Option<PathBuf>,
        ns_mount_lock: &'a Mutex<BTreeSet<PathBuf>>,
        disarmed: bool,
    }

    impl<'a> ContainerCleanupGuard<'a> {
        fn new(base_dir: PathBuf, ns_mount_lock: &'a Mutex<BTreeSet<PathBuf>>) -> Self {
            Self {
                mounts: Vec::new(),
                base_dir,
                owned_rw_dir: None,
                cgroup_dir: None,
                ns_mount_lock,
                disarmed: false,
            }
        }

        fn push_mount(&mut self, target: CString) {
            self.mounts.push(target);
        }

        fn set_owned_rw_dir(&mut self, dir: PathBuf) {
            self.owned_rw_dir = Some(dir);
        }

        fn set_cgroup_dir(&mut self, dir: PathBuf) {
            self.cgroup_dir = Some(dir);
        }

        fn disarm(mut self) -> (Vec<CString>, PathBuf, Option<PathBuf>) {
            self.disarmed = true;
            let mounts = std::mem::take(&mut self.mounts);
            let base_dir = std::mem::take(&mut self.base_dir);
            let _ = self.owned_rw_dir.take();
            let cgroup_dir = self.cgroup_dir.take();
            (mounts, base_dir, cgroup_dir)
        }

        fn cleanup_with_locked_mounts(&mut self, live_mounts: &mut BTreeSet<PathBuf>) {
            if self.disarmed {
                return;
            }
            self.disarmed = true;
            let tracked_mounts = self.mounts.clone();
            let cg = self.cgroup_dir.take();
            cleanup_mounts_and_dirs(&mut self.mounts, &self.base_dir, cg.as_deref());
            let rw = self.owned_rw_dir.take();
            if let Some(ref rw_dir) = rw {
                cleanup_rw_dir(rw_dir);
            }
            for target in &tracked_mounts {
                live_mounts.remove(&cstring_to_path(target));
            }
            if let Some(ref rw_dir) = rw {
                live_mounts.remove(rw_dir);
            }
        }

        fn cleanup(&mut self) {
            if self.disarmed {
                return;
            }
            self.disarmed = true;
            let tracked_mounts = self.mounts.clone();
            let cg = self.cgroup_dir.take();
            cleanup_mounts_and_dirs(&mut self.mounts, &self.base_dir, cg.as_deref());
            let rw = self.owned_rw_dir.take();
            if let Some(ref rw_dir) = rw {
                cleanup_rw_dir(rw_dir);
            }
            unregister_live_mounts(self.ns_mount_lock, &tracked_mounts, rw.as_deref());
        }
    }

    impl Drop for ContainerCleanupGuard<'_> {
        fn drop(&mut self) {
            self.cleanup();
        }
    }

    /// RAII guard that tracks an in-flight persistent start, returns any reused writable tmpfs
    /// back to `preserved_rw` (or tears it down if shutdown closed admission), and cleans up its
    /// `Starting` slot on early exit, notifying shutdown waiters via `changed`.
    struct SlotReservationGuard<'a> {
        state: &'a Mutex<ContainerRegistryState>,
        changed: &'a Condvar,
        ns_mount_lock: &'a Mutex<BTreeSet<PathBuf>>,
        id: String,
        reused_rw_dir: Option<PathBuf>,
        disarmed: bool,
    }

    impl<'a> SlotReservationGuard<'a> {
        fn new(
            state: &'a Mutex<ContainerRegistryState>,
            changed: &'a Condvar,
            ns_mount_lock: &'a Mutex<BTreeSet<PathBuf>>,
            id: String,
            reused_rw_dir: Option<PathBuf>,
        ) -> Self {
            Self {
                state,
                changed,
                ns_mount_lock,
                id,
                reused_rw_dir,
                disarmed: false,
            }
        }

        fn disarm(&mut self) {
            self.disarmed = true;
            self.reused_rw_dir = None;
        }
    }

    impl Drop for SlotReservationGuard<'_> {
        fn drop(&mut self) {
            let orphan_rw = {
                let mut guard = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let mut orphan = None;
                if !self.disarmed {
                    if let Some(rw_dir) = self.reused_rw_dir.take() {
                        if guard.admission_closed {
                            orphan = Some(rw_dir);
                        } else {
                            orphan = guard.preserved_rw.insert(self.id.clone(), rw_dir);
                        }
                    }
                    if matches!(guard.slots.get(&self.id), Some(ContainerSlot::Starting)) {
                        guard.slots.remove(&self.id);
                    }
                }
                guard.in_flight_starts = guard.in_flight_starts.saturating_sub(1);
                self.changed.notify_all();
                orphan
            };
            if let Some(rw_dir) = orphan_rw {
                cleanup_rw_dir(&rw_dir);
                unregister_live_mounts(self.ns_mount_lock, &[], Some(&rw_dir));
            }
        }
    }

    /// RAII guard tracking an in-flight one-shot `ContainerRun` for shutdown settling.
    struct RunAdmissionGuard<'a> {
        state: &'a Mutex<ContainerRegistryState>,
        changed: &'a Condvar,
    }

    impl Drop for RunAdmissionGuard<'_> {
        fn drop(&mut self) {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.in_flight_runs = guard.in_flight_runs.saturating_sub(1);
            self.changed.notify_all();
        }
    }

    /// RAII guard tracking an active `ContainerExec` against a persistent container so stop and
    /// mount cleanup wait for exec admission/completion before unmounting `merged_dir`.
    struct ExecAdmissionGuard<'a> {
        generation: u64,
        state: &'a Mutex<ContainerRegistryState>,
        changed: &'a Condvar,
        id: String,
    }

    impl Drop for ExecAdmissionGuard<'_> {
        fn drop(&mut self) {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match guard.slots.get_mut(&self.id) {
                Some(ContainerSlot::Active(ctr)) if ctr.generation == self.generation => {
                    ctr.active_execs = ctr.active_execs.saturating_sub(1);
                }
                Some(ContainerSlot::Stopping {
                    active_execs,
                    generation,
                }) if *generation == self.generation => {
                    *active_execs = active_execs.saturating_sub(1);
                }
                _ => {}
            }
            self.changed.notify_all();
        }
    }

    /// RAII guard guaranteeing a forked monitor/child process is killed and reaped on early error.
    struct ChildReapGuard {
        pid: libc::pid_t,
        cgroup_dir: Option<PathBuf>,
        disarmed: bool,
    }

    impl ChildReapGuard {
        fn new(pid: libc::pid_t, cgroup_dir: Option<PathBuf>) -> Self {
            Self {
                pid,
                cgroup_dir,
                disarmed: false,
            }
        }

        fn disarm(&mut self) {
            self.disarmed = true;
        }
    }

    impl Drop for ChildReapGuard {
        fn drop(&mut self) {
            if self.disarmed || self.pid <= 0 {
                return;
            }
            kill_and_reap_process_tree(self.pid, self.cgroup_dir.as_deref());
        }
    }

    fn kill_and_reap_process_tree(pid: libc::pid_t, cgroup_dir: Option<&Path>) {
        if let Some(cg) = cgroup_dir {
            let _ = fs::write(cg.join("cgroup.kill"), b"1\n");
        }
        // SAFETY: `pid` is our unreaped child process (with its own process group `-pid`).
        unsafe {
            let _ = libc::kill(-pid, libc::SIGKILL);
            let _ = libc::kill(pid, libc::SIGKILL);
        }
        let mut st: libc::c_int = 0;
        loop {
            // SAFETY: Reaping our killed child process.
            let rc = unsafe { libc::waitpid(pid, &mut st, 0) };
            if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
    }

    pub(super) fn pidfd_open_cloexec(pid: libc::pid_t) -> io::Result<OwnedFd> {
        // SAFETY: `SYS_pidfd_open` opens a CLOEXEC process descriptor for `pid` on Linux >= 5.3.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0 as libc::c_uint) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is a newly created valid pidfd owned exclusively by this scope.
        Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
    }

    fn pidfd_send_signal(pidfd: &OwnedFd, sig: libc::c_int) -> io::Result<()> {
        // SAFETY: `pidfd` is a live process descriptor; null `siginfo` and zero flags are valid.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                pidfd.as_raw_fd(),
                sig,
                std::ptr::null::<libc::siginfo_t>(),
                0 as libc::c_uint,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn openat_readonly_cloexec(dir_fd: RawFd, rel: &CStr, directory: bool) -> io::Result<OwnedFd> {
        let flags =
            libc::O_RDONLY | libc::O_CLOEXEC | if directory { libc::O_DIRECTORY } else { 0 };
        // SAFETY: `dir_fd` is a live directory descriptor and `rel` is a valid NUL-terminated string.
        let fd = unsafe { libc::openat(dir_fd, rel.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is newly opened and owned exclusively here.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn read_proc_file_at(proc_dir_fd: RawFd, rel: &CStr) -> io::Result<String> {
        let owned = openat_readonly_cloexec(proc_dir_fd, rel, false)?;
        let mut file = fs::File::from(owned);
        let mut content = String::new();
        file.read_to_string(&mut content)?;
        Ok(content)
    }

    /// Outcome of verifying a newly started container PID before slot publication.
    #[derive(Debug)]
    pub(super) enum VerifiedContainerIdentity {
        /// Container PID 1 is alive and pinned via `pidfd` + `/proc/<pid>`.
        Live {
            pidfd: OwnedFd,
            proc_dir_fd: OwnedFd,
        },
        /// Short-lived container (e.g. `wait_for_exit` init command) already exited and its
        /// monitor child has been reaped with the decoded exit status.
        Exited(i32),
    }

    fn wait_for_exited_monitor(
        monitor_pid: libc::pid_t,
        monitor_pidfd: Option<&OwnedFd>,
        timeout: Duration,
    ) -> Option<i32> {
        let owned_pidfd;
        let active_pidfd = match monitor_pidfd {
            Some(fd) => Some(fd),
            None => {
                owned_pidfd = pidfd_open_cloexec(monitor_pid).ok();
                owned_pidfd.as_ref()
            }
        };
        let deadline = Instant::now() + timeout;
        loop {
            let mut st: libc::c_int = 0;
            // SAFETY: `monitor_pid` is our unreaped child process.
            let rc = unsafe { libc::waitpid(monitor_pid, &mut st, libc::WNOHANG) };
            if rc == monitor_pid {
                return Some(decode_wait_status(st));
            }
            if rc < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return None;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            if let Some(pidfd) = active_pidfd {
                match poll_fd_readable_until(pidfd.as_raw_fd(), deadline) {
                    FdPollOutcome::Ready => {
                        let mut st2: libc::c_int = 0;
                        // SAFETY: `monitor_pid` is our unreaped child process.
                        let rc2 = unsafe { libc::waitpid(monitor_pid, &mut st2, libc::WNOHANG) };
                        if rc2 == monitor_pid {
                            return Some(decode_wait_status(st2));
                        }
                        if rc2 < 0 {
                            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                                continue;
                            }
                            return None;
                        }
                        let rem = deadline.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            return None;
                        }
                        thread::sleep(Duration::from_millis(1).min(rem));
                    }
                    FdPollOutcome::TimedOut => {
                        let mut st2: libc::c_int = 0;
                        // SAFETY: Final non-blocking reap check at deadline.
                        let rc2 = unsafe { libc::waitpid(monitor_pid, &mut st2, libc::WNOHANG) };
                        return (rc2 == monitor_pid).then(|| decode_wait_status(st2));
                    }
                    FdPollOutcome::Error(_) => {
                        let rem = deadline.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            return None;
                        }
                        thread::sleep(Duration::from_millis(2).min(rem));
                    }
                }
            } else {
                thread::sleep(Duration::from_millis(2).min(remaining));
            }
        }
    }

    /// Capture a race-free process identity (`pidfd` + pinned `/proc/<pid>` directory fd) for
    /// container PID 1 while verifying it is still a live child of `monitor_pid`, or reap and
    /// return its exit code if a short-lived container exited before publication completed.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn capture_verified_container_identity(
        monitor_pid: libc::pid_t,
        container_pid: libc::pid_t,
    ) -> io::Result<VerifiedContainerIdentity> {
        capture_verified_container_identity_with_monitor_pidfd(monitor_pid, None, container_pid)
    }

    /// Close all file descriptors `>= min_fd` in a post-fork monitor process using strictly
    /// async-signal-safe syscalls so long-lived monitor processes (which never `execve`) do not
    /// retain inherited `pidfd`s, `/proc` directory handles, or vsock sockets across starts.
    ///
    /// # Safety
    /// Must only be called in a single-threaded post-fork child process after closing or duping
    /// any descriptors below `min_fd` that the child still needs.
    #[cfg(test)]
    pub(super) unsafe fn close_inherited_fds_from(min_fd: libc::c_uint) {
        // SAFETY: Delegates to `close_fork_fds_from` in a single-threaded fork child.
        unsafe {
            close_fork_fds_from(min_fd as libc::c_int);
        }
    }

    pub(super) fn capture_verified_container_identity_with_monitor_pidfd(
        monitor_pid: libc::pid_t,
        monitor_pidfd: Option<&OwnedFd>,
        container_pid: libc::pid_t,
    ) -> io::Result<VerifiedContainerIdentity> {
        let try_live = || -> io::Result<(OwnedFd, OwnedFd)> {
            let pidfd = pidfd_open_cloexec(container_pid)?;
            let proc_dir_fd =
                open_dir_nofollow_cloexec(&PathBuf::from(format!("/proc/{container_pid}")))?;
            let status = read_proc_file_at(proc_dir_fd.as_raw_fd(), c"status")?;
            if parse_proc_ppid(&status) != Some(monitor_pid) {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "container pid parent mismatch before publication",
                ));
            }
            pidfd_send_signal(&pidfd, 0)?;
            Ok((pidfd, proc_dir_fd))
        };

        let (pidfd, proc_dir_fd) = match try_live() {
            Ok(pair) => pair,
            Err(err) => {
                if let Some(code) =
                    wait_for_exited_monitor(monitor_pid, monitor_pidfd, Duration::from_secs(2))
                {
                    return Ok(VerifiedContainerIdentity::Exited(code));
                }
                return Err(err);
            }
        };

        let mut st: libc::c_int = 0;
        // SAFETY: `monitor_pid` is our unreaped child; `WNOHANG == 0` proves it is still alive
        // and has not reaped `container_pid`. If it already exited, return its exact exit status
        // directly since `waitpid` just reaped it.
        let waited = unsafe { libc::waitpid(monitor_pid, &mut st, libc::WNOHANG) };
        if waited == monitor_pid {
            return Ok(VerifiedContainerIdentity::Exited(decode_wait_status(st)));
        }
        if waited != 0 {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "container monitor wait failed during identity verification",
            ));
        }
        Ok(VerifiedContainerIdentity::Live { pidfd, proc_dir_fd })
    }

    pub(super) fn create_cloexec_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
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

    fn setup_cgroup_leaf(
        prefix: &str,
        id: &str,
        seq: u64,
        max_bytes: Option<u64>,
    ) -> io::Result<Option<(PathBuf, CString)>> {
        let Some((leaf, procs_path)) = super::setup_cgroup_leaf_under(
            Path::new("/sys/fs/cgroup"),
            prefix,
            id,
            seq,
            max_bytes,
        )?
        else {
            return Ok(None);
        };
        let procs = path_to_cstring(&procs_path)?;
        Ok(Some((leaf, procs)))
    }

    /// Create a parent container cgroup (`hack-ctr-<id>-<seq>`) that owns the aggregate
    /// `memory.max`, `memory.current`, `cgroup.freeze`, and container-wide `cgroup.kill`, plus
    /// a dedicated `init` child leaf so cgroup v2's no-internal-processes rule allows per-exec
    /// sibling child leaves (`exec-<seq>`) beneath the same container parent.
    fn setup_persistent_container_cgroup(
        id: &str,
        seq: u64,
        max_bytes: Option<u64>,
    ) -> io::Result<Option<(PathBuf, CString)>> {
        let Some((container_dir, procs_path)) = super::setup_persistent_container_cgroup_under(
            Path::new("/sys/fs/cgroup"),
            id,
            seq,
            max_bytes,
        )?
        else {
            return Ok(None);
        };
        let procs = path_to_cstring(&procs_path)?;
        Ok(Some((container_dir, procs)))
    }

    /// Create an isolated child leaf beneath a persistent container's parent cgroup so exec
    /// processes stay subject to the container's aggregate `memory.max`, `memory.current`, and
    /// `cgroup.freeze` while scoping exec timeout/error `cgroup.kill` strictly to that exec.
    fn setup_exec_child_cgroup_leaf(
        container_cgroup: &Path,
        exec_seq: u64,
    ) -> io::Result<(PathBuf, CString)> {
        let (leaf, procs_path) =
            super::setup_exec_child_cgroup_leaf_under(container_cgroup, exec_seq)?;
        let procs = path_to_cstring(&procs_path)?;
        Ok((leaf, procs))
    }

    /// Attach the post-fork child process to its assigned cgroup leaf or report `STAGE_CGROUP`
    /// and exit immediately so no workload ever executes outside its assigned cgroup.
    unsafe fn attach_self_to_cgroup(cg_procs: &CStr, err_w: libc::c_int) {
        if let Err(errno) = unsafe { write_self_to_cgroup_procs(cg_procs) } {
            unsafe { report_raw_errno_and_exit(err_w, STAGE_CGROUP, errno) };
        }
    }

    /// Pinned non-symlink rootfs mount targets opened relative to `merged_dir`.
    struct PinnedMergedRoot {
        #[allow(dead_code)]
        merged_dir: PathBuf,
        merged_cstr: CString,
        merged_dev: libc::dev_t,
        merged_ino: libc::ino_t,
        _merged_fd: OwnedFd,
        _dev_fd: OwnedFd,
        _proc_fd: OwnedFd,
    }

    impl PinnedMergedRoot {
        fn merged_fd(&self) -> RawFd {
            self._merged_fd.as_raw_fd()
        }
    }

    enum OverlayRwMode {
        /// Ephemeral one-shot container: mount a fresh tmpfs under `base_dir/rw`.
        EphemeralInsideBase,
        /// Persistent container fresh start: mount a fresh tmpfs at a standalone directory outside
        /// `base_dir` so it can optionally outlive `base_dir` across in-VM restart.
        FreshStandalone(PathBuf),
        /// Persistent container restart: reuse an already-mounted standalone tmpfs directory,
        /// keeping `upper/` intact and resetting `work/`.
        ReuseStandalone(PathBuf),
    }

    /// Check `/proc/self/mountinfo` raw bytes to detect whether `mount_path` already has an active
    /// mount attached (including same-device bind mounts) without failing on unrelated non-UTF-8
    /// mount paths elsewhere in the namespace.
    pub(super) fn mountinfo_contains_target_bytes(mountinfo: &[u8], mount_path: &Path) -> bool {
        use std::os::unix::ffi::OsStrExt as _;
        let target = mount_path.as_os_str().as_bytes();
        mountinfo.split(|&b| b == b'\n').any(|line| {
            // mountinfo fields: 0:mount_id 1:parent_id 2:major:minor 3:root 4:mount_point ...
            line.split(|&b| b == b' ')
                .nth(4)
                .is_some_and(|mp| unescape_mountinfo_path_bytes(mp) == target)
        })
    }

    fn unescape_mountinfo_path_bytes(raw: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(raw.len());
        let mut i = 0;
        while i < raw.len() {
            if raw[i] == b'\\'
                && i + 3 < raw.len()
                && raw[i + 1..i + 4].iter().all(|b| (b'0'..=b'7').contains(b))
            {
                let val =
                    ((raw[i + 1] - b'0') << 6) | ((raw[i + 2] - b'0') << 3) | (raw[i + 3] - b'0');
                out.push(val);
                i += 4;
            } else {
                out.push(raw[i]);
                i += 1;
            }
        }
        out
    }

    /// Create/open and strictly validate the private shared EROFS cache root and target subdir:
    /// - `root` must be a non-symlink directory owned by the current effective UID (`0` in PID 1)
    ///   with exact permissions `0o700`.
    /// - `child` must be a non-symlink directory under `root_fd` with the same owner, exact
    ///   permissions `0o700`, the same `st_dev` as `root` (rejecting cross-device pre-mounts),
    ///   and not already listed as a mountpoint in `mountinfo_path` (fail-closed on read error).
    pub(super) fn prepare_verified_shared_erofs_target(
        root: &Path,
        child_name: &str,
        mount_path: &Path,
        mountinfo_path: &Path,
    ) -> io::Result<OwnedFd> {
        let child_cstr =
            CString::new(child_name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let root_cstr = path_to_cstring(root)?;
        // SAFETY: `root_cstr` is a valid NUL-terminated path; mode 0o700 keeps the shared
        // lower mount root private to guest root.
        if unsafe { libc::mkdir(root_cstr.as_ptr(), 0o700) } != 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(err);
            }
        }
        let root_fd = open_dir_nofollow_cloexec(root)?;
        let mut root_st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `root_fd` is a valid open directory fd and `root_st` is writable.
        if unsafe { libc::fstat(root_fd.as_raw_fd(), &mut root_st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `geteuid(2)` is always safe to call.
        let expected_uid = unsafe { libc::geteuid() };
        if (root_st.st_mode & libc::S_IFMT) != libc::S_IFDIR
            || root_st.st_uid != expected_uid
            || (root_st.st_mode & 0o7777) != 0o700
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "shared erofs mount root has unexpected owner or permissions",
            ));
        }

        // SAFETY: `root_fd` is open and `child_cstr` is a valid single-component name.
        if unsafe { libc::mkdirat(root_fd.as_raw_fd(), child_cstr.as_ptr(), 0o700) } != 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(err);
            }
        }
        // SAFETY: `openat` with `O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC` rejects symlinks and files.
        let raw_child = unsafe {
            libc::openat(
                root_fd.as_raw_fd(),
                child_cstr.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw_child < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw_child` is a newly opened valid file descriptor.
        let child_fd = unsafe { OwnedFd::from_raw_fd(raw_child) };
        let mut child_st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `child_fd` is a live directory descriptor and `child_st` is writable.
        if unsafe { libc::fstat(child_fd.as_raw_fd(), &mut child_st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if (child_st.st_mode & libc::S_IFMT) != libc::S_IFDIR
            || child_st.st_uid != expected_uid
            || (child_st.st_mode & 0o7777) != 0o700
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "shared erofs mount target has unexpected owner or permissions",
            ));
        }
        if child_st.st_dev != root_st.st_dev {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "shared erofs mount target already has a mounted filesystem",
            ));
        }
        // Fail closed if `/proc/self/mountinfo` cannot be read so same-device bind mounts can
        // never bypass pre-mount detection.
        let mountinfo = fs::read(mountinfo_path)?;
        if mountinfo_contains_target_bytes(&mountinfo, mount_path) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "shared erofs mount target is already listed in mountinfo",
            ));
        }
        Ok(child_fd)
    }

    /// Linux kernel backend for boot-scoped read-only EROFS lower mounts under `/run/hack-erofs`.
    #[derive(Debug, Default)]
    pub(super) struct OsErofsMountBackend;

    impl ErofsMountBackend for OsErofsMountBackend {
        fn inspect_block_device(&self, dev_path: &str) -> io::Result<BlockDeviceIdentity> {
            let dev_cstr =
                CString::new(dev_path).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: `dev_cstr` is a valid NUL-terminated path and `st` is writable.
            // Uses `lstat` so symlinks are rejected fail-closed.
            if unsafe { libc::lstat(dev_cstr.as_ptr(), &mut st) } != 0 {
                return Err(io::Error::last_os_error());
            }
            if (st.st_mode & libc::S_IFMT) != libc::S_IFBLK {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "erofs lower path is not a block device",
                ));
            }
            Ok(BlockDeviceIdentity {
                dev: st.st_dev as u64,
                ino: st.st_ino as u64,
                rdev: st.st_rdev as u64,
            })
        }

        fn inspect_mount_dir(&self, mount_path: &Path) -> io::Result<MountDirIdentity> {
            let fd = open_dir_nofollow_cloexec(mount_path)?;
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: `fd` is a live directory descriptor and `st` is writable.
            if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(MountDirIdentity {
                dev: st.st_dev as u64,
                ino: st.st_ino as u64,
            })
        }

        fn mount_readonly(&self, dev_path: &str, mount_path: &Path) -> io::Result<()> {
            let root = mount_path
                .parent()
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
            let child_name = mount_path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;

            let child_dir_fd = prepare_verified_shared_erofs_target(
                root,
                child_name,
                mount_path,
                Path::new("/proc/self/mountinfo"),
            )?;

            let dev_cstr =
                CString::new(dev_path).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            // Mount via `/proc/self/fd/<child_dir_fd>` so `mount(2)` binds directly to the
            // verified directory descriptor without re-walking `mount_path`.
            let proc_target_cstr =
                CString::new(format!("/proc/self/fd/{}", child_dir_fd.as_raw_fd()))
                    .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            // SAFETY: All CString pointers are valid NUL-terminated strings and `child_dir_fd`
            // remains open for the full duration of `mount(2)`.
            let rc = unsafe {
                libc::mount(
                    dev_cstr.as_ptr(),
                    proc_target_cstr.as_ptr(),
                    c"erofs".as_ptr(),
                    libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV,
                    std::ptr::null(),
                )
            };
            drop(child_dir_fd);
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        fn unmount_failed(&self, mount_path: &Path) -> io::Result<()> {
            let target_cstr = path_to_cstring(mount_path)?;
            // SAFETY: `target_cstr` is a valid NUL-terminated mountpoint path.
            if unsafe { libc::umount2(target_cstr.as_ptr(), libc::MNT_DETACH) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }

    /// Mount the per-container tmpfs writable layer and OverlayFS merged rootfs under `base_dir`
    /// over already-verified immutable `lower_dirs`, enforcing `MS_NOSUID | MS_NODEV` on all
    /// rootfs mounts and pinning `merged`, `merged/dev`, and `merged/proc` without following
    /// image-controlled symlinks.
    fn mount_overlay_with_lowers(
        base_dir: &Path,
        lower_dirs: &[PathBuf],
        rw_mode: OverlayRwMode,
        guard: &mut ContainerCleanupGuard<'_>,
    ) -> io::Result<(PinnedMergedRoot, u64)> {
        if lower_dirs.is_empty() {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }

        // Prepare in-memory tmpfs writable layer and mount OverlayFS merged rootfs with
        // MS_NOSUID | MS_NODEV.
        let overlay_start = Instant::now();
        let (upper_dir, work_dir) = match rw_mode {
            OverlayRwMode::EphemeralInsideBase => {
                let rw_dir = base_dir.join("rw");
                fs::create_dir_all(&rw_dir)?;
                let rw_cstr = path_to_cstring(&rw_dir)?;
                // SAFETY: Static C strings and valid `rw_cstr` for `mount(2)`.
                let rw_rc = unsafe {
                    libc::mount(
                        c"tmpfs".as_ptr(),
                        rw_cstr.as_ptr(),
                        c"tmpfs".as_ptr(),
                        libc::MS_NOSUID | libc::MS_NODEV,
                        c"mode=0755".as_ptr().cast(),
                    )
                };
                if rw_rc != 0 {
                    return Err(io::Error::last_os_error());
                }
                guard.push_mount(rw_cstr);
                super::prepare_overlay_rw_dirs(&rw_dir, false)?
            }
            OverlayRwMode::FreshStandalone(rw_dir) => {
                fs::create_dir_all(&rw_dir)?;
                guard.set_owned_rw_dir(rw_dir.clone());
                let rw_cstr = path_to_cstring(&rw_dir)?;
                // SAFETY: Static C strings and valid `rw_cstr` for `mount(2)`.
                let rw_rc = unsafe {
                    libc::mount(
                        c"tmpfs".as_ptr(),
                        rw_cstr.as_ptr(),
                        c"tmpfs".as_ptr(),
                        libc::MS_NOSUID | libc::MS_NODEV,
                        c"mode=0755".as_ptr().cast(),
                    )
                };
                if rw_rc != 0 {
                    return Err(io::Error::last_os_error());
                }
                super::prepare_overlay_rw_dirs(&rw_dir, false)?
            }
            OverlayRwMode::ReuseStandalone(rw_dir) => {
                super::prepare_overlay_rw_dirs(&rw_dir, true)?
            }
        };

        let merged_dir = base_dir.join("merged");
        fs::create_dir_all(&merged_dir)?;

        let lower_spec: Vec<String> = lower_dirs
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let overlay_opts = format!(
            "lowerdir={},upperdir={},workdir={}",
            lower_spec.join(":"),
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
                libc::MS_NOSUID | libc::MS_NODEV,
                overlay_opts_cstr.as_ptr().cast(),
            )
        };
        if ov_rc != 0 {
            return Err(io::Error::last_os_error());
        }
        guard.push_mount(merged_cstr.clone());

        // Pin `merged`, `merged/dev`, and `merged/proc` relative to the trusted root descriptor
        // with `O_NOFOLLOW | O_DIRECTORY` so image symlinks cannot redirect privileged mounts.
        let merged_fd = open_dir_nofollow_cloexec(&merged_dir)?;
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `merged_fd` is a valid open directory fd and `st` is writable.
        if unsafe { libc::fstat(merged_fd.as_raw_fd(), &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let dev_fd = ensure_pinned_subdir(merged_fd.as_raw_fd(), c"dev")?;
        let proc_fd = ensure_pinned_subdir(merged_fd.as_raw_fd(), c"proc")?;
        let overlay_mount_us = overlay_start
            .elapsed()
            .as_micros()
            .min(u128::from(u64::MAX)) as u64;

        Ok((
            PinnedMergedRoot {
                merged_dir,
                merged_cstr,
                merged_dev: st.st_dev,
                merged_ino: st.st_ino,
                _merged_fd: merged_fd,
                _dev_fd: dev_fd,
                _proc_fd: proc_fd,
            },
            overlay_mount_us,
        ))
    }

    /// Re-open `merged_cstr` inside the child's newly unshared mount namespace and verify its
    /// `(st_dev, st_ino)` matches the parent-pinned overlay root. Descriptors inherited across
    /// `unshare(CLONE_NEWNS)` still reference `vfsmount` objects in the parent mount namespace,
    /// which Linux `mount(2)` rejects with `EINVAL`.
    ///
    /// # Safety
    /// Must be called only in a single-threaded post-fork child after `unshare(CLONE_NEWNS)`.
    unsafe fn reopen_pinned_merged_in_child_ns(
        merged_cstr: &CStr,
        expected_dev: libc::dev_t,
        expected_ino: libc::ino_t,
        err_w: libc::c_int,
    ) -> RawFd {
        // SAFETY: Post-fork single-threaded child invoking async-signal-safe syscalls.
        unsafe {
            let fd = libc::open(
                merged_cstr.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            );
            if fd < 0 {
                report_err_and_exit(err_w, STAGE_CHDIR_ROOT);
            }
            let mut st: libc::stat = std::mem::zeroed();
            if libc::fstat(fd, &mut st) != 0 {
                let saved = io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(libc::EIO);
                let _ = libc::close(fd);
                report_raw_errno_and_exit(err_w, STAGE_CHDIR_ROOT, saved);
            }
            if st.st_dev != expected_dev || st.st_ino != expected_ino {
                let _ = libc::close(fd);
                report_raw_errno_and_exit(err_w, STAGE_CHDIR_ROOT, libc::EXDEV);
            }
            fd
        }
    }

    /// Mount the narrow `/dev` tmpfs onto a pinned non-symlink `dev` directory inside the child
    /// mount namespace and populate standard device nodes strictly via `*at` syscalls.
    ///
    /// # Safety
    /// Must be called only in a single-threaded post-fork child after unsharing the mount namespace
    /// and reopening `child_merged_fd` in that namespace.
    unsafe fn mount_and_populate_pinned_dev(child_merged_fd: RawFd, err_w: libc::c_int) {
        // SAFETY: Caller guarantees post-fork single-threaded child context and valid descriptors.
        unsafe {
            let dev_fd = libc::openat(
                child_merged_fd,
                c"dev".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            );
            if dev_fd < 0 {
                report_err_and_exit(err_w, STAGE_DEV_MOUNT);
            }
            if libc::fchdir(dev_fd) != 0 {
                let saved = io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(libc::EIO);
                let _ = libc::close(dev_fd);
                report_raw_errno_and_exit(err_w, STAGE_DEV_MOUNT, saved);
            }
            let mount_rc = libc::mount(
                c"tmpfs".as_ptr(),
                c".".as_ptr(),
                c"tmpfs".as_ptr(),
                libc::MS_NOSUID | libc::MS_NOEXEC,
                c"mode=0755,size=65536".as_ptr().cast(),
            );
            let mount_errno = io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO);
            let _ = libc::close(dev_fd);
            if mount_rc != 0 {
                report_raw_errno_and_exit(err_w, STAGE_DEV_MOUNT, mount_errno);
            }

            let mounted_dev_fd = libc::openat(
                child_merged_fd,
                c"dev".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            );
            if mounted_dev_fd < 0 {
                report_err_and_exit(err_w, STAGE_DEV_MOUNT);
            }

            let prev_umask = libc::umask(0);
            let char_mode = (libc::S_IFCHR | 0o666) as libc::mode_t;
            let ok = libc::mknodat(
                mounted_dev_fd,
                c"null".as_ptr(),
                char_mode,
                linux_makedev(1, 3),
            ) == 0
                && libc::mknodat(
                    mounted_dev_fd,
                    c"zero".as_ptr(),
                    char_mode,
                    linux_makedev(1, 5),
                ) == 0
                && libc::mknodat(
                    mounted_dev_fd,
                    c"full".as_ptr(),
                    char_mode,
                    linux_makedev(1, 7),
                ) == 0
                && libc::mknodat(
                    mounted_dev_fd,
                    c"random".as_ptr(),
                    char_mode,
                    linux_makedev(1, 8),
                ) == 0
                && libc::mknodat(
                    mounted_dev_fd,
                    c"urandom".as_ptr(),
                    char_mode,
                    linux_makedev(1, 9),
                ) == 0
                && libc::symlinkat(c"/proc/self/fd".as_ptr(), mounted_dev_fd, c"fd".as_ptr()) == 0
                && libc::symlinkat(
                    c"/proc/self/fd/0".as_ptr(),
                    mounted_dev_fd,
                    c"stdin".as_ptr(),
                ) == 0
                && libc::symlinkat(
                    c"/proc/self/fd/1".as_ptr(),
                    mounted_dev_fd,
                    c"stdout".as_ptr(),
                ) == 0
                && libc::symlinkat(
                    c"/proc/self/fd/2".as_ptr(),
                    mounted_dev_fd,
                    c"stderr".as_ptr(),
                ) == 0;
            let saved_errno = io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO);
            let _ = libc::umask(prev_umask);
            let _ = libc::close(mounted_dev_fd);
            if !ok {
                report_raw_errno_and_exit(err_w, STAGE_DEV_MOUNT, saved_errno);
            }
        }
    }

    /// Mount `/proc` inside the chroot strictly onto a pinned non-symlink directory descriptor.
    ///
    /// # Safety
    /// Must be called only in a single-threaded post-fork child immediately after `chroot(".")`.
    unsafe fn mount_pinned_proc_in_chroot(err_w: libc::c_int) {
        // SAFETY: Caller guarantees post-fork single-threaded child context at chroot `/`.
        unsafe {
            let proc_fd = libc::openat(
                libc::AT_FDCWD,
                c"proc".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            );
            if proc_fd < 0 {
                report_err_and_exit(err_w, STAGE_MOUNT_PROC);
            }
            if libc::fchdir(proc_fd) != 0 {
                let saved = io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(libc::EIO);
                let _ = libc::close(proc_fd);
                report_raw_errno_and_exit(err_w, STAGE_MOUNT_PROC, saved);
            }
            let rc = libc::mount(
                c"proc".as_ptr(),
                c".".as_ptr(),
                c"proc".as_ptr(),
                libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
                std::ptr::null(),
            );
            let saved = io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO);
            let _ = libc::close(proc_fd);
            if rc != 0 {
                report_raw_errno_and_exit(err_w, STAGE_MOUNT_PROC, saved);
            }
            if libc::chdir(c"/".as_ptr()) != 0 {
                report_err_and_exit(err_w, STAGE_CHDIR_ROOT);
            }
        }
    }

    /// Open an `O_CLOEXEC` pidfd referencing the current (monitor) process before forking a
    /// `CLONE_NEWPID` child. Inside the child PID namespace `getppid()` returns `0`, so polling
    /// this inherited pidfd is the race-free way to detect monitor exit across the credential-drop
    /// window where Linux clears `PR_SET_PDEATHSIG`. Fails closed on any `pidfd_open(2)` error
    /// (including `ENOSYS`) so container execution never proceeds without verifiable parent liveness.
    pub(super) unsafe fn open_self_pidfd_for_child(err_w: libc::c_int) -> libc::c_int {
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, libc::getpid(), 0) } as libc::c_int;
        if fd >= 0 {
            return fd;
        }
        let errno = io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::ENOSYS);
        unsafe { report_raw_errno_and_exit(err_w, STAGE_FORK2, errno) }
    }

    /// Re-arm `PR_SET_PDEATHSIG = SIGKILL` and verify the parent monitor is still alive.
    ///
    /// Inside `CLONE_NEWPID`, `getppid()` is `0` because the monitor lives in the parent PID
    /// namespace; polling the inherited `monitor_pidfd` (`POLLIN` becomes set immediately upon
    /// monitor exit, even before reaping) closes the window after credential changes clear
    /// `pdeath_signal`. Fails closed if `monitor_pidfd` is absent while `orig_ppid == 0`.
    pub(super) unsafe fn rearm_pdeathsig_and_verify_parent(
        monitor_pidfd: Option<libc::c_int>,
        orig_ppid: libc::pid_t,
        err_w: libc::c_int,
        stage: u8,
    ) {
        unsafe {
            if libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGKILL as libc::c_ulong,
                0,
                0,
                0,
            ) != 0
            {
                report_err_and_exit(err_w, stage);
            }
            if let Some(pfd) = monitor_pidfd {
                loop {
                    let mut pollfd = libc::pollfd {
                        fd: pfd,
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let rc = libc::poll(&mut pollfd, 1, 0);
                    if rc == 0 {
                        break;
                    }
                    if rc < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    // `rc > 0` means the monitor pidfd is readable (monitor already exited);
                    // any non-EINTR poll error means monitor liveness cannot be proven.
                    libc::_exit(137);
                }
            } else if orig_ppid == 0 {
                // Inside a child PID namespace (`getppid() == 0`) without a monitor pidfd,
                // parent liveness cannot be verified across credential drops: fail closed.
                report_raw_errno_and_exit(err_w, stage, libc::ENOSYS);
            } else if libc::getppid() != orig_ppid {
                libc::_exit(137);
            }
        }
    }

    /// Enforce [`WorkloadPrivilegePolicy`] immediately before `execve`: drop all bounding,
    /// ambient, effective, permitted, and inheritable capabilities, clear supplementary groups,
    /// transition real/effective/saved GID+UID to unprivileged IDs, and set `PR_SET_NO_NEW_PRIVS`.
    ///
    /// # Safety
    /// Must be called only in a single-threaded post-fork child immediately before `execve`.
    pub(super) unsafe fn apply_workload_privileges(
        policy: WorkloadPrivilegePolicy,
        monitor_pidfd: Option<libc::c_int>,
        err_w: libc::c_int,
    ) {
        if !policy.is_fully_unprivileged() {
            // SAFETY: Valid error pipe fd in post-fork child.
            unsafe { report_raw_errno_and_exit(err_w, STAGE_PRIVILEGES, libc::EINVAL) };
        }
        // SAFETY: Async-signal-safe Linux syscalls only in post-fork child.
        unsafe {
            let orig_ppid = libc::getppid();
            // 1. Drop every bounding capability while we still hold CAP_SETPCAP.
            for cap in 0..=63 as libc::c_ulong {
                if libc::prctl(libc::PR_CAPBSET_DROP, cap, 0, 0, 0) != 0 {
                    let errno = io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or(libc::EINVAL);
                    if errno == libc::EINVAL {
                        break;
                    }
                    report_raw_errno_and_exit(err_w, STAGE_PRIVILEGES, errno);
                }
            }

            // 2. Ensure capabilities are not kept across UID transition.
            if libc::prctl(libc::PR_SET_KEEPCAPS, 0, 0, 0, 0) != 0 {
                report_err_and_exit(err_w, STAGE_PRIVILEGES);
            }

            // 3. Clear supplementary groups and drop GID then UID.
            if libc::setgroups(0, std::ptr::null()) != 0 {
                report_err_and_exit(err_w, STAGE_PRIVILEGES);
            }
            if libc::setresgid(policy.gid, policy.gid, policy.gid) != 0 {
                report_err_and_exit(err_w, STAGE_PRIVILEGES);
            }
            if libc::setresuid(policy.uid, policy.uid, policy.uid) != 0 {
                report_err_and_exit(err_w, STAGE_PRIVILEGES);
            }
            // Verify real, effective, and saved UID/GID actually transitioned to the requested
            // non-root, non-sentinel credentials.
            let (mut rgid, mut egid, mut sgid) =
                (0 as libc::gid_t, 0 as libc::gid_t, 0 as libc::gid_t);
            let (mut ruid, mut euid, mut suid) =
                (0 as libc::uid_t, 0 as libc::uid_t, 0 as libc::uid_t);
            if libc::getresgid(&mut rgid, &mut egid, &mut sgid) != 0
                || libc::getresuid(&mut ruid, &mut euid, &mut suid) != 0
            {
                report_err_and_exit(err_w, STAGE_PRIVILEGES);
            }
            if rgid != policy.gid
                || egid != policy.gid
                || sgid != policy.gid
                || ruid != policy.uid
                || euid != policy.uid
                || suid != policy.uid
                || ruid == 0
                || euid == 0
                || suid == 0
                || rgid == 0
                || egid == 0
                || sgid == 0
            {
                report_raw_errno_and_exit(err_w, STAGE_PRIVILEGES, libc::EPERM);
            }

            // 4. Clear ambient, effective, permitted, and inheritable capabilities explicitly.
            let amb_rc = libc::prctl(
                libc::PR_CAP_AMBIENT,
                libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong,
                0,
                0,
                0,
            );
            if amb_rc != 0 {
                let errno = io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(libc::EINVAL);
                if errno != libc::EINVAL {
                    report_raw_errno_and_exit(err_w, STAGE_PRIVILEGES, errno);
                }
            }
            let hdr = CapUserHeader {
                version: LINUX_CAPABILITY_VERSION_3,
                pid: 0,
            };
            let data = [
                CapUserData {
                    effective: 0,
                    permitted: 0,
                    inheritable: 0,
                },
                CapUserData {
                    effective: 0,
                    permitted: 0,
                    inheritable: 0,
                },
            ];
            if libc::syscall(libc::SYS_capset, &hdr, data.as_ptr()) != 0 {
                report_err_and_exit(err_w, STAGE_PRIVILEGES);
            }

            // 5. Block privilege regain across execve (setuid/setgid/file capabilities).
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                report_err_and_exit(err_w, STAGE_PRIVILEGES);
            }

            // 6. Re-arm parent-death termination after credential changes (`setresgid`/`setresuid`
            //    cause Linux to clear `pdeath_signal` when effective credentials transition) and
            //    verify the monitor did not exit during the transition window.
            rearm_pdeathsig_and_verify_parent(monitor_pidfd, orig_ppid, err_w, STAGE_PRIVILEGES);
        }
    }

    /// Drop to the workload's credentials, then enter its working directory with them.
    ///
    /// As guest root, `chdir` would also accept a directory that the workload's user cannot
    /// reach, and give the workload access to whatever is readable below it. Until this call
    /// the current directory is the container's root.
    ///
    /// # Safety
    /// Same requirements as [`apply_workload_privileges`], after `chroot` and `chdir("/")`.
    pub(super) unsafe fn enter_workload(
        policy: WorkloadPrivilegePolicy,
        monitor_pidfd: Option<libc::c_int>,
        workdir: &CStr,
        err_w: libc::c_int,
    ) {
        // SAFETY: Async-signal-safe syscalls on pre-allocated data in a post-fork child.
        unsafe {
            apply_workload_privileges(policy, monitor_pidfd, err_w);
            if libc::chdir(workdir.as_ptr()) != 0 {
                report_err_and_exit(err_w, STAGE_WORKDIR);
            }
        }
    }

    /// Async-signal-safe helper invoked only inside a post-fork child before exit.
    unsafe fn report_raw_errno_and_exit(err_w: libc::c_int, stage: u8, errno: i32) -> ! {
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

    /// Async-signal-safe helper invoked only inside a post-fork child before exit.
    unsafe fn report_err_and_exit(err_w: libc::c_int, stage: u8) -> ! {
        let errno = io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO);
        // SAFETY: Delegates to `report_raw_errno_and_exit` in post-fork child.
        unsafe { report_raw_errno_and_exit(err_w, stage, errno) }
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
            STAGE_PRIVILEGES => "privileges",
            STAGE_CGROUP => "cgroup",
            STAGE_INIT_SETUP => "init(pid1)",
            STAGE_BIND_MOUNT => "mount(bind)",
            _ => "setup",
        }
    }

    /// Exit code and message for a workload that never started. The message names only the
    /// stage and the system error, because the command, its path and its environment are
    /// private.
    fn launch_failure(stage: u8, errno: i32) -> (i32, String) {
        let exit_code = match (stage, errno) {
            (STAGE_EXEC, libc::ENOENT) => 127,
            (STAGE_EXEC, libc::EACCES) => 126,
            _ => 125,
        };
        let message = format!(
            "container {} failed: {}\n",
            stage_name(stage),
            io::Error::from_raw_os_error(errno)
        );
        (exit_code, message)
    }

    /// Execute the workload as container PID 2 while container PID 1 acts as a minimal signal
    /// forwarder and orphan zombie reaper (`CAP_CONTAINER_INIT`).
    ///
    /// # Safety
    /// Must be called only in the single-threaded post-fork container PID 1 process immediately
    /// after namespace/chroot/workdir/stdio/privilege setup, with `err_w_fd` open (`O_CLOEXEC`)
    /// and all pre-allocated C pointers valid until `execve`/`_exit`.
    pub(super) unsafe fn run_container_pid1_init(
        err_w_fd: libc::c_int,
        monitor_pidfd: Option<libc::c_int>,
        exec_candidates: &[CString],
        argv_ptrs: &[*const libc::c_char],
        env_ptrs: &[*const libc::c_char],
    ) -> ! {
        unsafe {
            // Ensure PID 1 dies immediately if its monitor parent dies, closing any window across
            // credential transitions (including inside `CLONE_NEWPID` where `getppid()` is 0).
            let orig_ppid = libc::getppid();
            rearm_pdeathsig_and_verify_parent(monitor_pidfd, orig_ppid, err_w_fd, STAGE_INIT_SETUP);
            if let Some(pfd) = monitor_pidfd {
                let _ = libc::close(pfd);
            }

            let mut mask: libc::sigset_t = std::mem::zeroed();
            if libc::sigemptyset(&mut mask) != 0 {
                report_err_and_exit(err_w_fd, STAGE_INIT_SETUP);
            }
            if libc::sigaddset(&mut mask, libc::SIGCHLD) != 0 {
                report_err_and_exit(err_w_fd, STAGE_INIT_SETUP);
            }
            for &sig in &PID1_FORWARDED_SIGNALS {
                if libc::sigaddset(&mut mask, sig) != 0 {
                    report_err_and_exit(err_w_fd, STAGE_INIT_SETUP);
                }
            }

            // Block first so no signal can invoke `pid1_noop_signal_handler` asynchronously, then
            // install the non-`SIG_DFL` disposition so `SIGNAL_UNKILLABLE` PID 1 accepts delivery
            // into `signalfd(2)`.
            let mut old_mask: libc::sigset_t = std::mem::zeroed();
            if libc::sigprocmask(libc::SIG_BLOCK, &mask, &mut old_mask) != 0 {
                report_err_and_exit(err_w_fd, STAGE_INIT_SETUP);
            }

            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = pid1_noop_signal_handler as *const () as libc::sighandler_t;
            let _ = libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_flags = 0;
            if libc::sigaction(libc::SIGCHLD, &sa, std::ptr::null_mut()) != 0 {
                report_err_and_exit(err_w_fd, STAGE_INIT_SETUP);
            }
            for &sig in &PID1_FORWARDED_SIGNALS {
                if libc::sigaction(sig, &sa, std::ptr::null_mut()) != 0 {
                    report_err_and_exit(err_w_fd, STAGE_INIT_SETUP);
                }
            }

            let mut sfd = libc::signalfd(-1, &mask, libc::SFD_CLOEXEC);
            if sfd < 0 {
                report_err_and_exit(err_w_fd, STAGE_INIT_SETUP);
            }

            let init_pid = libc::getpid();
            let wpid = libc::fork();
            if wpid < 0 {
                let saved_errno = io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(libc::EIO);
                let _ = libc::close(sfd);
                report_raw_errno_and_exit(err_w_fd, STAGE_INIT_SETUP, saved_errno);
            }

            if wpid == 0 {
                // Workload child (container PID 2): restore default signal handlers and original
                // signal mask before `execve`, keeping `err_w_fd` (`O_CLOEXEC`) so parent sees EOF
                // strictly when `execve` succeeds or receives `STAGE_EXEC` on failure.
                let _ = libc::close(sfd);
                let _ = libc::setpgid(0, 0);
                let _ = libc::prctl(
                    libc::PR_SET_PDEATHSIG,
                    libc::SIGKILL as libc::c_ulong,
                    0,
                    0,
                    0,
                );
                if libc::getppid() != init_pid {
                    libc::_exit(137);
                }
                let _ = libc::signal(libc::SIGCHLD, libc::SIG_DFL);
                for &sig in &PID1_FORWARDED_SIGNALS {
                    let _ = libc::signal(sig, libc::SIG_DFL);
                }
                if libc::sigprocmask(libc::SIG_SETMASK, &old_mask, std::ptr::null_mut()) != 0 {
                    report_err_and_exit(err_w_fd, STAGE_INIT_SETUP);
                }
                exec_container_candidates(exec_candidates, argv_ptrs, env_ptrs, err_w_fd);
            }

            // Container PID 1: close `err_w_fd` immediately so parent observes EOF once PID 2
            // completes `execve`, then close all unrelated inherited descriptors so PID 1 never
            // pins sibling startup pipes or mount descriptors.
            let _ = libc::close(err_w_fd);
            if sfd != 0 && libc::dup2(sfd, 0) == 0 {
                let _ = libc::close(sfd);
                sfd = 0;
            }
            if sfd == 0 {
                close_fork_fds_from(1);
            } else {
                for fd in 0..sfd {
                    let _ = libc::close(fd);
                }
                close_fork_fds_from(sfd + 1);
            }

            loop {
                loop {
                    let mut status: libc::c_int = 0;
                    let reaped = libc::waitpid(-1, &mut status, libc::WNOHANG);
                    if reaped == wpid {
                        let _ = libc::close(sfd);
                        libc::_exit(decode_wait_status(status));
                    }
                    if reaped > 0 {
                        continue;
                    }
                    if reaped == 0 {
                        break;
                    }
                    let errno = io::Error::last_os_error().raw_os_error();
                    if errno == Some(libc::EINTR) {
                        continue;
                    }
                    if errno == Some(libc::ECHILD) {
                        let _ = libc::close(sfd);
                        libc::_exit(1);
                    }
                    break;
                }

                let mut info: libc::signalfd_siginfo = std::mem::zeroed();
                let n = libc::read(
                    sfd,
                    (&mut info as *mut libc::signalfd_siginfo).cast(),
                    std::mem::size_of::<libc::signalfd_siginfo>(),
                );
                if n == std::mem::size_of::<libc::signalfd_siginfo>() as isize {
                    let sig = info.ssi_signo as libc::c_int;
                    if sig != libc::SIGCHLD && sig > 0 {
                        let _ = libc::kill(wpid, sig);
                    }
                    continue;
                }
                if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }

                // Unrecoverable `signalfd` read failure: fall back to blocking `waitpid` until
                // the workload child exits.
                let _ = libc::close(sfd);
                loop {
                    let mut status: libc::c_int = 0;
                    let reaped = libc::waitpid(-1, &mut status, 0);
                    if reaped == wpid {
                        libc::_exit(decode_wait_status(status));
                    }
                    if reaped < 0 {
                        let errno = io::Error::last_os_error().raw_os_error();
                        if errno == Some(libc::EINTR) {
                            continue;
                        }
                        libc::_exit(1);
                    }
                }
            }
        }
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

    /// RAII guard removing an exec-scoped cgroup leaf directory once the exec exits.
    struct ExecCgroupGuard {
        dir: Option<PathBuf>,
    }

    impl ExecCgroupGuard {
        fn new(dir: Option<PathBuf>) -> Self {
            Self { dir }
        }

        fn as_deref(&self) -> Option<&Path> {
            self.dir.as_deref()
        }
    }

    impl Drop for ExecCgroupGuard {
        fn drop(&mut self) {
            if let Some(cg) = self.dir.take() {
                for _ in 0..20 {
                    match fs::remove_dir(&cg) {
                        Ok(()) => break,
                        Err(err) if err.kind() == io::ErrorKind::NotFound => break,
                        Err(_) => thread::sleep(Duration::from_millis(5)),
                    }
                }
            }
        }
    }

    pub(super) struct ChildPipes {
        pub(super) stdout_r: OwnedFd,
        pub(super) stderr_r: OwnedFd,
        pub(super) err_r: OwnedFd,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum PeerFdState {
        Active,
        BufferedUnreadData,
        Disconnected,
    }

    fn check_peer_fd_state(peer_fd: libc::c_int, revents: libc::c_short) -> PeerFdState {
        if (revents & (libc::POLLHUP | libc::POLLRDHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
            return PeerFdState::Disconnected;
        }
        if (revents & libc::POLLIN) != 0 {
            let mut byte: u8 = 0;
            // SAFETY: `peer_fd` is a borrowed live socket fd for the current request; peeking
            // 1 byte with `MSG_PEEK | MSG_DONTWAIT` never consumes buffered protocol bytes.
            let rc = unsafe {
                libc::recv(
                    peer_fd,
                    (&mut byte as *mut u8).cast(),
                    1,
                    libc::MSG_PEEK | libc::MSG_DONTWAIT,
                )
            };
            if rc == 0 {
                return PeerFdState::Disconnected;
            }
            if rc > 0 {
                return PeerFdState::BufferedUnreadData;
            }
            let err = io::Error::last_os_error();
            if !matches!(
                err.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            ) {
                return PeerFdState::Disconnected;
            }
        }
        PeerFdState::Active
    }

    fn poll_peer_fd_state(peer_fd: libc::c_int, check_pollin: bool) -> PeerFdState {
        let mut pfd = libc::pollfd {
            fd: peer_fd,
            events: if check_pollin {
                libc::POLLIN | libc::POLLRDHUP
            } else {
                libc::POLLRDHUP
            },
            revents: 0,
        };
        // SAFETY: zero-timeout poll on the caller's live peer socket fd.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        if rc > 0 {
            check_peer_fd_state(peer_fd, pfd.revents)
        } else {
            PeerFdState::Active
        }
    }

    fn peer_fd_already_disconnected(peer_fd: libc::c_int) -> bool {
        poll_peer_fd_state(peer_fd, true) == PeerFdState::Disconnected
    }

    pub(super) struct ChildCollectOptions<'a> {
        /// Cleanup cgroup exclusively owned by this single run or exec (NEVER a shared persistent
        /// container cgroup).
        pub(super) cgroup_dir: Option<&'a Path>,
        /// Optional shutdown cancellation flag; when set, the collector kills and reaps the child
        /// tree immediately instead of waiting for `timeout_ms`.
        pub(super) cancel: Option<&'a AtomicBool>,
        /// Optional borrowed peer control socket fd; when the host closes or shuts down the
        /// connection mid-probe, the collector kills and reaps the probe process group promptly.
        pub(super) cancel_peer_fd: Option<libc::c_int>,
        pub(super) exec_start: Instant,
        pub(super) timeout_ms: u32,
        pub(super) max_output_bytes: u32,
    }

    #[derive(Debug)]
    pub(super) struct ChildCollectResult {
        pub(super) exit_code: i32,
        pub(super) timed_out: bool,
        pub(super) stdout: Vec<u8>,
        pub(super) stderr: Vec<u8>,
        pub(super) exec_us: u64,
    }

    pub(super) fn collect_child_io_and_wait(
        child_pid: libc::pid_t,
        pipes: ChildPipes,
        opts: ChildCollectOptions<'_>,
    ) -> io::Result<ChildCollectResult> {
        let mut child_guard =
            ChildReapGuard::new(child_pid, opts.cgroup_dir.map(Path::to_path_buf));
        let ChildPipes {
            stdout_r,
            stderr_r,
            err_r,
        } = pipes;
        let out_r_fd = stdout_r.as_raw_fd();
        let err_stream_r_fd = stderr_r.as_raw_fd();
        let err_pipe_r_fd = err_r.as_raw_fd();
        set_nonblocking(out_r_fd)?;
        set_nonblocking(err_stream_r_fd)?;
        set_nonblocking(err_pipe_r_fd)?;

        let stream_cap = (opts.max_output_bytes as usize).min(MAX_COMBINED_OUTPUT_BYTES);
        let mut stdout_buf = Vec::new();
        let mut stderr_buf = Vec::new();
        let mut err_buf = Vec::new();
        let mut out_closed = false;
        let mut err_stream_closed = false;
        let mut err_pipe_closed = false;

        let deadline = opts.exec_start + Duration::from_millis(u64::from(opts.timeout_ms));
        let mut child_exited = false;
        let mut timed_out = false;
        let mut cancelled_by_shutdown = false;
        let mut cancelled_by_peer = false;
        let mut force_kill_group = false;
        let mut peer_pollin_armed = opts.cancel_peer_fd.is_some();

        if let Some(peer_fd) = opts.cancel_peer_fd {
            match poll_peer_fd_state(peer_fd, true) {
                PeerFdState::Disconnected => {
                    cancelled_by_peer = true;
                    force_kill_group = true;
                }
                PeerFdState::BufferedUnreadData => {
                    peer_pollin_armed = false;
                }
                PeerFdState::Active => {}
            }
        }

        while !cancelled_by_peer {
            drain_fd_bounded(
                out_r_fd,
                &mut stdout_buf,
                stream_cap,
                MAX_DRAIN_BYTES_PER_PASS,
                &mut out_closed,
            );
            drain_fd_bounded(
                err_stream_r_fd,
                &mut stderr_buf,
                stream_cap,
                MAX_DRAIN_BYTES_PER_PASS,
                &mut err_stream_closed,
            );
            drain_fd_bounded(err_pipe_r_fd, &mut err_buf, 8, 64, &mut err_pipe_closed);

            // Detect child exit WITHOUT reaping (`WNOWAIT`) so `child_pid` and its process group
            // `-child_pid` remain exclusively owned and cannot be recycled before final cleanup.
            if !child_exited && child_exited_without_reap(child_pid) {
                child_exited = true;
            }

            if child_exited && out_closed && err_stream_closed && err_pipe_closed {
                break;
            }

            if opts.cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                cancelled_by_shutdown = true;
                force_kill_group = true;
                break;
            }

            let now = Instant::now();
            if now >= deadline {
                if !child_exited {
                    timed_out = true;
                }
                force_kill_group = true;
                break;
            }

            let remaining_ms = deadline
                .saturating_duration_since(now)
                .as_millis()
                .clamp(1, 10) as libc::c_int;
            let poll_ms: libc::c_int = if child_exited {
                remaining_ms.min(5)
            } else {
                remaining_ms
            };
            let peer_events = if peer_pollin_armed {
                libc::POLLIN | libc::POLLRDHUP
            } else {
                libc::POLLRDHUP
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
                libc::pollfd {
                    fd: opts.cancel_peer_fd.unwrap_or(-1),
                    events: peer_events,
                    revents: 0,
                },
            ];
            // SAFETY: `pfds` is a valid 4-element array with owned/borrowed/negative fds.
            let ready =
                unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, poll_ms) };
            if ready > 0
                && let Some(peer_fd) = opts.cancel_peer_fd
            {
                match check_peer_fd_state(peer_fd, pfds[3].revents) {
                    PeerFdState::Disconnected => {
                        cancelled_by_peer = true;
                        force_kill_group = true;
                        break;
                    }
                    PeerFdState::BufferedUnreadData => {
                        // Suppress POLLIN while retaining POLLRDHUP/POLLHUP/POLLERR disconnect
                        // wakeups so queued protocol bytes can never cause a busy-spin.
                        peer_pollin_armed = false;
                    }
                    PeerFdState::Active => {}
                }
            }
            if ready == 0 && child_exited {
                if !out_closed || !err_stream_closed || !err_pipe_closed {
                    force_kill_group = true;
                }
                break;
            }
        }

        // Send all process-group and cgroup kills BEFORE reaping `child_pid`, guaranteeing that
        // neither `child_pid` nor `-child_pid` can be recycled by the kernel beforehand.
        if force_kill_group {
            if let Some(cg) = opts.cgroup_dir {
                let _ = fs::write(cg.join("cgroup.kill"), b"1\n");
            }
            // SAFETY: `child_pid` is strictly positive and still unreaped/owned by us.
            unsafe {
                let _ = libc::kill(-child_pid, libc::SIGKILL);
                let _ = libc::kill(child_pid, libc::SIGKILL);
            }
        }

        let mut st: libc::c_int = 0;
        let child_status = loop {
            // SAFETY: Reaping our still-unreaped child after all group signaling is complete.
            let rc = unsafe { libc::waitpid(child_pid, &mut st, 0) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break None;
            }
            break Some(st);
        };
        child_guard.disarm();

        if cancelled_by_shutdown {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "container cancelled by agent shutdown",
            ));
        }
        if cancelled_by_peer {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "container health probe cancelled by peer disconnect",
            ));
        }

        if force_kill_group {
            drain_fd_bounded(
                out_r_fd,
                &mut stdout_buf,
                stream_cap,
                MAX_DRAIN_BYTES_PER_PASS,
                &mut out_closed,
            );
            drain_fd_bounded(
                err_stream_r_fd,
                &mut stderr_buf,
                stream_cap,
                MAX_DRAIN_BYTES_PER_PASS,
                &mut err_stream_closed,
            );
            drain_fd_bounded(err_pipe_r_fd, &mut err_buf, 8, 64, &mut err_pipe_closed);
        }

        let exec_us = opts
            .exec_start
            .elapsed()
            .as_micros()
            .min(u128::from(u64::MAX)) as u64;

        let exit_code = if timed_out {
            if stderr_buf.is_empty() {
                stderr_buf.extend_from_slice(b"container execution timed out\n");
            }
            124
        } else if err_buf.len() >= 5 {
            let stage = err_buf[0];
            let errno = i32::from_be_bytes([err_buf[1], err_buf[2], err_buf[3], err_buf[4]]);
            let (exit_code, message) = launch_failure(stage, errno);
            if stderr_buf.is_empty() {
                stderr_buf.extend_from_slice(message.as_bytes());
            }
            exit_code
        } else if let Some(st) = child_status {
            decode_wait_status(st)
        } else {
            1
        };

        Ok(ChildCollectResult {
            exit_code,
            timed_out,
            stdout: stdout_buf,
            stderr: stderr_buf,
            exec_us,
        })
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

    /// Wait for `ctr.monitor_pid` to exit and be reaped before `deadline` using its pinned
    /// `monitor_pidfd` via `poll(2)`, falling back to bounded sleep polling only if `pidfd_open`
    /// was unavailable or `poll(2)` returns a non-`EINTR` error.
    fn wait_for_monitor_reap_until(ctr: &mut PersistentContainer, deadline: Instant) {
        let raw_fd = ctr.monitor_pidfd.as_ref().map(AsRawFd::as_raw_fd);
        wait_for_monitor_reap_with_raw_pidfd(ctr, raw_fd, deadline);
    }

    pub(super) fn wait_for_monitor_reap_with_raw_pidfd(
        ctr: &mut PersistentContainer,
        monitor_pidfd_raw: Option<libc::c_int>,
        deadline: Instant,
    ) {
        loop {
            ctr.refresh_exit_status();
            if !ctr.exit_state.is_running() {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return;
            }
            if let Some(raw_fd) = monitor_pidfd_raw {
                match poll_fd_readable_until(raw_fd, deadline) {
                    FdPollOutcome::Ready => {
                        ctr.refresh_exit_status();
                        if !ctr.exit_state.is_running() {
                            return;
                        }
                        let rem = deadline.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            return;
                        }
                        thread::sleep(Duration::from_millis(1).min(rem));
                    }
                    FdPollOutcome::TimedOut => {
                        ctr.refresh_exit_status();
                        return;
                    }
                    FdPollOutcome::Error(_) => {
                        // Never escalate to SIGKILL early before `grace_ms` elapses.
                        let rem = deadline.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            return;
                        }
                        thread::sleep(Duration::from_millis(2).min(rem));
                    }
                }
            } else {
                thread::sleep(Duration::from_millis(2).min(remaining));
            }
        }
    }

    const fn container_stop_signal_to_libc(signal: super::ContainerStopSignal) -> libc::c_int {
        match signal {
            super::ContainerStopSignal::Term => libc::SIGTERM,
            super::ContainerStopSignal::Int => libc::SIGINT,
            super::ContainerStopSignal::Quit => libc::SIGQUIT,
            super::ContainerStopSignal::Hup => libc::SIGHUP,
            super::ContainerStopSignal::Usr1 => libc::SIGUSR1,
            super::ContainerStopSignal::Usr2 => libc::SIGUSR2,
        }
    }

    /// Terminate and reap a persistent container's processes using its pinned `pidfd`s and cgroup.
    /// Defaults to `SIGTERM`; see [`terminate_persistent_container_with_signal`].
    #[cfg(test)]
    pub(super) fn terminate_persistent_container(
        ctr: &mut PersistentContainer,
        grace_ms: u32,
    ) -> Option<u64> {
        terminate_persistent_container_with_signal(ctr, grace_ms, super::ContainerStopSignal::Term)
    }

    // A slow monitor can outlive an already exited PID 1. Only a non-ready
    // pinned pidfd proves PID 1 was still running when the grace window ended.
    fn pidfd_still_running(pidfd: &OwnedFd) -> bool {
        let mut fd = libc::pollfd {
            fd: pidfd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one initialized pollfd, with its descriptor borrowed for this call.
        (unsafe { libc::poll(&mut fd, 1, 0) }) == 0
    }

    fn kill_pinned_container(ctr: &PersistentContainer) -> bool {
        // Always attempt both, even if the cgroup write succeeded.
        let group = ctr
            .cgroup_dir
            .as_ref()
            .is_some_and(|cg| fs::write(cg.join("cgroup.kill"), b"1\n").is_ok());
        let pid1 = ctr
            .container_pidfd
            .as_ref()
            .is_some_and(|fd| pidfd_send_signal(fd, libc::SIGKILL).is_ok());
        group || pid1
    }

    /// Terminate and reap a persistent container's processes using its pinned `pidfd`s and cgroup.
    /// Does not unmount filesystems yet so caller can wait for in-flight execs to settle first.
    ///
    /// During the graceful window, delivers `stop_signal` strictly to container PID 1 so
    /// multi-process supervisors (such as PostgreSQL postmaster with `SIGINT` or `init`)
    /// coordinate child shutdown cleanly without sibling signal interference. If the grace
    /// deadline expires without exit, escalates through `cgroup.kill` and `SIGKILL` before
    /// blocking `waitpid` reaps the monitor child.
    pub(super) fn terminate_persistent_container_with_signal(
        ctr: &mut PersistentContainer,
        grace_ms: u32,
        stop_signal: super::ContainerStopSignal,
    ) -> Option<u64> {
        let mut kill_timeout_ms = None;
        ctr.refresh_exit_status();

        if matches!(ctr.exit_state, MonitorExitState::Unknown) {
            // Lost monitor reaper ownership: never signal or waitpid `monitor_pid` (it may have
            // been recycled), but still clean up pinned cgroup / container_pidfd if present.
            kill_pinned_container(ctr);
            return None;
        }

        if ctr.exit_state.is_running() {
            // If frozen, thaw first so graceful stop/SIGKILL can be delivered promptly.
            if ctr.frozen
                && let Some(ref cg) = ctr.cgroup_dir
            {
                let _ = fs::write(cg.join("cgroup.freeze"), b"0\n");
                let _ = wait_cgroup_frozen_state(cg, false, Duration::from_millis(200));
                ctr.frozen = false;
            }

            let mut signaled_at = None;
            if grace_ms > 0 {
                // Deliver the configured OCI stop signal strictly to container PID 1 via its
                // pinned pidfd so PID 1 coordinates graceful child teardown; stubborn descendants
                // are escalated via `cgroup.kill` after `grace_ms`.
                let libc_sig = container_stop_signal_to_libc(stop_signal);
                if let Some(ref pidfd) = ctr.container_pidfd
                    && pidfd_send_signal(pidfd, libc_sig).is_ok()
                {
                    signaled_at = Some(Instant::now());
                }

                let deadline = Instant::now() + Duration::from_millis(u64::from(grace_ms));
                wait_for_monitor_reap_until(ctr, deadline);
            }

            if matches!(ctr.exit_state, MonitorExitState::Unknown) {
                kill_pinned_container(ctr);
                return None;
            }

            if ctr.exit_state.is_running() {
                let waited = signaled_at
                    .filter(|_| {
                        ctr.container_pidfd
                            .as_ref()
                            .is_some_and(pidfd_still_running)
                    })
                    .and_then(|start| u64::try_from(start.elapsed().as_millis()).ok())
                    .filter(|&ms| ms >= u64::from(grace_ms));
                if kill_pinned_container(ctr) {
                    kill_timeout_ms = waited;
                }
                // SAFETY: `ctr.monitor_pid` is our unreaped child; killing it also kills
                // container PID 1 via PR_SET_PDEATHSIG and tears down its PID namespace.
                unsafe {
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
                        ctr.exit_state = if err.raw_os_error() == Some(libc::ECHILD) {
                            MonitorExitState::Unknown
                        } else {
                            MonitorExitState::Exited(137)
                        };
                        break;
                    }
                    ctr.exit_state = MonitorExitState::Exited(decode_wait_status(st));
                    break;
                }
            }
        }
        kill_timeout_ms
    }

    impl OsContainerRuntime {
        #[cfg(test)]
        fn wake_waiters_test_helper(&self) {
            self.changed.notify_all();
        }

        #[cfg(not(test))]
        fn wake_waiters_test_helper(&self) {}

        #[cfg(test)]
        pub(super) fn wait_until_active_waiters(&self, target: usize, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while state.active_waiters < target {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return false;
                }
                let (next, _) = self
                    .changed
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = next;
            }
            true
        }

        fn finish_stop_container(
            &self,
            id: &str,
            mut ctr: PersistentContainer,
            had_stopping_slot: bool,
            grace_ms: u32,
            keep_state: bool,
            stop_signal: super::ContainerStopSignal,
        ) -> io::Result<(ContainerStopOutcome, Option<u64>)> {
            let stop_start = Instant::now();
            let kill_timeout_ms =
                terminate_persistent_container_with_signal(&mut ctr, grace_ms, stop_signal);

            // Drop pinned /proc and pidfd handles before mount cleanup.
            drop(ctr.proc_dir_fd);
            drop(ctr.container_pidfd);
            drop(ctr.monitor_pidfd);
            if let Some(reg_id) = ctr.log_reg_id.take() {
                self.log_drainer.unregister(reg_id);
            }

            if had_stopping_slot {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let deadline = Instant::now() + Duration::from_secs(5);
                while let Some(ContainerSlot::Stopping { active_execs, .. }) = state.slots.get(id) {
                    if *active_execs == 0 {
                        break;
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    let (next, _) = self
                        .changed
                        .wait_timeout(state, remaining)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state = next;
                }
                if !keep_state
                    && matches!(state.slots.get(id), Some(ContainerSlot::Stopping { .. }))
                {
                    state.slots.remove(id);
                    self.changed.notify_all();
                }
            }

            let tracked_mounts = ctr.mounts.clone();
            let clean_unmount =
                cleanup_mounts_and_dirs(&mut ctr.mounts, &ctr.base_dir, ctr.cgroup_dir.as_deref());
            unregister_live_mounts(&self.ns_mount_lock, &tracked_mounts, None);
            if keep_state {
                let discard_rw = {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let discard = state.record_keep_state_stop(id, ctr.rw_dir, clean_unmount);
                    self.changed.notify_all();
                    discard
                };
                if let Some(old_rw) = discard_rw {
                    cleanup_rw_dir(&old_rw);
                    unregister_live_mounts(&self.ns_mount_lock, &[], Some(&old_rw));
                }
                if !clean_unmount {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "overlay busy during keep-state stop; writable state quarantined until destructive stop",
                    ));
                }
            } else {
                cleanup_rw_dir(&ctr.rw_dir);
                unregister_live_mounts(&self.ns_mount_lock, &[], Some(&ctr.rw_dir));
            }
            let stop_us = stop_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            Ok((
                ContainerStopOutcome {
                    exit_code: ctr.exit_state.ps_exit_code(),
                    stop_us,
                },
                kill_timeout_ms,
            ))
        }

        fn set_cgroup_frozen(
            &self,
            id: &str,
            target_frozen: bool,
        ) -> io::Result<ContainerFreezeOutcome> {
            let start = Instant::now();
            let cgroup_dir = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(slot) = state.slots.get_mut(id) else {
                    return Err(io::Error::from(io::ErrorKind::NotFound));
                };
                let ContainerSlot::Active(ctr) = slot else {
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                };
                ctr.refresh_exit_status();
                if !ctr.exit_state.is_running() {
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
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(ContainerSlot::Active(ctr)) = state.slots.get_mut(id) {
                    ctr.frozen = actual;
                }
            }

            let elapsed_us = start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            Ok(ContainerFreezeOutcome {
                frozen: actual,
                elapsed_us,
            })
        }

        pub(super) fn wait_container_ready_with_probe<F>(
            &self,
            input: &ContainerWaitReadyInput,
            mut run_probe: F,
        ) -> io::Result<ContainerWaitReadyOutcome>
        where
            F: FnMut(u32) -> io::Result<ContainerExecOutcome>,
        {
            let wait_start = Instant::now();
            let deadline = wait_start + Duration::from_millis(u64::from(input.timeout_ms));
            let requested_generation = input.generation;

            let (dup_monitor_pidfd, _waiter_guard) = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.admission_closed {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "agent shutting down",
                    ));
                }
                let waiters_full = state.active_waiters >= MAX_CONCURRENT_CONTAINER_WAITERS;
                let dup_pidfd = match state.slots.get_mut(&input.id) {
                    None => return Err(io::Error::from(io::ErrorKind::NotFound)),
                    Some(ContainerSlot::Starting | ContainerSlot::Stopping { .. }) => {
                        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                    }
                    Some(ContainerSlot::Active(ctr)) => {
                        if ctr.generation != requested_generation {
                            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                        }
                        ctr.refresh_exit_status();
                        match ctr.exit_state {
                            MonitorExitState::Exited(code) => {
                                let wait_us =
                                    wait_start.elapsed().as_micros().min(u128::from(u64::MAX))
                                        as u64;
                                return Ok(ContainerWaitReadyOutcome {
                                    ready: false,
                                    container_exited: true,
                                    exit_code: code,
                                    attempts: 0,
                                    wait_us,
                                });
                            }
                            MonitorExitState::Unknown => {
                                return Err(io::Error::other(
                                    "container monitor exit status unavailable",
                                ));
                            }
                            MonitorExitState::Running => {}
                        }
                        if ctr.frozen {
                            return Err(io::Error::new(
                                io::ErrorKind::WouldBlock,
                                "container is frozen",
                            ));
                        }
                        if waiters_full {
                            return Err(io::Error::from(io::ErrorKind::OutOfMemory));
                        }
                        ctr.monitor_pidfd
                            .as_ref()
                            .and_then(|fd| dup_fd_cloexec(fd).ok())
                    }
                };
                state.active_waiters = state.active_waiters.saturating_add(1);
                self.wake_waiters_test_helper();
                let guard = WaiterSlotGuard {
                    state: &self.state,
                    changed: &self.changed,
                };
                (dup_pidfd, guard)
            };

            let wake_fd = self.shutdown_wake.as_ref().map(ContainerWakePipe::read_fd);
            let mut poll_pidfd_active = dup_monitor_pidfd.is_some();
            let interval = Duration::from_millis(u64::from(input.interval_ms));
            let mut attempts: u32 = 0;
            let mut last_exit_code: i32 = 0;

            enum Pid1Liveness {
                Alive,
                Exited,
                Unknown,
            }

            let check_pid1_liveness = |ctr: &PersistentContainer| -> Pid1Liveness {
                let Some(ref pidfd) = ctr.container_pidfd else {
                    return Pid1Liveness::Exited;
                };
                loop {
                    let mut pfd = libc::pollfd {
                        fd: pidfd.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: Zero-timeout poll on pinned owned `container_pidfd`.
                    let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
                    if rc < 0 {
                        if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        return Pid1Liveness::Unknown;
                    }
                    if rc == 0 {
                        return Pid1Liveness::Alive;
                    }
                    if (pfd.revents & libc::POLLNVAL) != 0 {
                        return Pid1Liveness::Unknown;
                    }
                    if (pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                        return Pid1Liveness::Exited;
                    }
                    return Pid1Liveness::Unknown;
                }
            };

            let inspect_live_state = |state: &mut ContainerRegistryState,
                                      attempts: u32|
             -> Result<
                Pid1Liveness,
                io::Result<ContainerWaitReadyOutcome>,
            > {
                if state.admission_closed {
                    return Err(Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "agent shutting down",
                    )));
                }
                match state.slots.get_mut(&input.id) {
                    Some(ContainerSlot::Active(ctr)) if ctr.generation == requested_generation => {
                        ctr.refresh_exit_status();
                        match ctr.exit_state {
                            MonitorExitState::Exited(code) => {
                                let wait_us =
                                    wait_start.elapsed().as_micros().min(u128::from(u64::MAX))
                                        as u64;
                                Err(Ok(ContainerWaitReadyOutcome {
                                    ready: false,
                                    container_exited: true,
                                    exit_code: code,
                                    attempts,
                                    wait_us,
                                }))
                            }
                            MonitorExitState::Unknown => Err(Err(io::Error::other(
                                "container monitor exit status unavailable",
                            ))),
                            MonitorExitState::Running => {
                                if ctr.frozen {
                                    return Err(Err(io::Error::new(
                                        io::ErrorKind::WouldBlock,
                                        "container is frozen",
                                    )));
                                }
                                Ok(check_pid1_liveness(ctr))
                            }
                        }
                    }
                    Some(_) => Err(Err(io::Error::from(io::ErrorKind::AlreadyExists))),
                    None => Err(Err(io::Error::from(io::ErrorKind::NotFound))),
                }
            };

            // Await authoritative monitor exit once container PID 1 has died (e.g. monitor is
            // still propagating PID 1's exit status) until `deadline`, failing closed rather than
            // returning `Ready` if the deadline elapses first.
            let await_monitor_exit_until_deadline =
                |poll_pidfd_active: &mut bool,
                 attempts: u32|
                 -> io::Result<ContainerWaitReadyOutcome> {
                    loop {
                        if self.shutdown_flag.load(Ordering::Acquire) {
                            return Err(io::Error::new(
                                io::ErrorKind::BrokenPipe,
                                "agent shutting down",
                            ));
                        }
                        let rem = deadline.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            let mut state = self
                                .state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            if let Err(terminal) = inspect_live_state(&mut state, attempts) {
                                return terminal;
                            }
                            return Err(io::Error::other(
                                "container PID 1 exited before monitor exit status settled",
                            ));
                        }
                        let mut pfds = [
                            libc::pollfd {
                                fd: if *poll_pidfd_active {
                                    dup_monitor_pidfd.as_ref().map_or(-1, AsRawFd::as_raw_fd)
                                } else {
                                    -1
                                },
                                events: libc::POLLIN,
                                revents: 0,
                            },
                            libc::pollfd {
                                fd: wake_fd.unwrap_or(-1),
                                events: libc::POLLIN,
                                revents: 0,
                            },
                        ];
                        let can_block_full = *poll_pidfd_active && wake_fd.is_some();
                        let poll_ms = if can_block_full {
                            rem.as_nanos()
                                .div_ceil(1_000_000)
                                .clamp(1, i32::MAX as u128)
                                as libc::c_int
                        } else {
                            rem.min(Duration::from_millis(5))
                                .as_nanos()
                                .div_ceil(1_000_000)
                                .clamp(1, 5) as libc::c_int
                        };
                        // SAFETY: `pfds` contains valid owned/negative descriptors for `poll`.
                        let ready = unsafe { libc::poll(pfds.as_mut_ptr(), 2, poll_ms) };
                        if ready < 0 {
                            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                                continue;
                            }
                            *poll_pidfd_active = false;
                        } else if (pfds[0].revents & libc::POLLNVAL) != 0 {
                            *poll_pidfd_active = false;
                        }
                        if self.shutdown_flag.load(Ordering::Acquire)
                            || (pfds[1].revents & libc::POLLIN) != 0
                        {
                            return Err(io::Error::new(
                                io::ErrorKind::BrokenPipe,
                                "agent shutting down",
                            ));
                        }
                        let pidfd_ready = ready > 0
                            && (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR))
                                != 0;
                        let mut state = self
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if let Err(terminal) = inspect_live_state(&mut state, attempts) {
                            return terminal;
                        }
                        drop(state);
                        if pidfd_ready {
                            let rem_after = deadline.saturating_duration_since(Instant::now());
                            if !rem_after.is_zero() {
                                thread::sleep(Duration::from_millis(1).min(rem_after));
                            }
                        }
                    }
                };

            loop {
                if self.shutdown_flag.load(Ordering::Acquire) {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "agent shutting down",
                    ));
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Err(terminal) = inspect_live_state(&mut state, attempts) {
                        return terminal;
                    }
                    let wait_us = wait_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                    return Ok(ContainerWaitReadyOutcome {
                        ready: false,
                        container_exited: false,
                        exit_code: last_exit_code,
                        attempts,
                        wait_us,
                    });
                }

                let rem_ms = u32::try_from(remaining.as_millis().clamp(1, u128::from(u32::MAX)))
                    .unwrap_or(u32::MAX);
                let probe_timeout_ms = input.probe_timeout_ms.min(rem_ms).max(1);

                match run_probe(probe_timeout_ms) {
                    Ok(probe_res) => {
                        attempts = attempts.saturating_add(1);
                        let pid1_liveness = {
                            let mut state = self
                                .state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            match inspect_live_state(&mut state, attempts) {
                                Ok(live) => live,
                                Err(terminal) => return terminal,
                            }
                        };
                        match pid1_liveness {
                            Pid1Liveness::Exited => {
                                return await_monitor_exit_until_deadline(
                                    &mut poll_pidfd_active,
                                    attempts,
                                );
                            }
                            Pid1Liveness::Unknown => {
                                return Err(io::Error::other(
                                    "container PID 1 liveness could not be verified",
                                ));
                            }
                            Pid1Liveness::Alive => {}
                        }
                        if probe_res.exit_code == 0 {
                            let wait_us =
                                wait_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                            if Instant::now() > deadline {
                                return Ok(ContainerWaitReadyOutcome {
                                    ready: false,
                                    container_exited: false,
                                    exit_code: last_exit_code,
                                    attempts,
                                    wait_us,
                                });
                            }
                            return Ok(ContainerWaitReadyOutcome {
                                ready: true,
                                container_exited: false,
                                exit_code: 0,
                                attempts,
                                wait_us,
                            });
                        }
                        last_exit_code = probe_res.exit_code;
                    }
                    Err(err) => {
                        let pid1_liveness = {
                            let mut state = self
                                .state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            match inspect_live_state(&mut state, attempts) {
                                Ok(live) => live,
                                Err(terminal) => return terminal,
                            }
                        };
                        if matches!(pid1_liveness, Pid1Liveness::Exited) {
                            return await_monitor_exit_until_deadline(
                                &mut poll_pidfd_active,
                                attempts,
                            );
                        }
                        match err.kind() {
                            io::ErrorKind::InvalidInput
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::AlreadyExists => return Err(err),
                            _ => {
                                last_exit_code = -1;
                            }
                        }
                    }
                }

                // Event-driven interval sleep: wakes immediately on monitor exit or shutdown
                // without burning host RPCs or `ContainerPs` polls.
                let sleep_rem = deadline.saturating_duration_since(Instant::now());
                if sleep_rem.is_zero() {
                    continue;
                }
                let sleep_until = Instant::now() + interval.min(sleep_rem);
                loop {
                    if self.shutdown_flag.load(Ordering::Acquire) {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "agent shutting down",
                        ));
                    }
                    let wait_rem = sleep_until.saturating_duration_since(Instant::now());
                    if wait_rem.is_zero() {
                        break;
                    }
                    let mut pfds = [
                        libc::pollfd {
                            fd: if poll_pidfd_active {
                                dup_monitor_pidfd.as_ref().map_or(-1, AsRawFd::as_raw_fd)
                            } else {
                                -1
                            },
                            events: libc::POLLIN,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: wake_fd.unwrap_or(-1),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                    ];
                    let can_block_full = poll_pidfd_active && wake_fd.is_some();
                    let poll_ms = if can_block_full {
                        wait_rem
                            .as_nanos()
                            .div_ceil(1_000_000)
                            .clamp(1, i32::MAX as u128) as libc::c_int
                    } else {
                        wait_rem
                            .min(Duration::from_millis(5))
                            .as_nanos()
                            .div_ceil(1_000_000)
                            .clamp(1, 5) as libc::c_int
                    };
                    // SAFETY: `pfds` contains valid owned/negative descriptors for the `poll` call.
                    let ready = unsafe { libc::poll(pfds.as_mut_ptr(), 2, poll_ms) };
                    if ready < 0 {
                        let err = io::Error::last_os_error();
                        if err.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        poll_pidfd_active = false;
                    } else if (pfds[0].revents & libc::POLLNVAL) != 0 {
                        poll_pidfd_active = false;
                    }
                    if self.shutdown_flag.load(Ordering::Acquire)
                        || (pfds[1].revents & libc::POLLIN) != 0
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "agent shutting down",
                        ));
                    }
                    let pidfd_ready = ready > 0
                        && (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0;
                    if pidfd_ready || !can_block_full {
                        let pid1_liveness = {
                            let mut state = self
                                .state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            match inspect_live_state(&mut state, attempts) {
                                Ok(live) => live,
                                Err(terminal) => return terminal,
                            }
                        };
                        if matches!(pid1_liveness, Pid1Liveness::Exited) {
                            return await_monitor_exit_until_deadline(
                                &mut poll_pidfd_active,
                                attempts,
                            );
                        }
                        if pidfd_ready {
                            let rem = sleep_until.saturating_duration_since(Instant::now());
                            if !rem.is_zero() {
                                thread::sleep(Duration::from_millis(1).min(rem));
                            }
                        }
                    }
                }
            }
        }

        fn exec_container_inner(
            &self,
            input: &ContainerExecInput,
            expected_generation: Option<u64>,
            cancel_peer_fd: Option<libc::c_int>,
            link: Option<stream::Link<'_>>,
        ) -> io::Result<(ContainerExecOutcome, bool)> {
            let (
                ipc_fd,
                uts_fd,
                pid_fd,
                mnt_fd,
                root_fd,
                container_cgroup,
                privilege_policy,
                generation,
                ctr_env,
                ctr_workdir,
            ) = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.admission_closed {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "agent shutting down",
                    ));
                }
                let Some(slot) = state.slots.get_mut(&input.id) else {
                    return Err(io::Error::from(io::ErrorKind::NotFound));
                };
                let ContainerSlot::Active(ctr) = slot else {
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                };
                if let Some(expected_gen) = expected_generation
                    && ctr.generation != expected_gen
                {
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                }
                ctr.refresh_exit_status();
                if !ctr.exit_state.is_running() {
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
                let (Some(container_pidfd), Some(proc_dir_fd)) =
                    (&ctr.container_pidfd, &ctr.proc_dir_fd)
                else {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "container has already exited",
                    ));
                };
                if let Err(err) = pidfd_send_signal(container_pidfd, 0) {
                    if err.raw_os_error() == Some(libc::ESRCH) {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "container has already exited",
                        ));
                    }
                    return Err(err);
                }

                let proc_fd = proc_dir_fd.as_raw_fd();
                let open_ns = |rel: &CStr, is_dir: bool| -> io::Result<OwnedFd> {
                    openat_readonly_cloexec(proc_fd, rel, is_dir).map_err(|err| {
                        if err.kind() == io::ErrorKind::NotFound {
                            io::Error::new(
                                io::ErrorKind::BrokenPipe,
                                "container exited before setns",
                            )
                        } else {
                            err
                        }
                    })
                };
                let ipc_fd = open_ns(c"ns/ipc", false)?;
                let uts_fd = open_ns(c"ns/uts", false)?;
                let pid_fd = open_ns(c"ns/pid", false)?;
                let mnt_fd = open_ns(c"ns/mnt", false)?;
                let root_fd = open_ns(c"root", true)?;

                ctr.active_execs += 1;
                (
                    ipc_fd,
                    uts_fd,
                    pid_fd,
                    mnt_fd,
                    root_fd,
                    ctr.cgroup_dir.clone(),
                    ctr.privilege_policy,
                    ctr.generation,
                    ctr.env.clone(),
                    ctr.workdir.clone(),
                )
            };
            let _exec_guard = ExecAdmissionGuard {
                generation,
                state: &self.state,
                changed: &self.changed,
                id: input.id.clone(),
            };

            let exec_seq = CONTAINER_RUN_SEQ.fetch_add(1, Ordering::Relaxed);
            let (exec_cgroup_guard, cgroup_procs_cstr) = match container_cgroup.as_deref() {
                Some(parent_cg) => {
                    let (leaf, procs_cstr) = setup_exec_child_cgroup_leaf(parent_cg, exec_seq)?;
                    (ExecCgroupGuard::new(Some(leaf)), Some(procs_cstr))
                }
                None => (ExecCgroupGuard::new(None), None),
            };

            let effective_env = merge_container_exec_env(&ctr_env, &input.env);
            let exec_candidates = prepare_exec_candidates(&input.argv[0], &effective_env)?;
            let argv_cstrings: Vec<CString> = input
                .argv
                .iter()
                .map(|a| CString::new(a.as_str()))
                .collect::<Result<_, _>>()
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let mut argv_ptrs: Vec<*const libc::c_char> =
                argv_cstrings.iter().map(|s| s.as_ptr()).collect();
            argv_ptrs.push(std::ptr::null());

            let env_cstrings: Vec<CString> = effective_env
                .iter()
                .map(|e| CString::new(e.as_str()))
                .collect::<Result<_, _>>()
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let mut env_ptrs: Vec<*const libc::c_char> =
                env_cstrings.iter().map(|s| s.as_ptr()).collect();
            env_ptrs.push(std::ptr::null());

            let effective_workdir = resolve_container_exec_workdir(&ctr_workdir, &input.workdir);
            let workdir_cstr = CString::new(effective_workdir)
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
                        attach_self_to_cgroup(cg_procs, err_pipe_w_fd);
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
                    let monitor_self_pidfd = open_self_pidfd_for_child(err_pipe_w_fd);
                    let gpid = libc::fork();
                    if gpid < 0 {
                        report_err_and_exit(err_pipe_w_fd, STAGE_FORK2);
                    }
                    if gpid == 0 {
                        rearm_pdeathsig_and_verify_parent(
                            Some(monitor_self_pidfd),
                            libc::getppid(),
                            err_pipe_w_fd,
                            STAGE_FORK2,
                        );

                        if let Some(link) = &link {
                            link.child(out_w_fd, err_stream_w_fd, err_pipe_w_fd);
                        } else {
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
                        }

                        let _ = libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                        let _ = libc::signal(libc::SIGINT, libc::SIG_DFL);
                        let _ = libc::signal(libc::SIGTERM, libc::SIG_DFL);
                        let _ = libc::signal(libc::SIGCHLD, libc::SIG_DFL);

                        enter_workload(
                            privilege_policy,
                            Some(monitor_self_pidfd),
                            &workdir_cstr,
                            err_pipe_w_fd,
                        );
                        let _ = libc::close(monitor_self_pidfd);

                        exec_container_candidates(
                            &exec_candidates,
                            &argv_ptrs,
                            &env_ptrs,
                            err_pipe_w_fd,
                        );
                    }

                    let _ = libc::close(monitor_self_pidfd);
                    let _ = libc::close(out_w_fd);
                    let _ = libc::close(err_stream_w_fd);
                    let _ = libc::close(err_pipe_w_fd);

                    wait_for_workload(gpid);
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

            let ChildCollectResult {
                exit_code,
                timed_out,
                stdout,
                stderr,
                exec_us,
            } = stream::collect(
                child_pid,
                ChildPipes {
                    stdout_r,
                    stderr_r,
                    err_r,
                },
                ChildCollectOptions {
                    cgroup_dir: exec_cgroup_guard.as_deref(),
                    cancel: Some(&self.shutdown_flag),
                    cancel_peer_fd,
                    exec_start,
                    timeout_ms: input.timeout_ms,
                    max_output_bytes: input.max_output_bytes,
                },
                link,
            )?;

            Ok((
                ContainerExecOutcome {
                    exit_code,
                    stdout,
                    stderr,
                    exec_us,
                },
                timed_out,
            ))
        }
    }

    impl OsContainerRuntime {
        fn run_container_inner(
            &self,
            input: &ContainerRunInput,
            template: Option<&stream::Template>,
            link: Option<stream::Link<'_>>,
        ) -> io::Result<ContainerRunOutcome> {
            let total_start = Instant::now();
            {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.admission_closed {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "agent shutting down",
                    ));
                }
                state.in_flight_runs += 1;
            }
            let _run_guard = RunAdmissionGuard {
                state: &self.state,
                changed: &self.changed,
            };

            let seq = CONTAINER_RUN_SEQ.fetch_add(1, Ordering::Relaxed);
            let base_dir = PathBuf::from(format!("/run/hack-containers/{}-{seq}", input.id));
            fs::create_dir_all(&base_dir)?;
            let mut guard = ContainerCleanupGuard::new(base_dir.clone(), &self.ns_mount_lock);

            // Optional cgroup v2 memory.max leaf — fail closed if a memory limit was requested
            // and cannot be configured.
            let cgroup_procs_cstr = if input.memory_max_bytes.is_some() || template.is_some() {
                if let Some((leaf, procs_cstr)) =
                    setup_cgroup_leaf("hack", &input.id, seq, input.memory_max_bytes)?
                {
                    guard.set_cgroup_dir(leaf);
                    Some(procs_cstr)
                } else {
                    None
                }
            } else {
                None
            };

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
            let privilege_policy =
                template.map_or_else(WorkloadPrivilegePolicy::default_unprivileged, |t| t.policy);
            let mounts = template.map_or(&[][..], |t| t.mounts.as_slice());
            let prepared_mounts = prepare_bind_mounts(mounts)?;

            let (stdout_r, stdout_w) = create_cloexec_pipe()?;
            let (stderr_r, stderr_w) = create_cloexec_pipe()?;
            let (err_r, err_w) = create_cloexec_pipe()?;

            let erofs_start = Instant::now();
            let lower_dirs = self.erofs_mounts.resolve_lower_dirs(&input.erofs_devices)?;
            let erofs_mount_us = erofs_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;

            let mut live_mounts = self
                .ns_mount_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let (pinned_root, overlay_mount_us) = match mount_overlay_with_lowers(
                &base_dir,
                &lower_dirs,
                OverlayRwMode::EphemeralInsideBase,
                &mut guard,
            ) {
                Ok(mounted) => mounted,
                Err(err) => {
                    guard.cleanup_with_locked_mounts(&mut live_mounts);
                    return Err(err);
                }
            };
            register_live_mounts(&mut live_mounts, &guard.mounts, None);
            if let Some(service) = template
                && !service.hosts.is_empty()
                && let Err(err) = write_container_etc_hosts(
                    pinned_root.merged_fd(),
                    &input.id,
                    &service.hosts,
                    seq,
                )
            {
                guard.cleanup_with_locked_mounts(&mut live_mounts);
                return Err(err);
            }
            let exec_candidates = match prepare_exec_candidates(&input.argv[0], &input.env) {
                Ok(c) => c,
                Err(_) => {
                    guard.cleanup_with_locked_mounts(&mut live_mounts);
                    return Err(io::Error::from(io::ErrorKind::InvalidInput));
                }
            };
            let other_mounts = snapshot_other_mounts(&live_mounts, &guard.mounts, None);
            let exec_start = Instant::now();
            // SAFETY: Immediately after `fork()`, the child executes only async-signal-safe
            // Linux syscalls using pre-allocated buffers owned by this stack frame and exits
            // via `_exit` without dropping `live_mounts`.
            let child_pid = unsafe { libc::fork() };
            if child_pid < 0 {
                let err = io::Error::last_os_error();
                guard.cleanup_with_locked_mounts(&mut live_mounts);
                return Err(err);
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
                        attach_self_to_cgroup(cg_procs, err_pipe_w_fd);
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

                    detach_other_mounts(&other_mounts);

                    let _ = libc::sethostname(id_cstr.as_ptr(), id_len);

                    let child_merged_fd = reopen_pinned_merged_in_child_ns(
                        &pinned_root.merged_cstr,
                        pinned_root.merged_dev,
                        pinned_root.merged_ino,
                        err_pipe_w_fd,
                    );
                    mount_and_populate_pinned_dev(child_merged_fd, err_pipe_w_fd);
                    if !prepared_mounts.is_empty() {
                        apply_container_bind_mounts(
                            child_merged_fd,
                            &prepared_mounts,
                            err_pipe_w_fd,
                        );
                    }

                    let monitor_self_pidfd = open_self_pidfd_for_child(err_pipe_w_fd);
                    let gpid = libc::fork();
                    if gpid < 0 {
                        report_err_and_exit(err_pipe_w_fd, STAGE_FORK2);
                    }
                    if gpid == 0 {
                        rearm_pdeathsig_and_verify_parent(
                            Some(monitor_self_pidfd),
                            libc::getppid(),
                            err_pipe_w_fd,
                            STAGE_FORK2,
                        );

                        if libc::fchdir(child_merged_fd) != 0 {
                            report_err_and_exit(err_pipe_w_fd, STAGE_CHDIR_ROOT);
                        }
                        if libc::chroot(c".".as_ptr()) != 0 {
                            report_err_and_exit(err_pipe_w_fd, STAGE_CHROOT);
                        }
                        if libc::chdir(c"/".as_ptr()) != 0 {
                            report_err_and_exit(err_pipe_w_fd, STAGE_CHDIR_ROOT);
                        }

                        mount_pinned_proc_in_chroot(err_pipe_w_fd);

                        if let Some(link) = &link {
                            link.child(out_w_fd, err_stream_w_fd, err_pipe_w_fd);
                        } else {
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
                        }

                        let _ = libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                        let _ = libc::signal(libc::SIGINT, libc::SIG_DFL);
                        let _ = libc::signal(libc::SIGTERM, libc::SIG_DFL);
                        let _ = libc::signal(libc::SIGCHLD, libc::SIG_DFL);

                        enter_workload(
                            privilege_policy,
                            Some(monitor_self_pidfd),
                            &workdir_cstr,
                            err_pipe_w_fd,
                        );
                        if template.is_some_and(|service| service.init) {
                            run_container_pid1_init(
                                err_pipe_w_fd,
                                Some(monitor_self_pidfd),
                                &exec_candidates,
                                &argv_ptrs,
                                &env_ptrs,
                            );
                        }
                        let _ = libc::close(monitor_self_pidfd);

                        exec_container_candidates(
                            &exec_candidates,
                            &argv_ptrs,
                            &env_ptrs,
                            err_pipe_w_fd,
                        );
                    }

                    let _ = libc::close(monitor_self_pidfd);
                    let _ = libc::close(out_w_fd);
                    let _ = libc::close(err_stream_w_fd);
                    let _ = libc::close(err_pipe_w_fd);

                    wait_for_workload(gpid);
                }
            }

            drop(live_mounts);
            drop(other_mounts);
            drop(stdout_w);
            drop(stderr_w);
            drop(err_w);
            drop(pinned_root);

            let ChildCollectResult {
                exit_code,
                stdout: stdout_buf,
                stderr: stderr_buf,
                exec_us,
                ..
            } = stream::collect(
                child_pid,
                ChildPipes {
                    stdout_r,
                    stderr_r,
                    err_r,
                },
                ChildCollectOptions {
                    cgroup_dir: guard.cgroup_dir.as_deref(),
                    cancel: Some(&self.shutdown_flag),
                    cancel_peer_fd: None,
                    exec_start,
                    timeout_ms: input.timeout_ms,
                    max_output_bytes: input.max_output_bytes,
                },
                link,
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
    }
    impl ContainerOps for OsContainerRuntime {
        fn attachment_generation(&self, id: &str, pid: u32, one_off: bool) -> io::Result<u64> {
            stream::admit(self, id, pid, one_off)
        }
        fn attach(
            &self,
            request: &AttachedCommand,
            peer: std::os::fd::BorrowedFd<'_>,
        ) -> io::Result<i32> {
            stream::launch(self, request, peer)
        }
        fn run_container(&self, input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
            self.run_container_inner(input, None, None)
        }

        fn start_container(
            &self,
            input: &ContainerStartInput,
        ) -> io::Result<ContainerStartOutcome> {
            let outcome = self.start_container_gen(input)?;
            Ok(ContainerStartOutcome {
                pid: outcome.pid,
                erofs_mount_us: outcome.erofs_mount_us,
                overlay_mount_us: outcome.overlay_mount_us,
                start_us: outcome.start_us,
            })
        }

        fn start_container_gen(
            &self,
            input: &ContainerStartInput,
        ) -> io::Result<ContainerStartGenOutcome> {
            let start_time = Instant::now();
            let reused_rw_dir = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.admission_closed {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "agent shutting down",
                    ));
                }
                if state.slots.contains_key(&input.id) {
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                }
                if state.quarantined_rw.contains_key(&input.id) {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "container writable state is quarantined after failed keep-state stop; destructive stop required",
                    ));
                }
                let reusing = state.preserved_rw.contains_key(&input.id);
                if !reusing
                    && state.slots.len() + state.preserved_rw.len() + state.quarantined_rw.len()
                        >= MAX_PERSISTENT_CONTAINERS
                {
                    return Err(io::Error::from(io::ErrorKind::OutOfMemory));
                }
                let reused = state.preserved_rw.remove(&input.id);
                state
                    .slots
                    .insert(input.id.clone(), ContainerSlot::Starting);
                state.in_flight_starts += 1;
                reused
            };
            let mut reservation = SlotReservationGuard::new(
                &self.state,
                &self.changed,
                &self.ns_mount_lock,
                input.id.clone(),
                reused_rw_dir.clone(),
            );

            let seq = CONTAINER_RUN_SEQ.fetch_add(1, Ordering::Relaxed);
            let base_dir = PathBuf::from(format!("/run/hack-containers/ctr-{}-{seq}", input.id));
            fs::create_dir_all(&base_dir)?;
            let mut guard = ContainerCleanupGuard::new(base_dir.clone(), &self.ns_mount_lock);

            // Always create a parent cgroup v2 directory for persistent containers (owning
            // aggregate `memory.max`, `memory.current`, `cgroup.freeze`, and container-wide
            // `cgroup.kill`) with an `init` child leaf so per-exec child leaves (`exec-<seq>`)
            // inherit the container's resource controls without violating cgroup v2's
            // no-internal-processes rule.
            let mem_limit = (input.memory_max_mib > 0)
                .then(|| u64::from(input.memory_max_mib).saturating_mul(1024 * 1024));
            let cgroup_procs_cstr = if let Some((container_cg, procs_cstr)) =
                setup_persistent_container_cgroup(&input.id, seq, mem_limit)?
            {
                guard.set_cgroup_dir(container_cg);
                Some(procs_cstr)
            } else {
                None
            };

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
            let prepared_mounts = prepare_bind_mounts(&input.mounts)?;

            let (pid_r, pid_w) = create_cloexec_pipe()?;
            let (err_r, err_w) = create_cloexec_pipe()?;
            let (stdout_r, stdout_w) = create_cloexec_pipe()?;
            let (stderr_r, stderr_w) = create_cloexec_pipe()?;

            let (rw_dir, rw_mode) = match reused_rw_dir {
                Some(existing) => (existing.clone(), OverlayRwMode::ReuseStandalone(existing)),
                None => {
                    let fresh =
                        PathBuf::from(format!("/run/hack-containers/rw-{}-{seq}", input.id));
                    (fresh.clone(), OverlayRwMode::FreshStandalone(fresh))
                }
            };

            let erofs_start = Instant::now();
            let lower_dirs = self.erofs_mounts.resolve_lower_dirs(&input.erofs_devices)?;
            let erofs_mount_us = erofs_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;

            let mut live_mounts = self
                .ns_mount_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let (pinned_root, overlay_mount_us) =
                match mount_overlay_with_lowers(&base_dir, &lower_dirs, rw_mode, &mut guard) {
                    Ok(mounted) => mounted,
                    Err(err) => {
                        guard.cleanup_with_locked_mounts(&mut live_mounts);
                        return Err(err);
                    }
                };
            register_live_mounts(&mut live_mounts, &guard.mounts, Some(&rw_dir));
            let privilege_policy = match resolve_container_user_in_rootfs(
                pinned_root.merged_fd(),
                input.user.as_deref(),
            ) {
                Ok(policy) => policy,
                Err(err) => {
                    guard.cleanup_with_locked_mounts(&mut live_mounts);
                    return Err(err);
                }
            };
            if !input.hosts.is_empty()
                && let Err(err) =
                    write_container_etc_hosts(pinned_root.merged_fd(), &input.id, &input.hosts, seq)
            {
                guard.cleanup_with_locked_mounts(&mut live_mounts);
                return Err(err);
            }
            let exec_candidates = match prepare_exec_candidates(&input.argv[0], &input.env) {
                Ok(c) => c,
                Err(_) => {
                    guard.cleanup_with_locked_mounts(&mut live_mounts);
                    return Err(io::Error::from(io::ErrorKind::InvalidInput));
                }
            };
            let other_mounts = snapshot_other_mounts(&live_mounts, &guard.mounts, Some(&rw_dir));
            // SAFETY: Post-fork child invokes only async-signal-safe syscalls on pre-allocated data
            // and exits via `_exit` without dropping `live_mounts`.
            let monitor_pid = unsafe { libc::fork() };
            if monitor_pid < 0 {
                let err = io::Error::last_os_error();
                guard.cleanup_with_locked_mounts(&mut live_mounts);
                return Err(err);
            }

            if monitor_pid == 0 {
                let pid_w_fd = pid_w.as_raw_fd();
                let err_w_fd = err_w.as_raw_fd();
                let mut out_w_fd = stdout_w.as_raw_fd();
                let mut err_stream_w_fd = stderr_w.as_raw_fd();

                // SAFETY: Child A is single-threaded and only invokes raw POSIX/Linux syscalls.
                unsafe {
                    let _ = libc::setpgid(0, 0);
                    let _ = libc::close(pid_r.as_raw_fd());
                    let _ = libc::close(err_r.as_raw_fd());
                    let _ = libc::close(stdout_r.as_raw_fd());
                    let _ = libc::close(stderr_r.as_raw_fd());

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

                    detach_other_mounts(&other_mounts);

                    let _ = libc::sethostname(id_cstr.as_ptr(), id_len);

                    let child_merged_fd = reopen_pinned_merged_in_child_ns(
                        &pinned_root.merged_cstr,
                        pinned_root.merged_dev,
                        pinned_root.merged_ino,
                        err_w_fd,
                    );
                    mount_and_populate_pinned_dev(child_merged_fd, err_w_fd);
                    if !prepared_mounts.is_empty() {
                        apply_container_bind_mounts(child_merged_fd, &prepared_mounts, err_w_fd);
                    }

                    let monitor_self_pidfd = open_self_pidfd_for_child(err_w_fd);
                    let gpid = libc::fork();
                    if gpid < 0 {
                        report_err_and_exit(err_w_fd, STAGE_FORK2);
                    }
                    if gpid == 0 {
                        let _ = libc::close(pid_w_fd);
                        rearm_pdeathsig_and_verify_parent(
                            Some(monitor_self_pidfd),
                            libc::getppid(),
                            err_w_fd,
                            STAGE_FORK2,
                        );

                        // Attach ONLY grandchild B (container PID 1) to the container cgroup so
                        // freezing the cgroup never freezes monitor Child A. Fail closed if the
                        // cgroup join fails so PID 1 never runs outside its resource controls.
                        if let Some(ref cg_procs) = cgroup_procs_cstr {
                            attach_self_to_cgroup(cg_procs, err_w_fd);
                        }

                        if libc::fchdir(child_merged_fd) != 0 {
                            report_err_and_exit(err_w_fd, STAGE_CHDIR_ROOT);
                        }
                        if libc::chroot(c".".as_ptr()) != 0 {
                            report_err_and_exit(err_w_fd, STAGE_CHROOT);
                        }
                        if libc::chdir(c"/".as_ptr()) != 0 {
                            report_err_and_exit(err_w_fd, STAGE_CHDIR_ROOT);
                        }
                        let _ = libc::close(child_merged_fd);

                        mount_pinned_proc_in_chroot(err_w_fd);

                        if out_w_fd <= 2 {
                            let moved = libc::fcntl(out_w_fd, libc::F_DUPFD_CLOEXEC, 3);
                            if moved >= 0 {
                                let _ = libc::close(out_w_fd);
                                out_w_fd = moved;
                            }
                        }
                        if err_stream_w_fd <= 2 {
                            let moved = libc::fcntl(err_stream_w_fd, libc::F_DUPFD_CLOEXEC, 3);
                            if moved >= 0 {
                                let _ = libc::close(err_stream_w_fd);
                                err_stream_w_fd = moved;
                            }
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

                        enter_workload(
                            privilege_policy,
                            Some(monitor_self_pidfd),
                            &workdir_cstr,
                            err_w_fd,
                        );

                        if input.init {
                            run_container_pid1_init(
                                err_w_fd,
                                Some(monitor_self_pidfd),
                                &exec_candidates,
                                &argv_ptrs,
                                &env_ptrs,
                            );
                        }
                        let _ = libc::close(monitor_self_pidfd);

                        exec_container_candidates(
                            &exec_candidates,
                            &argv_ptrs,
                            &env_ptrs,
                            err_w_fd,
                        );
                    }

                    // Child A: report grandchild B's host PID to parent, close CLOEXEC pipe ends
                    // and any inherited descriptors from sibling containers, then wait on grandchild B.
                    let _ = libc::close(monitor_self_pidfd);
                    let _ = libc::close(out_w_fd);
                    let _ = libc::close(err_stream_w_fd);
                    let pid_bytes = (gpid as i32).to_be_bytes();
                    let _ = libc::write(pid_w_fd, pid_bytes.as_ptr().cast(), pid_bytes.len());
                    let _ = libc::close(pid_w_fd);
                    let _ = libc::close(err_w_fd);

                    wait_for_workload(gpid);
                }
            }

            drop(live_mounts);
            drop(other_mounts);
            let merged_dir = pinned_root.merged_dir.clone();
            drop(pinned_root);
            drop(pid_w);
            drop(err_w);
            drop(stdout_w);
            drop(stderr_w);

            // Declared after `reservation` and `guard`, so on any failure path the monitor process
            // tree is killed and reaped BEFORE mounts unmount and BEFORE the slot reservation clears.
            let mut monitor_guard = ChildReapGuard::new(monitor_pid, guard.cgroup_dir.clone());
            // Start draining stdout/stderr immediately so chatty startup/init containers cannot
            // fill the kernel pipe buffer before `start_container_gen` finishes handshaking.
            let log_buffers = Arc::new(Mutex::new(ContainerLogBuffers::new(
                DEFAULT_CONTAINER_LOG_RING_BYTES,
            )));
            let log_reg_id =
                self.log_drainer
                    .register(stdout_r, stderr_r, Arc::clone(&log_buffers))?;
            let mut log_reg_guard = LogRegistrationGuard::new(&self.log_drainer, log_reg_id);
            // Pin a pidfd for our unreaped direct monitor child before any exit can be reaped,
            // enabling event-driven `poll(2)` exit notification without PID-reuse races.
            let monitor_pidfd = pidfd_open_cloexec(monitor_pid).ok();

            let pid_bytes =
                match read_fd_until_eof_outcome(pid_r.as_raw_fd(), 4, Duration::from_secs(10)) {
                    PipeReadOutcome::Eof(bytes) if bytes.len() == 4 => bytes,
                    PipeReadOutcome::TimedOut => {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "timed out waiting for container pid report",
                        ));
                    }
                    PipeReadOutcome::IoError(err) => return Err(err),
                    PipeReadOutcome::Eof(_) => {
                        return Err(io::Error::other(
                            "persistent container monitor closed pid pipe early",
                        ));
                    }
                };

            match read_fd_until_eof_outcome(err_r.as_raw_fd(), 8, Duration::from_secs(10)) {
                PipeReadOutcome::Eof(err_bytes) if err_bytes.is_empty() => {}
                PipeReadOutcome::Eof(err_bytes) => {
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
                PipeReadOutcome::TimedOut => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for container exec confirmation",
                    ));
                }
                PipeReadOutcome::IoError(err) => return Err(err),
            }

            let container_pid =
                i32::from_be_bytes([pid_bytes[0], pid_bytes[1], pid_bytes[2], pid_bytes[3]])
                    as libc::pid_t;
            if container_pid <= 0 {
                return Err(io::Error::other("invalid container pid reported"));
            }

            let (monitor_pidfd, container_pidfd, proc_dir_fd, initial_exit_code) =
                match capture_verified_container_identity_with_monitor_pidfd(
                    monitor_pid,
                    monitor_pidfd.as_ref(),
                    container_pid,
                )? {
                    VerifiedContainerIdentity::Live { pidfd, proc_dir_fd } => {
                        (monitor_pidfd, Some(pidfd), Some(proc_dir_fd), None)
                    }
                    VerifiedContainerIdentity::Exited(code) => {
                        // Monitor has already been reaped; disarm before checking `admission_closed`
                        // so shutdown cleanup cannot signal or double-reap `monitor_pid`.
                        monitor_guard.disarm();
                        (None, None, None, Some(code))
                    }
                };

            let generation = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.admission_closed {
                    // Shutdown raced while starting: drop `monitor_guard` to kill+reap (if still
                    // armed), `guard` to unmount, and `reservation` to clear the slot without
                    // publishing.
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "agent shutting down",
                    ));
                }
                let generation = state.allocate_generation()?;
                monitor_guard.disarm();
                let log_reg_id = log_reg_guard.disarm();
                let (mounts, disarmed_base, cgroup_dir) = guard.disarm();
                let slot = PersistentContainer {
                    template: Some(stream::Template::from_service(input, privilege_policy)),
                    generation,
                    monitor_pid,
                    monitor_pidfd,
                    container_pid,
                    container_pidfd,
                    proc_dir_fd,
                    merged_dir,
                    base_dir: disarmed_base,
                    rw_dir,
                    mounts,
                    cgroup_dir,
                    privilege_policy,
                    env: effective_env,
                    workdir: input.workdir.clone(),
                    log_buffers,
                    log_reg_id,
                    frozen: false,
                    exit_state: match initial_exit_code {
                        Some(code) => MonitorExitState::Exited(code),
                        None => MonitorExitState::Running,
                    },
                    active_execs: 0,
                };
                state
                    .slots
                    .insert(input.id.clone(), ContainerSlot::Active(Box::new(slot)));
                reservation.disarm();
                generation
            };

            let start_us = start_time.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            Ok(ContainerStartGenOutcome {
                pid: container_pid as u32,
                generation,
                erofs_mount_us,
                overlay_mount_us,
                start_us,
            })
        }

        fn wait_container(
            &self,
            id: &str,
            requested_generation: u64,
            timeout_ms: u32,
        ) -> io::Result<ContainerWaitOutcome> {
            if !is_valid_container_id(id)
                || requested_generation == 0
                || !(1..=MAX_CONTAINER_WAIT_TIMEOUT_MS).contains(&timeout_ms)
            {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            let wait_start = Instant::now();
            let deadline = wait_start + Duration::from_millis(u64::from(timeout_ms));

            // Completion-before-subscription and waiter admission under one synchronization
            // boundary; never hold `self.state` across `poll(2)`.
            let (dup_monitor_pidfd, _waiter_guard) = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.admission_closed {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "agent shutting down",
                    ));
                }
                let waiters_full = state.active_waiters >= MAX_CONCURRENT_CONTAINER_WAITERS;
                let dup_pidfd = match state.slots.get_mut(id) {
                    None => return Err(io::Error::from(io::ErrorKind::NotFound)),
                    Some(ContainerSlot::Starting | ContainerSlot::Stopping { .. }) => {
                        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                    }
                    Some(ContainerSlot::Active(ctr)) => {
                        if ctr.generation != requested_generation {
                            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                        }
                        ctr.refresh_exit_status();
                        match ctr.exit_state {
                            MonitorExitState::Exited(code) => {
                                let wait_us =
                                    wait_start.elapsed().as_micros().min(u128::from(u64::MAX))
                                        as u64;
                                return Ok(ContainerWaitOutcome {
                                    exited: true,
                                    exit_code: code,
                                    wait_us,
                                });
                            }
                            MonitorExitState::Unknown => {
                                return Err(io::Error::other(
                                    "container monitor exit status unavailable",
                                ));
                            }
                            MonitorExitState::Running => {}
                        }
                        if waiters_full {
                            return Err(io::Error::from(io::ErrorKind::OutOfMemory));
                        }
                        ctr.monitor_pidfd
                            .as_ref()
                            .and_then(|fd| dup_fd_cloexec(fd).ok())
                    }
                };
                state.active_waiters = state.active_waiters.saturating_add(1);
                self.wake_waiters_test_helper();
                let guard = WaiterSlotGuard {
                    state: &self.state,
                    changed: &self.changed,
                };
                (dup_pidfd, guard)
            };

            let wake_fd = self.shutdown_wake.as_ref().map(ContainerWakePipe::read_fd);
            let mut poll_pidfd_active = dup_monitor_pidfd.is_some();

            loop {
                if self.shutdown_flag.load(Ordering::Acquire) {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "agent shutting down",
                    ));
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if state.admission_closed {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "agent shutting down",
                        ));
                    }
                    let wait_us = wait_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                    return match state.slots.get_mut(id) {
                        Some(ContainerSlot::Active(ctr))
                            if ctr.generation == requested_generation =>
                        {
                            ctr.refresh_exit_status();
                            match ctr.exit_state {
                                MonitorExitState::Exited(code) => Ok(ContainerWaitOutcome {
                                    exited: true,
                                    exit_code: code,
                                    wait_us,
                                }),
                                MonitorExitState::Unknown => Err(io::Error::other(
                                    "container monitor exit status unavailable",
                                )),
                                MonitorExitState::Running => Ok(ContainerWaitOutcome {
                                    exited: false,
                                    exit_code: 0,
                                    wait_us,
                                }),
                            }
                        }
                        Some(_) => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
                        None => Err(io::Error::from(io::ErrorKind::NotFound)),
                    };
                }

                let mut pfds = [
                    libc::pollfd {
                        fd: if poll_pidfd_active {
                            dup_monitor_pidfd.as_ref().map_or(-1, AsRawFd::as_raw_fd)
                        } else {
                            -1
                        },
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake_fd.unwrap_or(-1),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // When backed by both `monitor_pidfd` and `shutdown_wake`, block for the full
                // remaining deadline (zero timer wakeups); otherwise bound fallback poll slices to
                // 5ms so shutdown or exit status is still observed promptly.
                let can_block_full = poll_pidfd_active && wake_fd.is_some();
                let slice_ms = if can_block_full {
                    remaining
                        .as_nanos()
                        .div_ceil(1_000_000)
                        .clamp(1, i32::MAX as u128) as libc::c_int
                } else {
                    remaining
                        .min(Duration::from_millis(5))
                        .as_nanos()
                        .div_ceil(1_000_000)
                        .clamp(1, 5) as libc::c_int
                };
                // SAFETY: `pfds` contains valid owned/negative descriptors for the duration of `poll`.
                let ready = unsafe { libc::poll(pfds.as_mut_ptr(), 2, slice_ms) };
                if ready < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    poll_pidfd_active = false;
                } else if (pfds[0].revents & libc::POLLNVAL) != 0 {
                    poll_pidfd_active = false;
                }

                if self.shutdown_flag.load(Ordering::Acquire)
                    || (pfds[1].revents & libc::POLLIN) != 0
                {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "agent shutting down",
                    ));
                }

                let pidfd_ready = ready > 0
                    && (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0;
                // Re-inspect under `self.state` lock (single authoritative reaper).
                let need_brief_yield = {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if state.admission_closed {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "agent shutting down",
                        ));
                    }
                    match state.slots.get_mut(id) {
                        Some(ContainerSlot::Active(ctr))
                            if ctr.generation == requested_generation =>
                        {
                            ctr.refresh_exit_status();
                            match ctr.exit_state {
                                MonitorExitState::Exited(code) => {
                                    let wait_us =
                                        wait_start.elapsed().as_micros().min(u128::from(u64::MAX))
                                            as u64;
                                    return Ok(ContainerWaitOutcome {
                                        exited: true,
                                        exit_code: code,
                                        wait_us,
                                    });
                                }
                                MonitorExitState::Unknown => {
                                    return Err(io::Error::other(
                                        "container monitor exit status unavailable",
                                    ));
                                }
                                MonitorExitState::Running => pidfd_ready,
                            }
                        }
                        Some(_) => return Err(io::Error::from(io::ErrorKind::AlreadyExists)),
                        None => return Err(io::Error::from(io::ErrorKind::NotFound)),
                    }
                };
                if need_brief_yield {
                    // Handle rare kernel window where pidfd reports POLLIN slightly before
                    // `waitpid(WNOHANG)` reflects exit status without busy-spinning.
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if !rem.is_zero() {
                        thread::sleep(Duration::from_millis(1).min(rem));
                    }
                }
            }
        }

        fn wait_container_ready(
            &self,
            input: &ContainerWaitReadyInput,
        ) -> io::Result<ContainerWaitReadyOutcome> {
            self.wait_container_ready_with_probe(input, |probe_timeout_ms| {
                self.exec_container_inner(
                    &ContainerExecInput {
                        id: input.id.clone(),
                        argv: input.argv.clone(),
                        env: input.env.clone(),
                        workdir: input.workdir.clone(),
                        timeout_ms: probe_timeout_ms,
                        max_output_bytes: 0,
                    },
                    Some(input.generation),
                    None,
                    None,
                )
                .map(|(outcome, _timed_out)| outcome)
            })
        }

        fn exec_container(&self, input: &ContainerExecInput) -> io::Result<ContainerExecOutcome> {
            self.exec_container_inner(input, None, None, None)
                .map(|(outcome, _timed_out)| outcome)
        }

        fn health_probe_container(
            &self,
            input: &ContainerHealthProbeInput,
        ) -> io::Result<ContainerHealthProbeOutcome> {
            self.health_probe_container_cancellable(input, None)
        }

        fn health_probe_container_cancellable(
            &self,
            input: &ContainerHealthProbeInput,
            cancel_peer_fd: Option<libc::c_int>,
        ) -> io::Result<ContainerHealthProbeOutcome> {
            let probe_start = Instant::now();
            if cancel_peer_fd.is_some_and(peer_fd_already_disconnected) {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "container health probe cancelled by peer disconnect",
                ));
            }
            let check_pid1_alive = |ctr: &PersistentContainer| -> Option<bool> {
                let Some(ref pidfd) = ctr.container_pidfd else {
                    return Some(false);
                };
                loop {
                    let mut pfd = libc::pollfd {
                        fd: pidfd.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: Zero-timeout poll on pinned owned `container_pidfd`.
                    let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
                    if rc < 0 {
                        if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        return None;
                    }
                    if rc == 0 {
                        return Some(true);
                    }
                    if (pfd.revents & libc::POLLNVAL) != 0 {
                        return None;
                    }
                    if (pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                        return Some(false);
                    }
                    return None;
                }
            };

            let inspect_after =
                |allow_running: bool| -> io::Result<Option<ContainerHealthProbeOutcome>> {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if state.admission_closed {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "agent shutting down",
                        ));
                    }
                    let Some(slot) = state.slots.get_mut(&input.id) else {
                        return Err(io::Error::from(io::ErrorKind::NotFound));
                    };
                    let ContainerSlot::Active(ctr) = slot else {
                        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                    };
                    if ctr.generation != input.generation {
                        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                    }
                    ctr.refresh_exit_status();
                    match ctr.exit_state {
                        MonitorExitState::Exited(code) => {
                            let exec_us =
                                probe_start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
                            return Ok(Some(ContainerHealthProbeOutcome {
                                exit_code: code,
                                timed_out: false,
                                container_exited: true,
                                exec_us,
                            }));
                        }
                        MonitorExitState::Unknown => {
                            return Err(io::Error::other(
                                "container monitor exit status unavailable",
                            ));
                        }
                        MonitorExitState::Running => {}
                    }
                    if !allow_running {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "container unavailable for health probe",
                        ));
                    }
                    match check_pid1_alive(ctr) {
                        Some(true) => Ok(None),
                        Some(false) => {
                            let dup_monitor = ctr
                                .monitor_pidfd
                                .as_ref()
                                .and_then(|fd| dup_fd_cloexec(fd).ok());
                            drop(state);
                            let settle_deadline = Instant::now() + Duration::from_millis(200);
                            loop {
                                if self.shutdown_flag.load(Ordering::Acquire) {
                                    return Err(io::Error::new(
                                        io::ErrorKind::BrokenPipe,
                                        "agent shutting down",
                                    ));
                                }
                                if cancel_peer_fd.is_some_and(peer_fd_already_disconnected) {
                                    return Err(io::Error::new(
                                        io::ErrorKind::ConnectionAborted,
                                        "container health probe cancelled by peer disconnect",
                                    ));
                                }
                                let mut s = self
                                    .state
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                let Some(ContainerSlot::Active(c)) = s.slots.get_mut(&input.id)
                                else {
                                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                                };
                                if c.generation != input.generation {
                                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                                }
                                c.refresh_exit_status();
                                match c.exit_state {
                                    MonitorExitState::Exited(code) => {
                                        let exec_us = probe_start
                                            .elapsed()
                                            .as_micros()
                                            .min(u128::from(u64::MAX))
                                            as u64;
                                        return Ok(Some(ContainerHealthProbeOutcome {
                                            exit_code: code,
                                            timed_out: false,
                                            container_exited: true,
                                            exec_us,
                                        }));
                                    }
                                    MonitorExitState::Unknown => {
                                        return Err(io::Error::other(
                                            "container monitor exit status unavailable",
                                        ));
                                    }
                                    MonitorExitState::Running => {}
                                }
                                drop(s);
                                let Some(rem) = settle_deadline
                                    .checked_duration_since(Instant::now())
                                    .filter(|d| !d.is_zero())
                                else {
                                    return Err(io::Error::other(
                                        "container PID 1 exited before monitor reported exit code",
                                    ));
                                };
                                let poll_ms = rem.min(Duration::from_millis(10)).as_millis().max(1)
                                    as libc::c_int;
                                if let Some(ref mfd) = dup_monitor {
                                    let mut pfds = [
                                        libc::pollfd {
                                            fd: mfd.as_raw_fd(),
                                            events: libc::POLLIN,
                                            revents: 0,
                                        },
                                        libc::pollfd {
                                            fd: cancel_peer_fd.unwrap_or(-1),
                                            events: libc::POLLIN | libc::POLLRDHUP,
                                            revents: 0,
                                        },
                                    ];
                                    // SAFETY: `pfds` holds live owned/borrowed/negative descriptors.
                                    let _ = unsafe { libc::poll(pfds.as_mut_ptr(), 2, poll_ms) };
                                } else {
                                    thread::sleep(Duration::from_millis(poll_ms as u64));
                                }
                            }
                        }
                        None => Err(io::Error::other(
                            "container PID 1 liveness could not be verified",
                        )),
                    }
                };

            // Pre-check generation and liveness BEFORE forking any probe process.
            if let Some(exited) = inspect_after(true)? {
                return Ok(exited);
            }

            let exec_input = ContainerExecInput {
                id: input.id.clone(),
                argv: input.argv.clone(),
                env: input.env.clone(),
                workdir: input.workdir.clone(),
                timeout_ms: input.timeout_ms,
                max_output_bytes: 0,
            };
            match self.exec_container_inner(
                &exec_input,
                Some(input.generation),
                cancel_peer_fd,
                None,
            ) {
                Ok((outcome, timed_out)) => {
                    if let Some(exited) = inspect_after(true)? {
                        return Ok(exited);
                    }
                    Ok(ContainerHealthProbeOutcome {
                        exit_code: outcome.exit_code,
                        timed_out,
                        container_exited: false,
                        exec_us: outcome.exec_us,
                    })
                }
                Err(err) if err.kind() == io::ErrorKind::ConnectionAborted => Err(err),
                Err(err) if err.kind() == io::ErrorKind::BrokenPipe => {
                    if let Some(exited) = inspect_after(false)? {
                        return Ok(exited);
                    }
                    Err(err)
                }
                Err(err) => Err(err),
            }
        }

        fn logs_container(
            &self,
            id: &str,
            tail_lines: u32,
            max_bytes: u32,
        ) -> io::Result<ContainerLogsOutcome> {
            if !is_valid_container_id(id)
                || tail_lines > MAX_CONTAINER_LOG_TAIL_LINES
                || !(1..=MAX_CONTAINER_OUTPUT_BYTES as u32).contains(&max_bytes)
            {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            let buffers = {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.admission_closed {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "agent shutting down",
                    ));
                }
                match state.slots.get(id) {
                    None => return Err(io::Error::from(io::ErrorKind::NotFound)),
                    Some(ContainerSlot::Starting | ContainerSlot::Stopping { .. }) => {
                        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                    }
                    Some(ContainerSlot::Active(ctr)) => Arc::clone(&ctr.log_buffers),
                }
            };
            self.log_drainer.flush(Duration::from_millis(200));
            let locked = buffers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Ok(locked.snapshot(tail_lines, max_bytes as usize))
        }

        fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut out = Vec::with_capacity(state.slots.len());
            for (id, slot) in state.slots.iter_mut() {
                let ContainerSlot::Active(ctr) = slot else {
                    continue;
                };
                ctr.refresh_exit_status();
                let state_str = if !ctr.exit_state.is_running() {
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
                    state: state_str.to_owned(),
                    exit_code: ctr.exit_state.ps_exit_code(),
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
            self.stop_container_with_signal(id, grace_ms, super::ContainerStopSignal::Term)
        }

        fn stop_container_with_signal(
            &self,
            id: &str,
            grace_ms: u32,
            signal: super::ContainerStopSignal,
        ) -> io::Result<ContainerStopOutcome> {
            self.stop_container_report(id, grace_ms, signal)
                .map(|(outcome, _)| outcome)
        }

        fn stop_container_report(
            &self,
            id: &str,
            grace_ms: u32,
            signal: super::ContainerStopSignal,
        ) -> io::Result<(ContainerStopOutcome, Option<u64>)> {
            let (ctr, had_stopping_slot, stale_preserved_rw, quarantined_rw) = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match state.slots.get(id) {
                    None => (
                        None,
                        false,
                        state.preserved_rw.remove(id),
                        state.quarantined_rw.remove(id),
                    ),
                    Some(ContainerSlot::Starting | ContainerSlot::Stopping { .. }) => {
                        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                    }
                    Some(ContainerSlot::Active(_)) => {
                        let stale = state.preserved_rw.remove(id);
                        let quarantined = state.quarantined_rw.remove(id);
                        let Some(ContainerSlot::Active(ctr)) = state.slots.remove(id) else {
                            return Err(io::Error::from(io::ErrorKind::NotFound));
                        };
                        let had_stopping = if ctr.active_execs > 0 {
                            state.slots.insert(
                                id.to_owned(),
                                ContainerSlot::Stopping {
                                    active_execs: ctr.active_execs,
                                    generation: ctr.generation,
                                },
                            );
                            true
                        } else {
                            false
                        };
                        (Some(*ctr), had_stopping, stale, quarantined)
                    }
                }
            };
            if let Some(old_rw) = stale_preserved_rw {
                cleanup_rw_dir(&old_rw);
                unregister_live_mounts(&self.ns_mount_lock, &[], Some(&old_rw));
            }
            let cleared_quarantine = if let Some(q_rw) = quarantined_rw {
                cleanup_rw_dir(&q_rw);
                unregister_live_mounts(&self.ns_mount_lock, &[], Some(&q_rw));
                true
            } else {
                false
            };
            let Some(ctr) = ctr else {
                if cleared_quarantine {
                    return Ok((
                        ContainerStopOutcome {
                            exit_code: 0,
                            stop_us: 0,
                        },
                        None,
                    ));
                }
                return Err(io::Error::from(io::ErrorKind::NotFound));
            };
            self.finish_stop_container(id, ctr, had_stopping_slot, grace_ms, false, signal)
        }

        fn stop_container_keep_state(
            &self,
            id: &str,
            grace_ms: u32,
        ) -> io::Result<ContainerStopOutcome> {
            self.stop_container_keep_state_with_signal(
                id,
                grace_ms,
                super::ContainerStopSignal::Term,
            )
        }

        fn stop_container_keep_state_with_signal(
            &self,
            id: &str,
            grace_ms: u32,
            signal: super::ContainerStopSignal,
        ) -> io::Result<ContainerStopOutcome> {
            let ctr = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match state.slots.get(id) {
                    None => {
                        if state.quarantined_rw.contains_key(id) {
                            return Err(io::Error::new(
                                io::ErrorKind::WouldBlock,
                                "container writable state is quarantined after failed keep-state stop; destructive stop required",
                            ));
                        }
                        return Err(io::Error::from(io::ErrorKind::NotFound));
                    }
                    Some(ContainerSlot::Starting | ContainerSlot::Stopping { .. }) => {
                        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                    }
                    Some(ContainerSlot::Active(_)) => {
                        let Some(ContainerSlot::Active(ctr)) = state.slots.remove(id) else {
                            return Err(io::Error::from(io::ErrorKind::NotFound));
                        };
                        // Hold a `Stopping` slot until overlay mounts are detached and `rw_dir`
                        // is published into `preserved_rw` so a concurrent `start_container(id)`
                        // cannot race ahead of unmount or miss the preserved writable layer.
                        state.slots.insert(
                            id.to_owned(),
                            ContainerSlot::Stopping {
                                active_execs: ctr.active_execs,
                                generation: ctr.generation,
                            },
                        );
                        *ctr
                    }
                }
            };
            self.finish_stop_container(id, ctr, true, grace_ms, true, signal)
                .map(|(outcome, _)| outcome)
        }

        fn close_admission(&self) {
            self.shutdown_flag.store(true, Ordering::Release);
            if let Some(ref wake) = self.shutdown_wake {
                wake.signal();
            }
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.admission_closed = true;
            self.changed.notify_all();
        }

        fn stop_all_containers(&self) -> bool {
            self.close_admission();
            let settle_deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let (drained, preserved_to_clean): (
                    Vec<(String, PersistentContainer, bool)>,
                    Vec<PathBuf>,
                ) = {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let active_keys: Vec<String> = state
                        .slots
                        .iter()
                        .filter(|(_, v)| matches!(v, ContainerSlot::Active(_)))
                        .map(|(k, _)| k.clone())
                        .collect();
                    let mut out = Vec::with_capacity(active_keys.len());
                    for key in active_keys {
                        if let Some(ContainerSlot::Active(ctr)) = state.slots.remove(&key) {
                            let had_stopping = if ctr.active_execs > 0 {
                                state.slots.insert(
                                    key.clone(),
                                    ContainerSlot::Stopping {
                                        active_execs: ctr.active_execs,
                                        generation: ctr.generation,
                                    },
                                );
                                true
                            } else {
                                false
                            };
                            out.push((key, *ctr, had_stopping));
                        }
                    }
                    let mut retained_rw: Vec<PathBuf> = std::mem::take(&mut state.preserved_rw)
                        .into_values()
                        .collect();
                    retained_rw.extend(std::mem::take(&mut state.quarantined_rw).into_values());
                    (out, retained_rw)
                };

                for (id, ctr, had_stopping) in drained {
                    let _ = self.finish_stop_container(
                        &id,
                        ctr,
                        had_stopping,
                        500,
                        false,
                        super::ContainerStopSignal::Term,
                    );
                }
                for rw_dir in preserved_to_clean {
                    cleanup_rw_dir(&rw_dir);
                    unregister_live_mounts(&self.ns_mount_lock, &[], Some(&rw_dir));
                }

                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let has_active = state
                    .slots
                    .values()
                    .any(|slot| matches!(slot, ContainerSlot::Active(_)));
                let has_retained_rw =
                    !state.preserved_rw.is_empty() || !state.quarantined_rw.is_empty();
                if has_active || has_retained_rw {
                    continue;
                }
                if state.in_flight_starts == 0
                    && state.in_flight_runs == 0
                    && state.active_waiters == 0
                    && state.slots.is_empty()
                {
                    return true;
                }
                let remaining = settle_deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return false;
                }
                let (next, _) = self
                    .changed
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                drop(next);
            }
        }
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn persistent_container_cgroup_layout(
    root: &Path,
    id: &str,
    seq: u64,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let container_dir = root.join(format!("hack-ctr-{id}-{seq}"));
    let init_leaf = container_dir.join("init");
    (container_dir, init_leaf)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn exec_cgroup_leaf_path(container_cgroup: &Path, exec_seq: u64) -> std::path::PathBuf {
    container_cgroup.join(format!("exec-{exec_seq}"))
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn write_existing_cgroup_file(path: &Path, content: &str) -> io::Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().write(true).open(path)?;
    file.write_all(content.as_bytes())
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn setup_cgroup_leaf_under(
    root: &Path,
    prefix: &str,
    id: &str,
    seq: u64,
    max_bytes: Option<u64>,
) -> io::Result<Option<(std::path::PathBuf, std::path::PathBuf)>> {
    if !root.join("cgroup.controllers").exists() {
        if max_bytes.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "cgroup v2 is unavailable to enforce requested memory limit",
            ));
        }
        return Ok(None);
    }
    let _ = write_existing_cgroup_file(&root.join("cgroup.subtree_control"), "+memory\n");
    let leaf = root.join(format!("{prefix}-{id}-{seq}"));
    std::fs::create_dir_all(&leaf)?;
    if let Some(limit) = max_bytes
        && let Err(err) =
            write_existing_cgroup_file(&leaf.join("memory.max"), &format!("{limit}\n"))
    {
        let _ = std::fs::remove_dir(&leaf);
        return Err(err);
    }
    let procs = leaf.join("cgroup.procs");
    Ok(Some((leaf, procs)))
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn setup_persistent_container_cgroup_under(
    root: &Path,
    id: &str,
    seq: u64,
    max_bytes: Option<u64>,
) -> io::Result<Option<(std::path::PathBuf, std::path::PathBuf)>> {
    if !root.join("cgroup.controllers").exists() {
        if max_bytes.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "cgroup v2 is unavailable to enforce requested memory limit",
            ));
        }
        return Ok(None);
    }
    let _ = write_existing_cgroup_file(&root.join("cgroup.subtree_control"), "+memory\n");
    let (container_dir, init_leaf) = persistent_container_cgroup_layout(root, id, seq);
    std::fs::create_dir_all(&container_dir)?;
    if let Some(limit) = max_bytes
        && let Err(err) =
            write_existing_cgroup_file(&container_dir.join("memory.max"), &format!("{limit}\n"))
    {
        let _ = std::fs::remove_dir(&container_dir);
        return Err(err);
    }
    // Best-effort delegate memory accounting to child leaves (`init`, `exec-*`).
    let _ = write_existing_cgroup_file(&container_dir.join("cgroup.subtree_control"), "+memory\n");
    if let Err(err) = std::fs::create_dir_all(&init_leaf) {
        let _ = std::fs::remove_dir(&container_dir);
        return Err(err);
    }
    let procs = init_leaf.join("cgroup.procs");
    Ok(Some((container_dir, procs)))
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn setup_exec_child_cgroup_leaf_under(
    container_cgroup: &Path,
    exec_seq: u64,
) -> io::Result<(std::path::PathBuf, std::path::PathBuf)> {
    let leaf = exec_cgroup_leaf_path(container_cgroup, exec_seq);
    std::fs::create_dir_all(&leaf)?;
    let procs = leaf.join("cgroup.procs");
    Ok((leaf, procs))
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
            fn stop_container_keep_state(
                &self,
                id: &str,
                _grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                if id == "missing" {
                    return Err(io::Error::from(io::ErrorKind::NotFound));
                }
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 650,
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
            init: false,
            mounts: Vec::new(),
            user: None,
            hosts: Vec::new(),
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
        assert_eq!(
            handle_container_stop_keep_state(&rt, "web".into(), 1_000),
            Response::ContainerStopped {
                id: "web".into(),
                exit_code: 0,
                stop_us: 650,
            }
        );
        assert_eq!(
            handle_container_stop_keep_state(&rt, "web".into(), 60_001),
            Response::Invalid {}
        );
        assert_eq!(
            handle_container_stop_keep_state(&rt, "missing".into(), 0),
            Response::Absent {}
        );
    }

    #[test]
    fn prepare_overlay_rw_dirs_preserves_upper_and_resets_work_on_reuse() {
        let dir = std::env::temp_dir().join(format!(
            "hack-vm-agent-rw-reuse-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let (upper, work) = prepare_overlay_rw_dirs(&dir, false).unwrap();
        let data_file = upper.join("var/lib/app/state.txt");
        fs::create_dir_all(data_file.parent().unwrap()).unwrap();
        fs::write(&data_file, b"persisted-across-restart").unwrap();
        let stale_work = work.join("work/stale");
        fs::create_dir_all(stale_work.parent().unwrap()).unwrap();
        fs::write(&stale_work, b"stale").unwrap();

        let (upper2, work2) = prepare_overlay_rw_dirs(&dir, true).unwrap();
        assert_eq!(upper2, upper);
        assert_eq!(work2, work);
        assert_eq!(fs::read(&data_file).unwrap(), b"persisted-across-restart");
        assert!(!stale_work.exists());
        assert!(work2.is_dir());
        assert_eq!(fs::read_dir(&work2).unwrap().count(), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn workload_privilege_policy_defaults_to_fully_unprivileged() {
        let policy = WorkloadPrivilegePolicy::default_unprivileged();
        assert!(policy.is_fully_unprivileged());
        assert_ne!(policy.uid, 0);
        assert_ne!(policy.gid, 0);
    }

    #[cfg(unix)]
    #[test]
    fn pinned_subdir_rejects_symlinks_and_non_directories() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join(format!(
            "hack-vm-agent-pinned-subdir-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let outside = dir.join("outside");
        fs::create_dir_all(&outside).unwrap();
        let root = dir.join("rootfs");
        fs::create_dir_all(&root).unwrap();
        symlink(&outside, root.join("dev")).unwrap();
        fs::write(root.join("proc"), b"not-a-dir").unwrap();

        let root_fd = unix_helpers::open_dir_nofollow_cloexec(&root).unwrap();
        assert!(unix_helpers::ensure_pinned_subdir(root_fd.as_raw_fd(), c"dev").is_err());
        assert!(unix_helpers::ensure_pinned_subdir(root_fd.as_raw_fd(), c"proc").is_err());
        let ok_fd = unix_helpers::ensure_pinned_subdir(root_fd.as_raw_fd(), c"safe").unwrap();
        drop(ok_fd);
        assert!(root.join("safe").is_dir());

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn bounded_drain_caps_work_per_pass_and_preserves_cap() {
        use std::os::fd::{FromRawFd, OwnedFd};

        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let r = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let w = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        let flags = unsafe { libc::fcntl(fds[0], libc::F_GETFL) };
        assert!(unsafe { libc::fcntl(fds[0], libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0);

        let payload = vec![b'x'; 20_000];
        let written = unsafe { libc::write(fds[1], payload.as_ptr().cast(), payload.len()) };
        assert_eq!(written as usize, payload.len());
        drop(w);

        let mut dst = Vec::new();
        let mut closed = false;
        let first_pass =
            unix_helpers::drain_fd_bounded(fds[0], &mut dst, 1_024, 4_096, &mut closed);
        assert_eq!(first_pass, 4_096);
        assert_eq!(dst.len(), 1_024);
        assert!(!closed);

        while !closed {
            let _ = unix_helpers::drain_fd_bounded(fds[0], &mut dst, 1_024, 4_096, &mut closed);
        }
        assert_eq!(dst.len(), 1_024);
        drop(r);
    }

    #[cfg(unix)]
    #[test]
    fn read_fd_until_eof_distinguishes_eof_from_timeout() {
        use std::os::fd::AsRawFd;
        use std::time::Duration;

        // Exercise descriptor churn on Linux without extending the job's
        // critical path. Only the open-writer control waits for a timeout.
        let attempts = if cfg!(target_os = "linux") { 200 } else { 1 };
        for _ in 0..attempts {
            // Use a close-on-exec pipe. Concurrent subprocesses must not keep
            // the writer alive after this test has dropped it.
            let (reader, writer) = io::pipe().unwrap();
            let fd = reader.as_raw_fd();
            let outcome = unix_helpers::read_fd_until_eof_outcome(fd, 16, Duration::from_millis(1));
            assert!(matches!(outcome, unix_helpers::PipeReadOutcome::TimedOut));

            drop(writer);
            let outcome =
                unix_helpers::read_fd_until_eof_outcome(fd, 16, Duration::from_millis(250));
            assert!(matches!(outcome, unix_helpers::PipeReadOutcome::Eof(v) if v.is_empty()));

            // poll ignores negative fds. Use an out-of-range positive fd for
            // POLLNVAL: another thread can reuse a just-closed number immediately.
            let outcome = unix_helpers::read_fd_until_eof_outcome(
                libc::c_int::MAX,
                16,
                Duration::from_millis(250),
            );
            assert!(matches!(
                outcome,
                unix_helpers::PipeReadOutcome::IoError(err) if err.kind() == io::ErrorKind::BrokenPipe
            ));
        }
    }

    #[cfg(unix)]
    #[test]
    fn parses_proc_status_ppid() {
        let status = "Name:\tsh\nState:\tS (sleeping)\nPid:\t1234\nPPid:\t567\n";
        assert_eq!(unix_helpers::parse_proc_ppid(status), Some(567));
        assert_eq!(unix_helpers::parse_proc_ppid("Name:\tsh\n"), None);
    }

    #[cfg(unix)]
    #[test]
    fn child_exited_without_reap_keeps_zombie_pinned_until_waitpid() {
        // Spawn a short-lived child, observe its exit via `WNOWAIT`, and verify the PID is still
        // un-reaped (owned by us) until the final `waitpid`.
        // SAFETY: Immediate `_exit(42)` in forked child performs no unsafe allocations or locks.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            unsafe { libc::_exit(42) };
        }

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !unix_helpers::child_exited_without_reap(pid) {
            assert!(
                std::time::Instant::now() < deadline,
                "child did not exit within deadline"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }

        // Calling a second time must STILL observe the un-reaped zombie (not ECHILD).
        assert!(unix_helpers::child_exited_without_reap(pid));

        // Now perform the single final reap and check exit status.
        let mut status: libc::c_int = 0;
        let reaped = unsafe { libc::waitpid(pid, &mut status, 0) };
        assert_eq!(reaped, pid);
        assert!(libc::WIFEXITED(status));
        assert_eq!(libc::WEXITSTATUS(status), 42);
    }

    #[test]
    fn persistent_container_and_exec_cgroups_share_parent_hierarchy() {
        let root = Path::new("/sys/fs/cgroup");
        let (container_cg, init_leaf) = persistent_container_cgroup_layout(root, "api", 7);
        let exec_1 = exec_cgroup_leaf_path(&container_cg, 8);
        let exec_2 = exec_cgroup_leaf_path(&container_cg, 9);

        assert_eq!(
            container_cg,
            std::path::PathBuf::from("/sys/fs/cgroup/hack-ctr-api-7")
        );
        assert_eq!(init_leaf.parent(), Some(container_cg.as_path()));
        assert_eq!(exec_1.parent(), Some(container_cg.as_path()));
        assert_eq!(exec_2.parent(), Some(container_cg.as_path()));
        assert_ne!(exec_1, init_leaf);
        assert_ne!(exec_1, exec_2);
    }

    #[test]
    fn cgroup_setup_fails_closed_when_memory_limit_or_exec_leaf_cannot_be_applied() {
        let base = std::env::temp_dir().join(format!(
            "hack-agent-cgroup-fail-closed-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        // 1. Missing cgroup v2 (`cgroup.controllers` absent) with an explicit memory limit must fail closed.
        let no_cg = base.join("no-cgroup");
        fs::create_dir_all(&no_cg).unwrap();
        let err = setup_persistent_container_cgroup_under(&no_cg, "api", 1, Some(64 * 1024 * 1024))
            .expect_err("requested memory limit must fail when cgroup v2 is unavailable");
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
        let err_run = setup_cgroup_leaf_under(&no_cg, "hack", "api", 2, Some(64 * 1024 * 1024))
            .expect_err("one-shot memory limit must fail when cgroup v2 is unavailable");
        assert_eq!(err_run.kind(), io::ErrorKind::Unsupported);

        // 2. Present cgroup v2 root where `memory.max` cannot be written (absent/unwritable) must
        //    propagate the error and remove the partial container cgroup directory.
        let fake_cg = base.join("fake-cgroup");
        fs::create_dir_all(&fake_cg).unwrap();
        fs::write(fake_cg.join("cgroup.controllers"), b"memory\n").unwrap();
        let err =
            setup_persistent_container_cgroup_under(&fake_cg, "api", 3, Some(64 * 1024 * 1024))
                .expect_err("unwritable/missing memory.max must fail persistent container setup");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(
            !fake_cg.join("hack-ctr-api-3").exists(),
            "failed persistent cgroup setup must clean up its directory"
        );

        let err_run = setup_cgroup_leaf_under(&fake_cg, "hack", "api", 4, Some(64 * 1024 * 1024))
            .expect_err("unwritable/missing memory.max must fail one-shot container setup");
        assert_eq!(err_run.kind(), io::ErrorKind::NotFound);
        assert!(!fake_cg.join("hack-api-4").exists());

        // 3. When a persistent container has a cgroup directory, failure to create the exec child
        //    leaf must propagate an error rather than falling back to running outside a cgroup.
        let (container_cg, _) = setup_persistent_container_cgroup_under(&fake_cg, "api", 5, None)
            .unwrap()
            .expect("cgroup v2 root creates container parent + init leaf");
        let blocked_exec_leaf = exec_cgroup_leaf_path(&container_cg, 6);
        fs::write(&blocked_exec_leaf, b"not-a-dir").unwrap();
        let exec_err = setup_exec_child_cgroup_leaf_under(&container_cg, 6)
            .expect_err("blocked exec child leaf creation must fail closed");
        assert!(
            exec_err.kind() == io::ErrorKind::AlreadyExists
                || exec_err.kind() == io::ErrorKind::NotADirectory
                || exec_err.raw_os_error() == Some(libc::EEXIST)
                || exec_err.raw_os_error() == Some(libc::ENOTDIR),
            "unexpected exec leaf error: {exec_err}"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn child_cgroup_join_failure_aborts_before_workload_execution() {
        use std::ffi::CString;

        let base = std::env::temp_dir().join(format!(
            "hack-agent-cgroup-join-fail-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let missing_procs = base.join("missing/cgroup.procs");
        let missing_procs_c =
            CString::new(missing_procs.as_os_str().as_encoded_bytes()).expect("valid CString");
        let marker = base.join("workload-must-not-run");
        let marker_c = CString::new(marker.as_os_str().as_encoded_bytes()).expect("valid CString");

        let mut pipe_fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);

        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            unsafe {
                let _ = libc::close(pipe_fds[0]);
                if let Err(errno) = unix_helpers::write_self_to_cgroup_procs(&missing_procs_c) {
                    let buf = errno.to_le_bytes();
                    let _ = libc::write(pipe_fds[1], buf.as_ptr().cast(), buf.len());
                    let _ = libc::close(pipe_fds[1]);
                    libc::_exit(126);
                }
                // Would only run if cgroup join failed to abort the child before workload exec.
                let fd = libc::open(
                    marker_c.as_ptr(),
                    libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
                    0o600,
                );
                if fd >= 0 {
                    let _ = libc::close(fd);
                }
                let _ = libc::close(pipe_fds[1]);
                libc::_exit(0);
            }
        }

        unsafe {
            let _ = libc::close(pipe_fds[1]);
        }
        let mut buf = [0u8; 4];
        let n = unsafe { libc::read(pipe_fds[0], buf.as_mut_ptr().cast(), buf.len()) };
        unsafe {
            let _ = libc::close(pipe_fds[0]);
        }
        let mut status: libc::c_int = 0;
        let reaped = unsafe { libc::waitpid(pid, &mut status, 0) };
        assert_eq!(reaped, pid);
        assert!(libc::WIFEXITED(status));
        assert_eq!(libc::WEXITSTATUS(status), 126);
        assert_eq!(n, 4);
        assert_eq!(i32::from_le_bytes(buf), libc::ENOENT);
        assert!(
            !marker.exists(),
            "workload must never execute after cgroup join failure"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn capture_verified_container_identity_records_fast_exiting_init_container() {
        for expected_code in [0_i32, 42_i32] {
            let mut pipe_fds = [0 as libc::c_int; 2];
            assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);

            let monitor_pid = unsafe { libc::fork() };
            assert!(monitor_pid >= 0, "monitor fork failed");
            if monitor_pid == 0 {
                unsafe {
                    let _ = libc::close(pipe_fds[0]);
                    let gpid = libc::fork();
                    if gpid < 0 {
                        libc::_exit(99);
                    }
                    if gpid == 0 {
                        let _ = libc::close(pipe_fds[1]);
                        libc::_exit(expected_code);
                    }
                    let pid_bytes = (gpid as i32).to_be_bytes();
                    let _ = libc::write(pipe_fds[1], pid_bytes.as_ptr().cast(), pid_bytes.len());
                    let _ = libc::close(pipe_fds[1]);
                    let mut st: libc::c_int = 0;
                    let _ = libc::waitpid(gpid, &mut st, 0);
                    let code = if libc::WIFEXITED(st) {
                        libc::WEXITSTATUS(st)
                    } else {
                        1
                    };
                    libc::_exit(code);
                }
            }

            unsafe {
                let _ = libc::close(pipe_fds[1]);
            }
            let mut buf = [0u8; 4];
            let n = unsafe { libc::read(pipe_fds[0], buf.as_mut_ptr().cast(), buf.len()) };
            unsafe {
                let _ = libc::close(pipe_fds[0]);
            }
            assert_eq!(n, 4);
            let container_pid = i32::from_be_bytes(buf) as libc::pid_t;
            // Give the short-lived grandchild time to exit before identity verification runs,
            // reproducing a fast `wait_for_exit` init command completing before publication.
            std::thread::sleep(std::time::Duration::from_millis(25));

            let identity =
                linux_runtime::capture_verified_container_identity(monitor_pid, container_pid)
                    .expect("already-exited short-lived init container must publish exit status");
            match identity {
                linux_runtime::VerifiedContainerIdentity::Exited(code) => {
                    assert_eq!(code, expected_code);
                }
                linux_runtime::VerifiedContainerIdentity::Live { .. } => {
                    panic!("expected fast-exiting init container to report Exited({expected_code})")
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn snapshot_other_mounts_isolates_earlier_sibling_layers_deepest_first() {
        use std::collections::BTreeSet;
        use std::ffi::CString;
        use std::path::PathBuf;

        let mut live = BTreeSet::new();
        live.insert(PathBuf::from("/run/hack-containers/ctr-db-1/layer-0"));
        live.insert(PathBuf::from("/run/hack-containers/ctr-db-1/merged"));
        live.insert(PathBuf::from("/run/hack-containers/rw-db-1"));
        live.insert(PathBuf::from("/run/hack-containers/ctr-api-2/layer-0"));
        live.insert(PathBuf::from("/run/hack-containers/ctr-api-2/merged"));
        live.insert(PathBuf::from("/run/hack-containers/rw-api-2"));

        let api_mounts = vec![
            CString::new("/run/hack-containers/ctr-api-2/layer-0").unwrap(),
            CString::new("/run/hack-containers/ctr-api-2/merged").unwrap(),
        ];
        let api_rw = PathBuf::from("/run/hack-containers/rw-api-2");

        let others = linux_runtime::snapshot_other_mounts(&live, &api_mounts, Some(&api_rw));
        let other_strs: Vec<&str> = others.iter().map(|c| c.to_str().unwrap()).collect();
        assert_eq!(
            other_strs,
            vec![
                "/run/hack-containers/ctr-db-1/layer-0",
                "/run/hack-containers/ctr-db-1/merged",
                "/run/hack-containers/rw-db-1",
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sibling_mount_isolation_allows_restarting_earlier_overlay_while_later_lives() {
        use std::ffi::CString;

        // Real OverlayFS + CLONE_NEWNS isolation regression runs whenever CAP_SYS_ADMIN/root is
        // available (guest VM and privileged Linux runners); non-root CI still validates the
        // ordering/filtering logic in `snapshot_other_mounts_isolates_earlier_sibling_layers_deepest_first`.
        if unsafe { libc::geteuid() } != 0 {
            return;
        }

        let base =
            std::env::temp_dir().join(format!("hack-agent-sibling-overlay-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let db_lower = base.join("db-lower");
        let db_rw = base.join("rw-db");
        let db_merged = base.join("ctr-db-1/merged");
        let db_merged2 = base.join("ctr-db-2/merged");
        fs::create_dir_all(&db_lower).unwrap();
        fs::create_dir_all(&db_rw).unwrap();
        fs::create_dir_all(&db_merged).unwrap();
        fs::create_dir_all(&db_merged2).unwrap();

        let db_rw_c = CString::new(db_rw.as_os_str().as_encoded_bytes()).unwrap();
        let tmpfs_rc = unsafe {
            libc::mount(
                c"tmpfs".as_ptr(),
                db_rw_c.as_ptr(),
                c"tmpfs".as_ptr(),
                libc::MS_NOSUID | libc::MS_NODEV,
                c"mode=0755".as_ptr().cast(),
            )
        };
        if tmpfs_rc != 0 {
            let err = io::Error::last_os_error();
            let _ = fs::remove_dir_all(&base);
            if matches!(err.raw_os_error(), Some(libc::EPERM | libc::EACCES)) {
                return;
            }
            panic!("tmpfs mount failed unexpectedly: {err}");
        }
        let (upper, work) = prepare_overlay_rw_dirs(&db_rw, false).unwrap();
        let opts = CString::new(format!(
            "lowerdir={},upperdir={},workdir={}",
            db_lower.display(),
            upper.display(),
            work.display()
        ))
        .unwrap();
        let db_merged_c = CString::new(db_merged.as_os_str().as_encoded_bytes()).unwrap();
        let overlay_rc = unsafe {
            libc::mount(
                c"overlay".as_ptr(),
                db_merged_c.as_ptr(),
                c"overlay".as_ptr(),
                libc::MS_NOSUID | libc::MS_NODEV,
                opts.as_ptr().cast(),
            )
        };
        if overlay_rc != 0 {
            let err = io::Error::last_os_error();
            unsafe {
                let _ = libc::umount2(db_rw_c.as_ptr(), libc::MNT_DETACH);
            }
            let _ = fs::remove_dir_all(&base);
            if matches!(
                err.raw_os_error(),
                Some(libc::EPERM | libc::EACCES | libc::ENODEV)
            ) {
                return;
            }
            panic!("overlay mount failed unexpectedly: {err}");
        }
        fs::write(db_merged.join("state.txt"), b"persisted").unwrap();

        // Fork a surviving sibling (`api`) that unshares CLONE_NEWNS and detaches `db`'s mounts.
        let other_mounts = vec![db_merged_c.clone(), db_rw_c.clone()];
        let mut ready_pipe = [0 as libc::c_int; 2];
        let mut hold_pipe = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(ready_pipe.as_mut_ptr()) }, 0);
        assert_eq!(unsafe { libc::pipe(hold_pipe.as_mut_ptr()) }, 0);
        let api_pid = unsafe { libc::fork() };
        assert!(api_pid >= 0);
        if api_pid == 0 {
            unsafe {
                let _ = libc::close(ready_pipe[0]);
                let _ = libc::close(hold_pipe[1]);
                if libc::unshare(libc::CLONE_NEWNS) != 0 {
                    libc::_exit(2);
                }
                if libc::mount(
                    std::ptr::null(),
                    c"/".as_ptr(),
                    std::ptr::null(),
                    libc::MS_REC | libc::MS_PRIVATE,
                    std::ptr::null(),
                ) != 0
                {
                    libc::_exit(3);
                }
                linux_runtime::detach_other_mounts(&other_mounts);
                let _ = libc::write(ready_pipe[1], b"1".as_ptr().cast(), 1);
                let _ = libc::close(ready_pipe[1]);
                let mut b = [0u8; 1];
                let _ = libc::read(hold_pipe[0], b.as_mut_ptr().cast(), 1);
                let _ = libc::close(hold_pipe[0]);
                libc::_exit(0);
            }
        }
        unsafe {
            let _ = libc::close(ready_pipe[1]);
            let _ = libc::close(hold_pipe[0]);
        }
        let mut byte = [0u8; 1];
        assert_eq!(
            unsafe { libc::read(ready_pipe[0], byte.as_mut_ptr().cast(), 1) },
            1
        );
        unsafe {
            let _ = libc::close(ready_pipe[0]);
        }

        // Unmount `db`'s overlay synchronously while `api` stays alive, then remount reusing `upper`.
        let mut db_mounts = vec![db_merged_c];
        let clean =
            linux_runtime::cleanup_mounts_and_dirs(&mut db_mounts, &base.join("ctr-db-1"), None);
        assert!(
            clean,
            "db overlay must unmount synchronously while api lives"
        );

        let (upper2, work2) = prepare_overlay_rw_dirs(&db_rw, true).unwrap();
        let opts2 = CString::new(format!(
            "lowerdir={},upperdir={},workdir={}",
            db_lower.display(),
            upper2.display(),
            work2.display()
        ))
        .unwrap();
        let db_merged2_c = CString::new(db_merged2.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(
            unsafe {
                libc::mount(
                    c"overlay".as_ptr(),
                    db_merged2_c.as_ptr(),
                    c"overlay".as_ptr(),
                    libc::MS_NOSUID | libc::MS_NODEV,
                    opts2.as_ptr().cast(),
                )
            },
            0,
            "reusing db upperdir must not fail with EBUSY while api lives"
        );
        assert_eq!(
            fs::read_to_string(db_merged2.join("state.txt")).unwrap(),
            "persisted"
        );

        // Tear down `api` and clean up mounts.
        unsafe {
            let _ = libc::close(hold_pipe[1]);
            let mut st: libc::c_int = 0;
            let _ = libc::waitpid(api_pid, &mut st, 0);
            let _ = libc::umount2(db_merged2_c.as_ptr(), libc::MNT_DETACH);
            let _ = libc::umount2(db_rw_c.as_ptr(), libc::MNT_DETACH);
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn failed_keep_state_stop_quarantines_container_across_retries_until_destructive_stop() {
        let base =
            std::env::temp_dir().join(format!("hack-agent-quarantine-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let rw_dir = base.join("rw-db");
        let rw_shutdown = base.join("rw-cache");
        fs::create_dir_all(&rw_dir).unwrap();
        fs::create_dir_all(&rw_shutdown).unwrap();

        let runtime = OsContainerRuntime::default();
        {
            let mut state = runtime.state.lock().unwrap();
            state.slots.insert(
                "db".to_owned(),
                linux_runtime::ContainerSlot::Stopping {
                    active_execs: 0,
                    generation: 1,
                },
            );
            let discard = state.record_keep_state_stop("db", rw_dir.clone(), false);
            assert!(discard.is_none());
            assert!(!state.slots.contains_key("db"));
            assert!(!state.preserved_rw.contains_key("db"));
            assert_eq!(state.quarantined_rw.get("db"), Some(&rw_dir));
        }

        // Retrying keep-state stop or starting the quarantined ID must fail closed with Conflict
        // rather than reporting Absent and silently recreating a fresh writable layer.
        assert_eq!(
            handle_container_stop_keep_state(&runtime, "db".to_owned(), 100),
            Response::Conflict {}
        );
        assert_eq!(
            handle_container_start(
                &runtime,
                ContainerStartInput {
                    id: "db".to_owned(),
                    erofs_devices: vec!["/dev/vdb".to_owned()],
                    argv: vec!["/bin/true".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: 0,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
            ),
            Response::Conflict {}
        );
        assert!(rw_dir.exists());

        // An explicit destructive stop clears the quarantine and removes the retained rw_dir.
        assert_eq!(
            handle_container_stop(&runtime, "db".to_owned(), 100),
            Response::ContainerStopped {
                id: "db".to_owned(),
                exit_code: 0,
                stop_us: 0,
            }
        );
        assert!(!rw_dir.exists());
        assert_eq!(
            handle_container_stop_keep_state(&runtime, "db".to_owned(), 100),
            Response::Absent {}
        );

        // Agent shutdown must also drain and clean up any remaining quarantined rw_dir.
        {
            let mut state = runtime.state.lock().unwrap();
            let discard = state.record_keep_state_stop("cache", rw_shutdown.clone(), false);
            assert!(discard.is_none());
        }
        assert!(runtime.stop_all_containers());
        assert!(!rw_shutdown.exists());
        assert!(runtime.state.lock().unwrap().quarantined_rw.is_empty());

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn poll_fd_readable_until_wakes_on_ready_fd_times_out_and_reports_invalid_fd() {
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::time::{Duration, Instant};

        // 1. Ready wakeup via pipe write well before the 2-second deadline.
        let mut fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let read_fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fds[1]) };

        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(8));
            let b = [1u8];
            let _ = unsafe { libc::write(write_fd.as_raw_fd(), b.as_ptr().cast(), 1) };
        });

        let started = Instant::now();
        let outcome = unix_helpers::poll_fd_readable_until(
            read_fd.as_raw_fd(),
            started + Duration::from_secs(2),
        );
        writer.join().unwrap();
        assert!(
            matches!(outcome, unix_helpers::FdPollOutcome::Ready),
            "expected Ready on readable pipe, got {outcome:?}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "event-driven poll took too long: {:?}",
            started.elapsed()
        );

        // Drain the written byte so the pipe is idle again, then verify timeout.
        let mut sink = [0u8; 4];
        let _ = unsafe { libc::read(read_fd.as_raw_fd(), sink.as_mut_ptr().cast(), sink.len()) };
        // Keep a write end open via a fresh pipe to test genuine timeout (no EOF/POLLHUP).
        let mut idle_fds = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(idle_fds.as_mut_ptr()) }, 0);
        let idle_r = unsafe { std::os::fd::OwnedFd::from_raw_fd(idle_fds[0]) };
        let _idle_w = unsafe { std::os::fd::OwnedFd::from_raw_fd(idle_fds[1]) };
        let timeout_outcome = unix_helpers::poll_fd_readable_until(
            idle_r.as_raw_fd(),
            Instant::now() + Duration::from_millis(15),
        );
        assert!(
            matches!(timeout_outcome, unix_helpers::FdPollOutcome::TimedOut),
            "expected TimedOut on idle pipe, got {timeout_outcome:?}"
        );

        // 3. Guaranteed-invalid descriptor reports Error(EBADF) via POLLNVAL without racing
        // parallel test threads over recently closed fd numbers.
        drop(read_fd);
        let err_outcome = unix_helpers::poll_fd_readable_until(
            1_048_576,
            Instant::now() + Duration::from_millis(50),
        );
        match err_outcome {
            unix_helpers::FdPollOutcome::Error(err) => {
                assert_eq!(err.raw_os_error(), Some(libc::EBADF));
            }
            other => panic!("expected EBADF on invalid fd, got {other:?}"),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn monitor_close_inherited_fds_drops_parent_pidfds() {
        use std::os::fd::{AsRawFd, FromRawFd};

        // Keep an open pidfd for our own process in the parent to verify the forked monitor
        // closes inherited descriptors >= 3 before waiting.
        let parent_pidfd =
            linux_runtime::pidfd_open_cloexec(unsafe { libc::getpid() }).expect("pidfd_open self");
        assert!(parent_pidfd.as_raw_fd() >= 3);

        let mut done_fds = [0 as libc::c_int; 2];
        assert_eq!(
            unsafe { libc::pipe2(done_fds.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let done_r = unsafe { std::os::fd::OwnedFd::from_raw_fd(done_fds[0]) };
        let done_w = unsafe { std::os::fd::OwnedFd::from_raw_fd(done_fds[1]) };

        let monitor_pid = unsafe { libc::fork() };
        assert!(monitor_pid >= 0, "fork failed");
        if monitor_pid == 0 {
            unsafe {
                let _ = libc::prctl(
                    libc::PR_SET_PDEATHSIG,
                    libc::SIGKILL as libc::c_ulong,
                    0,
                    0,
                    0,
                );
                // Move completion pipe to fd 0 so `close_inherited_fds_from(3)` closes every fd >= 3
                // (including `parent_pidfd` and `done_r`) before signaling completion.
                if libc::dup2(done_w.as_raw_fd(), 0) < 0 {
                    libc::_exit(91);
                }
                linux_runtime::close_inherited_fds_from(3);
                let ok = *b"k";
                let _ = libc::write(0, ok.as_ptr().cast(), 1);
                let _ = libc::close(0);
                loop {
                    libc::pause();
                }
            }
        }
        drop(done_w);

        let mut ack = [0u8; 1];
        let n = unsafe { libc::read(done_r.as_raw_fd(), ack.as_mut_ptr().cast(), 1) };
        assert_eq!(n, 1);
        assert_eq!(ack[0], b'k');

        let open_fds: Vec<i32> = fs::read_dir(format!("/proc/{monitor_pid}/fd"))
            .expect("read /proc/<monitor>/fd")
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_string_lossy().parse::<i32>().ok())
            .collect();
        assert!(
            open_fds.iter().all(|&fd| fd < 3),
            "monitor retained inherited descriptors >= 3: {open_fds:?} (parent_pidfd={})",
            parent_pidfd.as_raw_fd()
        );

        unsafe {
            let _ = libc::kill(monitor_pid, libc::SIGKILL);
            let mut st: libc::c_int = 0;
            let _ = libc::waitpid(monitor_pid, &mut st, 0);
        }
        drop(parent_pidfd);
    }

    #[test]
    fn shared_erofs_registry_mounts_once_single_flights_recovers_and_rejects_drift() {
        use std::collections::BTreeMap;
        use std::path::PathBuf;
        use std::sync::{
            Arc, Barrier, Condvar, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };
        use std::time::Duration;

        #[derive(Default)]
        struct FakeErofsBackend {
            devices: Mutex<BTreeMap<String, BlockDeviceIdentity>>,
            mounts: Mutex<BTreeMap<PathBuf, MountDirIdentity>>,
            events: Mutex<Vec<String>>,
            mount_calls: AtomicUsize,
            unmount_calls: AtomicUsize,
            fail_next_mount: AtomicBool,
            fail_next_inspect_mount: AtomicBool,
            panic_next_inspect_mount: AtomicBool,
            fail_next_unmount: AtomicBool,
            swap_device_during_mount: AtomicBool,
            mount_delay_ms: AtomicUsize,
            // Deterministic gate: `(gated, entered)` under a single mutex for `mount_cond`.
            mount_gate: Mutex<(bool, bool)>,
            mount_cond: Condvar,
        }

        impl FakeErofsBackend {
            fn set_device(&self, dev: &str, id: BlockDeviceIdentity) {
                self.devices.lock().unwrap().insert(dev.to_owned(), id);
            }

            fn arm_mount_gate(&self) {
                *self.mount_gate.lock().unwrap() = (true, false);
            }

            fn wait_until_mount_entered(&self) {
                let mut state = self.mount_gate.lock().unwrap();
                while !state.1 {
                    state = self.mount_cond.wait(state).unwrap();
                }
            }

            fn release_mount_gate(&self) {
                let mut state = self.mount_gate.lock().unwrap();
                state.0 = false;
                self.mount_cond.notify_all();
            }
        }

        impl ErofsMountBackend for FakeErofsBackend {
            fn inspect_block_device(&self, dev_path: &str) -> io::Result<BlockDeviceIdentity> {
                self.devices
                    .lock()
                    .unwrap()
                    .get(dev_path)
                    .copied()
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
            }

            fn inspect_mount_dir(&self, mount_path: &Path) -> io::Result<MountDirIdentity> {
                if self.panic_next_inspect_mount.swap(false, Ordering::SeqCst) {
                    panic!("injected panic after mount before publication");
                }
                if self.fail_next_inspect_mount.swap(false, Ordering::SeqCst) {
                    return Err(io::Error::other("injected inspect_mount_dir failure"));
                }
                self.mounts
                    .lock()
                    .unwrap()
                    .get(mount_path)
                    .copied()
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
            }

            fn mount_readonly(&self, dev_path: &str, mount_path: &Path) -> io::Result<()> {
                let n = self.mount_calls.fetch_add(1, Ordering::SeqCst) + 1;
                self.events
                    .lock()
                    .unwrap()
                    .push(format!("mount_start:{n}:{dev_path}"));
                {
                    let mut state = self.mount_gate.lock().unwrap();
                    state.1 = true;
                    self.mount_cond.notify_all();
                    while state.0 {
                        state = self.mount_cond.wait(state).unwrap();
                    }
                }
                let delay = self.mount_delay_ms.load(Ordering::SeqCst);
                if delay > 0 {
                    std::thread::sleep(Duration::from_millis(delay as u64));
                }
                if self.fail_next_mount.swap(false, Ordering::SeqCst) {
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, "injected"));
                }
                // Detect any stacked mount onto an already-mounted target.
                let mut mounts = self.mounts.lock().unwrap();
                assert!(
                    !mounts.contains_key(mount_path),
                    "must never stack a duplicate mount at {}",
                    mount_path.display()
                );
                let id = MountDirIdentity {
                    dev: 100 + n as u64,
                    ino: 2,
                };
                mounts.insert(mount_path.to_path_buf(), id);
                drop(mounts);
                if self.swap_device_during_mount.swap(false, Ordering::SeqCst) {
                    self.devices.lock().unwrap().insert(
                        dev_path.to_owned(),
                        BlockDeviceIdentity {
                            dev: 99,
                            ino: 999,
                            rdev: 9999,
                        },
                    );
                }
                Ok(())
            }

            fn unmount_failed(&self, mount_path: &Path) -> io::Result<()> {
                let n = self.unmount_calls.fetch_add(1, Ordering::SeqCst) + 1;
                if self.fail_next_unmount.swap(false, Ordering::SeqCst) {
                    return Err(io::Error::other("injected EBUSY"));
                }
                self.mounts.lock().unwrap().remove(mount_path);
                self.events
                    .lock()
                    .unwrap()
                    .push(format!("unmount_done:{n}:{}", mount_path.display()));
                Ok(())
            }
        }

        struct SharedBackend(Arc<FakeErofsBackend>);
        impl ErofsMountBackend for SharedBackend {
            fn inspect_block_device(&self, dev_path: &str) -> io::Result<BlockDeviceIdentity> {
                self.0.inspect_block_device(dev_path)
            }
            fn inspect_mount_dir(&self, mount_path: &Path) -> io::Result<MountDirIdentity> {
                self.0.inspect_mount_dir(mount_path)
            }
            fn mount_readonly(&self, dev_path: &str, mount_path: &Path) -> io::Result<()> {
                self.0.mount_readonly(dev_path, mount_path)
            }
            fn unmount_failed(&self, mount_path: &Path) -> io::Result<()> {
                self.0.unmount_failed(mount_path)
            }
        }

        // 1. Reuse & layer order preservation across repeated resolutions.
        let backend = Arc::new(FakeErofsBackend::default());
        backend.set_device(
            "/dev/vdb",
            BlockDeviceIdentity {
                dev: 5,
                ino: 10,
                rdev: 0xFE10,
            },
        );
        backend.set_device(
            "/dev/vdc",
            BlockDeviceIdentity {
                dev: 5,
                ino: 11,
                rdev: 0xFE20,
            },
        );

        let reg = Arc::new(SharedErofsRegistry::new(
            PathBuf::from("/run/hack-erofs"),
            SharedBackend(Arc::clone(&backend)),
        ));

        // Failed mount_readonly must not cache failure, wedge the slot, or invoke unmount_failed.
        backend.fail_next_mount.store(true, Ordering::SeqCst);
        let err = reg
            .resolve_lower_dirs(&["/dev/vdb".to_owned()])
            .expect_err("injected failure must propagate");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(backend.mount_calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.unmount_calls.load(Ordering::SeqCst), 0);

        // 2. Single-flight: 4 concurrent callers racing on `/dev/vdb` mount exactly once.
        backend.mount_delay_ms.store(15, Ordering::SeqCst);
        let barrier = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let r = Arc::clone(&reg);
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                r.resolve_lower_dirs(&["/dev/vdb".to_owned()])
            }));
        }
        for h in handles {
            let paths = h.join().unwrap().unwrap();
            assert_eq!(paths, vec![PathBuf::from("/run/hack-erofs/vdb")]);
        }
        assert_eq!(
            backend.mount_calls.load(Ordering::SeqCst),
            2,
            "4 concurrent callers must share 1 mount call (plus 1 earlier injected failure)"
        );
        backend.mount_delay_ms.store(0, Ordering::SeqCst);

        // 3. Multi-layer order `[vdc, vdb]` mounts only `vdc` and preserves exact order.
        let ordered = reg
            .resolve_lower_dirs(&["/dev/vdc".to_owned(), "/dev/vdb".to_owned()])
            .unwrap();
        assert_eq!(
            ordered,
            vec![
                PathBuf::from("/run/hack-erofs/vdc"),
                PathBuf::from("/run/hack-erofs/vdb"),
            ]
        );
        assert_eq!(backend.mount_calls.load(Ordering::SeqCst), 3);

        // 4. Rejects invalid device paths fail-closed.
        let invalid = reg
            .resolve_lower_dirs(&["/dev/../etc/passwd".to_owned()])
            .expect_err("invalid device path must fail");
        assert_eq!(invalid.kind(), io::ErrorKind::InvalidInput);

        // 5. P1-1: Successful mount followed by failed inspect_mount_dir rolls back kernel mount
        //    so a retry succeeds cleanly without stacking duplicate mounts.
        backend.set_device(
            "/dev/vdd",
            BlockDeviceIdentity {
                dev: 5,
                ino: 12,
                rdev: 0xFE30,
            },
        );
        backend
            .fail_next_inspect_mount
            .store(true, Ordering::SeqCst);
        let insp_err = reg
            .resolve_lower_dirs(&["/dev/vdd".to_owned()])
            .expect_err("failed inspect_mount_dir must fail resolution");
        assert_eq!(insp_err.kind(), io::ErrorKind::Other);
        assert_eq!(backend.unmount_calls.load(Ordering::SeqCst), 1);
        assert!(
            !backend
                .mounts
                .lock()
                .unwrap()
                .contains_key(&PathBuf::from("/run/hack-erofs/vdd")),
            "failed post-mount inspection must roll back installed mount"
        );
        let retry_ok = reg.resolve_lower_dirs(&["/dev/vdd".to_owned()]).unwrap();
        assert_eq!(retry_ok, vec![PathBuf::from("/run/hack-erofs/vdd")]);

        // 6. P1-1: Failed post-mount validation with unsuccessful rollback quarantines target so
        //    retries fail closed without stacking duplicate mounts.
        backend.set_device(
            "/dev/vde",
            BlockDeviceIdentity {
                dev: 5,
                ino: 13,
                rdev: 0xFE40,
            },
        );
        backend
            .swap_device_during_mount
            .store(true, Ordering::SeqCst);
        backend.fail_next_unmount.store(true, Ordering::SeqCst);
        let mount_calls_before = backend.mount_calls.load(Ordering::SeqCst);
        let swap_err = reg
            .resolve_lower_dirs(&["/dev/vde".to_owned()])
            .expect_err("mid-mount device swap must refuse");
        assert_eq!(swap_err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            backend.mount_calls.load(Ordering::SeqCst),
            mount_calls_before + 1
        );
        let quarantined_err = reg
            .resolve_lower_dirs(&["/dev/vde".to_owned()])
            .expect_err("failed rollback must quarantine target against retries");
        assert_eq!(quarantined_err.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(
            backend.mount_calls.load(Ordering::SeqCst),
            mount_calls_before + 1,
            "quarantined target must never invoke mount_readonly again"
        );

        // 7. Post-mount block-device drift fails closed on cache hit.
        backend.set_device(
            "/dev/vdb",
            BlockDeviceIdentity {
                dev: 5,
                ino: 999,
                rdev: 0xFE10,
            },
        );
        let drift_err = reg
            .resolve_lower_dirs(&["/dev/vdb".to_owned()])
            .expect_err("device drift must refuse cache hit");
        assert_eq!(drift_err.kind(), io::ErrorKind::InvalidData);

        // 8. Mountpoint identity drift fails closed on cache hit.
        backend.mounts.lock().unwrap().insert(
            PathBuf::from("/run/hack-erofs/vdc"),
            MountDirIdentity { dev: 777, ino: 777 },
        );
        let mnt_drift_err = reg
            .resolve_lower_dirs(&["/dev/vdc".to_owned()])
            .expect_err("mountpoint drift must refuse cache hit");
        assert_eq!(mnt_drift_err.kind(), io::ErrorKind::InvalidData);

        // 9. P2-3: Deterministic concurrent failure wakeup + cleanup-before-replacement ordering.
        backend.events.lock().unwrap().clear();
        backend.set_device(
            "/dev/vdf",
            BlockDeviceIdentity {
                dev: 5,
                ino: 14,
                rdev: 0xFE50,
            },
        );
        backend.arm_mount_gate();
        backend
            .fail_next_inspect_mount
            .store(true, Ordering::SeqCst);
        let r_owner = Arc::clone(&reg);
        let owner_handle =
            std::thread::spawn(move || r_owner.resolve_lower_dirs(&["/dev/vdf".to_owned()]));
        backend.wait_until_mount_entered();

        let mut waiter_handles = Vec::new();
        for _ in 0..3 {
            let r_w = Arc::clone(&reg);
            waiter_handles.push(std::thread::spawn(move || {
                r_w.resolve_lower_dirs(&["/dev/vdf".to_owned()])
            }));
        }
        // Deterministically wait until all 3 waiters are blocked in `Condvar::wait`.
        reg.wait_until_blocked_waiters(3);
        let mounts_before_vdf = backend.mount_calls.load(Ordering::SeqCst);
        backend.release_mount_gate();

        let owner_res = owner_handle.join().unwrap();
        assert!(owner_res.is_err(), "failing initial owner must return Err");
        for wh in waiter_handles {
            assert_eq!(
                wh.join().unwrap().unwrap(),
                vec![PathBuf::from("/run/hack-erofs/vdf")]
            );
        }
        assert_eq!(
            backend.mount_calls.load(Ordering::SeqCst),
            mounts_before_vdf + 1,
            "exactly one replacement owner must mount after initial owner rollback"
        );
        let evs = backend.events.lock().unwrap().clone();
        let unmount_idx = evs
            .iter()
            .position(|e| e.contains("unmount_done:") && e.contains("/run/hack-erofs/vdf"))
            .expect("rollback unmount_done event recorded");
        let second_mount_idx = evs
            .iter()
            .rposition(|e| e.starts_with("mount_start:") && e.ends_with(":/dev/vdf"))
            .expect("replacement mount event recorded");
        assert!(
            unmount_idx < second_mount_idx,
            "rollback unmount completion must precede replacement mounting: {evs:?}"
        );

        // 10. P1-1 & P2-3: Panic after mount acquisition rolls back mount and wakes waiter.
        backend.set_device(
            "/dev/vdg",
            BlockDeviceIdentity {
                dev: 5,
                ino: 15,
                rdev: 0xFE60,
            },
        );
        backend.arm_mount_gate();
        backend
            .panic_next_inspect_mount
            .store(true, Ordering::SeqCst);
        let r_panic = Arc::clone(&reg);
        let panic_handle = std::thread::spawn(move || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                r_panic.resolve_lower_dirs(&["/dev/vdg".to_owned()])
            }))
        });
        backend.wait_until_mount_entered();
        let r_wait_panic = Arc::clone(&reg);
        let waiter_after_panic =
            std::thread::spawn(move || r_wait_panic.resolve_lower_dirs(&["/dev/vdg".to_owned()]));
        reg.wait_until_blocked_waiters(1);
        backend.release_mount_gate();

        assert!(
            panic_handle.join().unwrap().is_err(),
            "owner thread must panic as injected"
        );
        assert_eq!(
            waiter_after_panic.join().unwrap().unwrap(),
            vec![PathBuf::from("/run/hack-erofs/vdg")],
            "waiter must wake after owner panic rollback and mount cleanly"
        );

        // 11. P2-1: Deterministic stale-waiter test — waiter must not capture pre-wait device
        //     identity and must fail closed when live device identity drifts before wakeup.
        struct DriftOnThirdInspect {
            calls: AtomicUsize,
            mount_gate: Mutex<(bool, bool)>,
            cond: Condvar,
        }
        impl ErofsMountBackend for DriftOnThirdInspect {
            fn inspect_block_device(&self, _dev_path: &str) -> io::Result<BlockDeviceIdentity> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                if n <= 2 {
                    Ok(BlockDeviceIdentity {
                        dev: 7,
                        ino: 70,
                        rdev: 0xFE80,
                    })
                } else {
                    Ok(BlockDeviceIdentity {
                        dev: 7,
                        ino: 999,
                        rdev: 0xFE80,
                    })
                }
            }
            fn inspect_mount_dir(&self, _mount_path: &Path) -> io::Result<MountDirIdentity> {
                Ok(MountDirIdentity { dev: 200, ino: 2 })
            }
            fn mount_readonly(&self, _dev_path: &str, _mount_path: &Path) -> io::Result<()> {
                let mut state = self.mount_gate.lock().unwrap();
                state.1 = true;
                self.cond.notify_all();
                while state.0 {
                    state = self.cond.wait(state).unwrap();
                }
                Ok(())
            }
            fn unmount_failed(&self, _mount_path: &Path) -> io::Result<()> {
                Ok(())
            }
        }
        let drift_backend = Arc::new(DriftOnThirdInspect {
            calls: AtomicUsize::new(0),
            mount_gate: Mutex::new((true, false)),
            cond: Condvar::new(),
        });
        struct SharedDrift(Arc<DriftOnThirdInspect>);
        impl ErofsMountBackend for SharedDrift {
            fn inspect_block_device(&self, d: &str) -> io::Result<BlockDeviceIdentity> {
                self.0.inspect_block_device(d)
            }
            fn inspect_mount_dir(&self, p: &Path) -> io::Result<MountDirIdentity> {
                self.0.inspect_mount_dir(p)
            }
            fn mount_readonly(&self, d: &str, p: &Path) -> io::Result<()> {
                self.0.mount_readonly(d, p)
            }
            fn unmount_failed(&self, p: &Path) -> io::Result<()> {
                self.0.unmount_failed(p)
            }
        }
        let drift_reg = Arc::new(SharedErofsRegistry::new(
            PathBuf::from("/run/hack-erofs"),
            SharedDrift(Arc::clone(&drift_backend)),
        ));
        let r_a = Arc::clone(&drift_reg);
        let a_handle = std::thread::spawn(move || r_a.resolve_lower_dirs(&["/dev/vdi".to_owned()]));
        {
            let mut state = drift_backend.mount_gate.lock().unwrap();
            while !state.1 {
                state = drift_backend.cond.wait(state).unwrap();
            }
        }
        // Caller B enters while slot is `Mounting`; wait deterministically until B is blocked.
        let r_b = Arc::clone(&drift_reg);
        let b_handle = std::thread::spawn(move || r_b.resolve_lower_dirs(&["/dev/vdi".to_owned()]));
        drift_reg.wait_until_blocked_waiters(1);
        assert_eq!(
            drift_backend.calls.load(Ordering::SeqCst),
            1,
            "waiter must not capture stale pre-wait device identity before waking"
        );
        drift_backend.mount_gate.lock().unwrap().0 = false;
        drift_backend.cond.notify_all();
        assert_eq!(
            a_handle.join().unwrap().unwrap(),
            vec![PathBuf::from("/run/hack-erofs/vdi")]
        );
        let b_err = b_handle
            .join()
            .unwrap()
            .expect_err("waiter must fail closed when device identity drifts before wakeup");
        assert_eq!(b_err.kind(), io::ErrorKind::InvalidData);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn terminate_persistent_container_reaps_via_monitor_pidfd_and_escalates_after_grace() {
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::time::{Duration, Instant};

        fn spawn_monitor_and_pid1(ignore_sigterm: bool) -> (libc::pid_t, libc::pid_t) {
            spawn_test_pair(ignore_sigterm, false)
        }

        fn spawn_test_pair(
            ignore_sigterm: bool,
            delay_monitor: bool,
        ) -> (libc::pid_t, libc::pid_t) {
            let mut pid_fds = [0 as libc::c_int; 2];
            assert_eq!(
                unsafe { libc::pipe2(pid_fds.as_mut_ptr(), libc::O_CLOEXEC) },
                0
            );
            let pid_r = unsafe { std::os::fd::OwnedFd::from_raw_fd(pid_fds[0]) };
            let pid_w = unsafe { std::os::fd::OwnedFd::from_raw_fd(pid_fds[1]) };

            let mut ready_fds = [0 as libc::c_int; 2];
            assert_eq!(
                unsafe { libc::pipe2(ready_fds.as_mut_ptr(), libc::O_CLOEXEC) },
                0
            );
            let ready_r = unsafe { std::os::fd::OwnedFd::from_raw_fd(ready_fds[0]) };
            let ready_w = unsafe { std::os::fd::OwnedFd::from_raw_fd(ready_fds[1]) };

            let monitor_pid = unsafe { libc::fork() };
            assert!(monitor_pid >= 0, "monitor fork failed");
            if monitor_pid == 0 {
                unsafe {
                    let _ = libc::setpgid(0, 0);
                    let _ = libc::close(pid_r.as_raw_fd());
                    let _ = libc::close(ready_r.as_raw_fd());
                    let child = libc::fork();
                    if child < 0 {
                        let _ = libc::close(pid_w.as_raw_fd());
                        let _ = libc::close(ready_w.as_raw_fd());
                        libc::_exit(126);
                    }
                    if child == 0 {
                        let _ = libc::close(pid_w.as_raw_fd());
                        let _ = libc::prctl(
                            libc::PR_SET_PDEATHSIG,
                            libc::SIGKILL as libc::c_ulong,
                            0,
                            0,
                            0,
                        );
                        if ignore_sigterm {
                            let _ = libc::signal(libc::SIGTERM, libc::SIG_IGN);
                        } else {
                            let _ = libc::signal(libc::SIGTERM, libc::SIG_DFL);
                        }
                        let ok = [1u8];
                        let _ = libc::write(ready_w.as_raw_fd(), ok.as_ptr().cast(), 1);
                        let _ = libc::close(ready_w.as_raw_fd());
                        loop {
                            libc::pause();
                        }
                    }
                    let _ = libc::close(ready_w.as_raw_fd());
                    let bytes = (child as i32).to_be_bytes();
                    let _ = libc::write(pid_w.as_raw_fd(), bytes.as_ptr().cast(), bytes.len());
                    let _ = libc::close(pid_w.as_raw_fd());
                    linux_runtime::close_inherited_fds_from(3);
                    let mut st: libc::c_int = 0;
                    loop {
                        let rc = libc::waitpid(child, &mut st, 0);
                        if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
                        {
                            continue;
                        }
                        break;
                    }
                    if delay_monitor {
                        // Deliberately keep the monitor alive after it reaps PID 1.
                        loop {
                            libc::pause();
                        }
                    }
                    let code = if libc::WIFEXITED(st) {
                        libc::WEXITSTATUS(st)
                    } else if libc::WIFSIGNALED(st) {
                        128 + libc::WTERMSIG(st)
                    } else {
                        1
                    };
                    libc::_exit(code);
                }
            }
            drop(pid_w);
            drop(ready_w);
            let mut buf = [0u8; 4];
            let mut read_total = 0usize;
            while read_total < 4 {
                let n = unsafe {
                    libc::read(
                        pid_r.as_raw_fd(),
                        buf[read_total..].as_mut_ptr().cast(),
                        4 - read_total,
                    )
                };
                assert!(n > 0, "expected 4-byte child pid");
                read_total += n as usize;
            }
            let child_pid = i32::from_be_bytes(buf) as libc::pid_t;
            // Synchronize strictly on the child's post-signal-disposition ready byte (no sleep).
            let mut ready = [0u8; 1];
            let ready_n = unsafe { libc::read(ready_r.as_raw_fd(), ready.as_mut_ptr().cast(), 1) };
            assert_eq!(
                ready_n, 1,
                "child must signal ready after installing SIGTERM"
            );
            (monitor_pid, child_pid)
        }

        // Case 1: Graceful SIGTERM via mandatory monitor_pidfd wakes and reaps cleanly with exit 143.
        let (mon1, child1) = spawn_monitor_and_pid1(false);
        let mon1_pidfd =
            linux_runtime::pidfd_open_cloexec(mon1).expect("Linux kernel must support pidfd_open");
        let child1_pidfd = linux_runtime::pidfd_open_cloexec(child1)
            .expect("Linux kernel must support pidfd_open for child");
        let mut ctr1 = linux_runtime::PersistentContainer::new_for_test(
            mon1,
            Some(mon1_pidfd),
            child1,
            Some(child1_pidfd),
        );
        let started = Instant::now();
        assert_eq!(
            linux_runtime::terminate_persistent_container(&mut ctr1, 2_000),
            None
        );
        assert_eq!(ctr1.exit_code_for_test(), Some(128 + libc::SIGTERM));
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "graceful pidfd stop should not wait for grace timeout: {:?}",
            started.elapsed()
        );
        let mut st: libc::c_int = 0;
        let rc = unsafe { libc::waitpid(mon1, &mut st, libc::WNOHANG) };
        assert_eq!(rc, -1);
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );

        // A stuck monitor may itself be killed after a timely PID 1 exit.
        // Its 137 status is not evidence of a service timeout.
        let (monitor, child) = spawn_test_pair(false, true);
        let mut delayed = linux_runtime::PersistentContainer::new_for_test(
            monitor,
            Some(linux_runtime::pidfd_open_cloexec(monitor).unwrap()),
            child,
            Some(linux_runtime::pidfd_open_cloexec(child).unwrap()),
        );
        let timeout = linux_runtime::terminate_persistent_container(&mut delayed, 500);
        assert_eq!(delayed.exit_code_for_test(), Some(128 + libc::SIGKILL));
        assert_eq!(timeout, None);

        // Case 2: Child ignoring SIGTERM waits out full grace_ms then escalates to SIGKILL (137).
        let (mon2, child2) = spawn_monitor_and_pid1(true);
        let mon2_pidfd =
            linux_runtime::pidfd_open_cloexec(mon2).expect("Linux kernel must support pidfd_open");
        let child2_pidfd = linux_runtime::pidfd_open_cloexec(child2)
            .expect("Linux kernel must support pidfd_open for child");
        let mut ctr2 = linux_runtime::PersistentContainer::new_for_test(
            mon2,
            Some(mon2_pidfd),
            child2,
            Some(child2_pidfd),
        );
        let started2 = Instant::now();
        assert!(
            linux_runtime::terminate_persistent_container(&mut ctr2, 35).is_some_and(|ms| ms >= 35)
        );
        assert!(
            started2.elapsed() >= Duration::from_millis(35),
            "must honor full 35ms grace window before SIGKILL escalation: {:?}",
            started2.elapsed()
        );
        assert_eq!(ctr2.exit_code_for_test(), Some(128 + libc::SIGKILL));

        // Case 3: Graceful SIGTERM fallback when `monitor_pidfd` is unavailable (`None`).
        let (mon3, child3) = spawn_monitor_and_pid1(false);
        let child3_pidfd = linux_runtime::pidfd_open_cloexec(child3)
            .expect("Linux kernel must support pidfd_open for child");
        let mut ctr3 = linux_runtime::PersistentContainer::new_for_test(
            mon3,
            None,
            child3,
            Some(child3_pidfd),
        );
        let started3 = Instant::now();
        assert_eq!(
            linux_runtime::terminate_persistent_container(&mut ctr3, 2_000),
            None
        );
        assert_eq!(ctr3.exit_code_for_test(), Some(128 + libc::SIGTERM));
        assert!(
            started3.elapsed() < Duration::from_millis(500),
            "fallback graceful stop should not wait for grace timeout: {:?}",
            started3.elapsed()
        );

        // Case 4: Poll error (EBADF on invalid fd) must fall back to bounded polling and still
        // honor the full grace deadline without premature escalation.
        let (mon4, child4) = spawn_monitor_and_pid1(true);
        let child4_pidfd = linux_runtime::pidfd_open_cloexec(child4)
            .expect("Linux kernel must support pidfd_open for child");
        let mut ctr4 = linux_runtime::PersistentContainer::new_for_test(
            mon4,
            None,
            child4,
            Some(child4_pidfd),
        );
        let started4 = Instant::now();
        linux_runtime::wait_for_monitor_reap_with_raw_pidfd(
            &mut ctr4,
            Some(1_048_576),
            started4 + Duration::from_millis(35),
        );
        assert!(
            started4.elapsed() >= Duration::from_millis(35),
            "poll error fallback must not return before full grace deadline: {:?}",
            started4.elapsed()
        );
        assert_eq!(ctr4.exit_code_for_test(), None);
        assert_eq!(
            linux_runtime::terminate_persistent_container(&mut ctr4, 0),
            None
        );
        assert_eq!(ctr4.exit_code_for_test(), Some(128 + libc::SIGKILL));

        // Case 5: Short-lived container exit with a supplied `monitor_pidfd` blocks in
        // `wait_for_exited_monitor` via `poll(monitor_pidfd)` and reaps `Exited(42)` cleanly.
        let mut fast_fds = [0 as libc::c_int; 2];
        assert_eq!(
            unsafe { libc::pipe2(fast_fds.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let fast_r = unsafe { std::os::fd::OwnedFd::from_raw_fd(fast_fds[0]) };
        let fast_w = unsafe { std::os::fd::OwnedFd::from_raw_fd(fast_fds[1]) };
        let fast_mon = unsafe { libc::fork() };
        assert!(fast_mon >= 0);
        if fast_mon == 0 {
            unsafe {
                let _ = libc::close(fast_r.as_raw_fd());
                let gpid = libc::fork();
                if gpid < 0 {
                    libc::_exit(126);
                }
                if gpid == 0 {
                    let _ = libc::close(fast_w.as_raw_fd());
                    libc::_exit(42);
                }
                // Reap grandchild before reporting its PID so `try_live()` deterministically
                // enters `wait_for_exited_monitor`, then exit shortly after so `poll(pidfd)`
                // blocks and wakes on the real monitor exit.
                let mut wst: libc::c_int = 0;
                let _ = libc::waitpid(gpid, &mut wst, 0);
                let bytes = (gpid as i32).to_be_bytes();
                let _ = libc::write(fast_w.as_raw_fd(), bytes.as_ptr().cast(), bytes.len());
                let _ = libc::close(fast_w.as_raw_fd());
                linux_runtime::close_inherited_fds_from(3);
                libc::usleep(5_000);
                libc::_exit(if libc::WIFEXITED(wst) {
                    libc::WEXITSTATUS(wst)
                } else {
                    1
                });
            }
        }
        drop(fast_w);
        let fast_mon_pidfd =
            linux_runtime::pidfd_open_cloexec(fast_mon).expect("pidfd_open fast monitor");
        let mut fast_buf = [0u8; 4];
        let fast_n = unsafe { libc::read(fast_r.as_raw_fd(), fast_buf.as_mut_ptr().cast(), 4) };
        assert_eq!(fast_n, 4);
        let fast_child = i32::from_be_bytes(fast_buf) as libc::pid_t;
        let verified = linux_runtime::capture_verified_container_identity_with_monitor_pidfd(
            fast_mon,
            Some(&fast_mon_pidfd),
            fast_child,
        )
        .expect("short-lived monitor with supplied pidfd must resolve cleanly");
        assert!(
            matches!(
                verified,
                linux_runtime::VerifiedContainerIdentity::Exited(42)
            ),
            "expected Exited(42), got {verified:?}"
        );
        // Also verify `fast_mon` has already been reaped (no double-reap / zombie left behind).
        let mut fast_st: libc::c_int = 0;
        assert_eq!(
            unsafe { libc::waitpid(fast_mon, &mut fast_st, libc::WNOHANG) },
            -1
        );
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn os_erofs_backend_rejects_regular_files_symlinks_permissive_roots_and_premounted_targets() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let base = std::env::temp_dir().join(format!("hack-erofs-blk-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let regular = base.join("vdb");
        fs::write(&regular, b"not a block device").unwrap();
        let link = base.join("vdc");
        symlink(&regular, &link).unwrap();

        let empty_mountinfo = base.join("mountinfo.empty");
        fs::write(&empty_mountinfo, b"").unwrap();

        let backend = linux_runtime::OsErofsMountBackend;
        let reg_err = backend
            .inspect_block_device(regular.to_str().unwrap())
            .expect_err("regular file must be rejected");
        assert_eq!(reg_err.kind(), io::ErrorKind::InvalidInput);

        let sym_err = backend
            .inspect_block_device(link.to_str().unwrap())
            .expect_err("symlink must be rejected");
        assert_eq!(sym_err.kind(), io::ErrorKind::InvalidInput);

        // P2-2: Reject existing permissive cache root (0o755 instead of 0o700).
        let perm_root = base.join("permissive-root");
        fs::create_dir_all(&perm_root).unwrap();
        fs::set_permissions(&perm_root, fs::Permissions::from_mode(0o755)).unwrap();
        let perm_err = linux_runtime::prepare_verified_shared_erofs_target(
            &perm_root,
            "vdb",
            &perm_root.join("vdb"),
            &empty_mountinfo,
        )
        .expect_err("permissive 0755 root must be rejected");
        assert_eq!(perm_err.kind(), io::ErrorKind::PermissionDenied);

        // P2-2: Reject symlink-substituted target directory under a valid 0o700 root.
        let good_root = base.join("private-root");
        fs::create_dir_all(&good_root).unwrap();
        fs::set_permissions(&good_root, fs::Permissions::from_mode(0o700)).unwrap();
        let decoy = base.join("decoy");
        fs::create_dir_all(&decoy).unwrap();
        symlink(&decoy, good_root.join("vdc")).unwrap();
        let sub_err = linux_runtime::prepare_verified_shared_erofs_target(
            &good_root,
            "vdc",
            &good_root.join("vdc"),
            &empty_mountinfo,
        )
        .expect_err("symlink-substituted target must be rejected");
        assert!(
            matches!(sub_err.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)),
            "expected ELOOP or ENOTDIR for symlink target, got {sub_err:?}"
        );

        // P2-1/P2-2: Reject pre-mounted target listed in mountinfo (even alongside non-UTF-8 lines).
        let target_vdd = good_root.join("vdd");
        let premount_info = base.join("mountinfo.premounted");
        let mut mi_bytes = b"10 1 0:50 / /mnt/nonutf8-\xff-path ro - tmpfs tmpfs ro\n".to_vec();
        mi_bytes.extend_from_slice(
            format!(
                "42 1 0:99 / {} ro,nosuid,nodev - erofs /dev/vdd ro\n",
                target_vdd.display()
            )
            .as_bytes(),
        );
        fs::write(&premount_info, &mi_bytes).unwrap();
        let premount_err = linux_runtime::prepare_verified_shared_erofs_target(
            &good_root,
            "vdd",
            &target_vdd,
            &premount_info,
        )
        .expect_err("pre-mounted target in mountinfo must be rejected");
        assert_eq!(premount_err.kind(), io::ErrorKind::AlreadyExists);

        // P2-1: Missing/unreadable mountinfo must fail closed (never silently skip pre-mount check).
        let missing_mountinfo = base.join("mountinfo.missing");
        let mi_err = linux_runtime::prepare_verified_shared_erofs_target(
            &good_root,
            "vdf",
            &good_root.join("vdf"),
            &missing_mountinfo,
        )
        .expect_err("unreadable mountinfo must fail closed");
        assert_eq!(mi_err.kind(), io::ErrorKind::NotFound);

        // Clean 0o700 root + fresh target + readable mountinfo succeeds.
        let ok_target = good_root.join("vde");
        let _fd = linux_runtime::prepare_verified_shared_erofs_target(
            &good_root,
            "vde",
            &ok_target,
            &empty_mountinfo,
        )
        .expect("private 0700 root with clean target must succeed");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn handle_container_start_gen_and_wait_validate_inputs_and_map_outcomes() {
        struct WaitMock {
            gen_out: u64,
            wait_result: Mutex<io::Result<ContainerWaitOutcome>>,
        }
        impl ContainerOps for WaitMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container_gen(
                &self,
                _input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                Ok(ContainerStartGenOutcome {
                    pid: 321,
                    generation: self.gen_out,
                    erofs_mount_us: 10,
                    overlay_mount_us: 20,
                    start_us: 30,
                })
            }
            fn wait_container(
                &self,
                _id: &str,
                _generation: u64,
                _timeout_ms: u32,
            ) -> io::Result<ContainerWaitOutcome> {
                let guard = self.wait_result.lock().unwrap();
                match &*guard {
                    Ok(ok) => Ok(ok.clone()),
                    Err(err) => Err(io::Error::from(err.kind())),
                }
            }
        }

        let start_input = ContainerStartInput {
            id: "init-job".to_owned(),
            erofs_devices: vec!["/dev/vda".to_owned()],
            argv: vec!["/bin/true".to_owned()],
            env: Vec::new(),
            workdir: "/".to_owned(),
            memory_max_mib: 0,
            init: false,
            mounts: Vec::new(),
            user: None,
            hosts: Vec::new(),
        };

        // Zero generation from backend fails closed to Unknown.
        let bad_gen = WaitMock {
            gen_out: 0,
            wait_result: Mutex::new(Ok(ContainerWaitOutcome {
                exited: true,
                exit_code: 0,
                wait_us: 5,
            })),
        };
        assert_eq!(
            handle_container_start_gen(&bad_gen, start_input.clone()),
            Response::Unknown {}
        );

        let mock = WaitMock {
            gen_out: 9,
            wait_result: Mutex::new(Ok(ContainerWaitOutcome {
                exited: false,
                exit_code: 99,
                wait_us: 1_234,
            })),
        };
        assert_eq!(
            handle_container_start_gen(&mock, start_input),
            Response::ContainerStartedGen {
                id: "init-job".to_owned(),
                pid: 321,
                generation: 9,
                erofs_mount_us: 10,
                overlay_mount_us: 20,
                start_us: 30,
            }
        );

        // Input validation rejects generation 0, timeout 0, timeout > 30_000, bad id.
        assert_eq!(
            handle_container_wait(&mock, "init-job".to_owned(), 0, 100),
            Response::Invalid {}
        );
        assert_eq!(
            handle_container_wait(&mock, "init-job".to_owned(), 1, 0),
            Response::Invalid {}
        );
        assert_eq!(
            handle_container_wait(
                &mock,
                "init-job".to_owned(),
                1,
                MAX_CONTAINER_WAIT_TIMEOUT_MS + 1
            ),
            Response::Invalid {}
        );
        assert_eq!(
            handle_container_wait(&mock, "../bad".to_owned(), 1, 100),
            Response::Invalid {}
        );

        // Timeout clamps exit_code to 0 even if backend supplied non-zero.
        assert_eq!(
            handle_container_wait(&mock, "init-job".to_owned(), 9, 100),
            Response::ContainerWaitResult {
                id: "init-job".to_owned(),
                generation: 9,
                exited: false,
                exit_code: 0,
                wait_us: 1_234,
            }
        );

        // Error mapping: NotFound -> Absent, AlreadyExists/BrokenPipe -> Conflict, OutOfMemory -> Full.
        for (kind, expected) in [
            (io::ErrorKind::NotFound, Response::Absent {}),
            (io::ErrorKind::AlreadyExists, Response::Conflict {}),
            (io::ErrorKind::BrokenPipe, Response::Conflict {}),
            (io::ErrorKind::OutOfMemory, Response::Full {}),
        ] {
            *mock.wait_result.lock().unwrap() = Err(io::Error::from(kind));
            assert_eq!(
                handle_container_wait(&mock, "init-job".to_owned(), 9, 100),
                expected
            );
        }
    }

    #[cfg(target_os = "linux")]
    fn spawn_pipe_gated_exit_child(exit_code: i32) -> (libc::pid_t, std::os::fd::OwnedFd) {
        use std::os::fd::{FromRawFd, OwnedFd};

        let mut pipe_fds = [0 as libc::c_int; 2];
        assert_eq!(
            unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_CLOEXEC) },
            0
        );
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            unsafe {
                let _ = libc::setpgid(0, 0);
                // Move our read end to fd 3 and close all other inherited fds >= 4 so parallel
                // tests' pipes (and earlier test release pipes) are never kept open by this child.
                let read_fd = if pipe_fds[0] == 3 {
                    3
                } else {
                    if libc::dup2(pipe_fds[0], 3) < 0 {
                        libc::_exit(127);
                    }
                    3
                };
                if libc::syscall(
                    libc::SYS_close_range,
                    4 as libc::c_uint,
                    libc::c_uint::MAX,
                    0 as libc::c_uint,
                ) != 0
                {
                    for fd in 4..1024 {
                        let _ = libc::close(fd);
                    }
                }
                let mut byte = [0u8; 1];
                let _ = libc::read(read_fd, byte.as_mut_ptr().cast(), 1);
                let _ = libc::close(read_fd);
                libc::_exit(exit_code);
            }
        }
        unsafe {
            let _ = libc::close(pipe_fds[0]);
        }
        let release_w = unsafe { OwnedFd::from_raw_fd(pipe_fds[1]) };
        (pid, release_w)
    }

    #[cfg(target_os = "linux")]
    fn insert_wait_test_slot(
        runtime: &OsContainerRuntime,
        id: &str,
        generation: u64,
        monitor_pid: libc::pid_t,
        exit_code: Option<i32>,
    ) {
        use std::os::fd::{FromRawFd, OwnedFd, RawFd};

        let monitor_pidfd = if exit_code.is_none() && monitor_pid > 0 {
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, monitor_pid, 0 as libc::c_uint) };
            assert!(fd >= 0, "pidfd_open failed for test child {monitor_pid}");
            Some(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
        } else {
            None
        };
        let mut state = runtime.state.lock().unwrap();
        state.slots.insert(
            id.to_owned(),
            linux_runtime::ContainerSlot::Active(Box::new(
                linux_runtime::PersistentContainer::new_for_wait_test(
                    generation,
                    monitor_pid,
                    monitor_pidfd,
                    exit_code,
                ),
            )),
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn os_wait_container_completion_before_subscription_and_live_pidfd_multi_waiter_reap() {
        use std::{
            sync::Arc,
            time::{Duration, Instant},
        };

        let runtime = Arc::new(OsContainerRuntime::default());

        // Case 1: Already exited before subscription returns immediately without parking a waiter.
        insert_wait_test_slot(&runtime, "done-job", 1, 0, Some(42));
        let done = runtime.wait_container("done-job", 1, 5_000).unwrap();
        assert!(done.exited);
        assert_eq!(done.exit_code, 42);
        assert_eq!(runtime.state.lock().unwrap().active_waiters, 0);

        // Wrong generation or missing container fail closed immediately.
        assert_eq!(
            runtime
                .wait_container("done-job", 2, 100)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            runtime
                .wait_container("missing", 1, 100)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );

        // Case 2: Live child wakes two concurrent waiters via pidfd with a single authoritative reap.
        let (child_pid, release_w) = spawn_pipe_gated_exit_child(7);
        insert_wait_test_slot(&runtime, "live-job", 3, child_pid, None);

        let rt1 = Arc::clone(&runtime);
        let rt2 = Arc::clone(&runtime);
        let t1 = std::thread::spawn(move || rt1.wait_container("live-job", 3, 5_000));
        let t2 = std::thread::spawn(move || rt2.wait_container("live-job", 3, 5_000));

        assert!(
            runtime.wait_until_active_waiters(2, Duration::from_secs(2)),
            "both waiters must register before releasing child"
        );
        let release_time = Instant::now();
        drop(release_w);

        let r1 = t1.join().unwrap().expect("waiter 1 succeeds");
        let r2 = t2.join().unwrap().expect("waiter 2 succeeds");
        let elapsed = release_time.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "pidfd wakeup should be immediate, took {elapsed:?}"
        );
        assert!(r1.exited && r2.exited);
        assert_eq!(r1.exit_code, 7);
        assert_eq!(r2.exit_code, 7);
        assert_eq!(runtime.state.lock().unwrap().active_waiters, 0);

        // Child was already reaped once; subsequent waitpid returns ECHILD.
        let mut st: libc::c_int = 0;
        let rc = unsafe { libc::waitpid(child_pid, &mut st, libc::WNOHANG) };
        assert_eq!(rc, -1);
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn os_wait_container_timeout_generation_conflict_cap_and_shutdown_wakeup() {
        use std::{
            sync::Arc,
            time::{Duration, Instant},
        };

        // Case 1: Timeout without exit returns exited=false and clears waiter slot.
        let runtime = Arc::new(OsContainerRuntime::default());
        let (pid_a, release_a) = spawn_pipe_gated_exit_child(0);
        insert_wait_test_slot(&runtime, "slow-job", 1, pid_a, None);
        let timed = runtime.wait_container("slow-job", 1, 35).unwrap();
        assert!(!timed.exited);
        assert_eq!(timed.exit_code, 0);
        assert_eq!(runtime.state.lock().unwrap().active_waiters, 0);

        // Case 2: Replacement with generation 2 while waiter is parked on generation 1 must fail
        // closed with Conflict once old monitor exits (never reporting generation 2's exit).
        let (pid_b, release_b) = spawn_pipe_gated_exit_child(19);
        let rt_conflict = Arc::clone(&runtime);
        let conflict_waiter =
            std::thread::spawn(move || rt_conflict.wait_container("slow-job", 1, 5_000));
        assert!(runtime.wait_until_active_waiters(1, Duration::from_secs(2)));
        insert_wait_test_slot(&runtime, "slow-job", 2, pid_b, None);
        drop(release_a);
        let conflict_err = conflict_waiter
            .join()
            .unwrap()
            .expect_err("stale generation waiter must fail closed");
        assert_eq!(conflict_err.kind(), io::ErrorKind::AlreadyExists);
        // Reap old child `pid_a` cleanly since its slot was replaced in-test.
        let mut st_a: libc::c_int = 0;
        let _ = unsafe { libc::waitpid(pid_a, &mut st_a, 0) };

        // Case 3: MAX_CONCURRENT_CONTAINER_WAITERS cap returns Full without starving `ps`.
        let mut parked = Vec::with_capacity(MAX_CONCURRENT_CONTAINER_WAITERS);
        for _ in 0..MAX_CONCURRENT_CONTAINER_WAITERS {
            let rt_clone = Arc::clone(&runtime);
            parked.push(std::thread::spawn(move || {
                rt_clone.wait_container("slow-job", 2, 10_000)
            }));
        }
        assert!(
            runtime.wait_until_active_waiters(
                MAX_CONCURRENT_CONTAINER_WAITERS,
                Duration::from_secs(2)
            )
        );
        assert_eq!(
            runtime
                .wait_container("slow-job", 2, 1_000)
                .unwrap_err()
                .kind(),
            io::ErrorKind::OutOfMemory
        );
        // `ps_containers` remains responsive while all 8 waiter slots are occupied.
        let ps = runtime.ps_containers().unwrap();
        assert!(
            ps.iter()
                .any(|c| c.id == "slow-job" && c.state == "running")
        );

        drop(release_b);
        for handle in parked {
            let out = handle.join().unwrap().expect("parked waiter unblocks");
            assert!(out.exited);
            assert_eq!(out.exit_code, 19);
        }
        assert_eq!(runtime.state.lock().unwrap().active_waiters, 0);

        // Case 4: `close_admission()` wakes a long-timeout waiter immediately and `stop_all` settles.
        let (pid_c, _release_c) = spawn_pipe_gated_exit_child(0);
        insert_wait_test_slot(&runtime, "long-job", 5, pid_c, None);
        let rt_shut = Arc::clone(&runtime);
        let shut_waiter = std::thread::spawn(move || rt_shut.wait_container("long-job", 5, 30_000));
        assert!(runtime.wait_until_active_waiters(1, Duration::from_secs(2)));

        let shut_start = Instant::now();
        runtime.close_admission();
        let shut_err = shut_waiter
            .join()
            .unwrap()
            .expect_err("shutdown must wake blocked waiter immediately");
        assert_eq!(shut_err.kind(), io::ErrorKind::BrokenPipe);
        assert!(
            shut_start.elapsed() < Duration::from_secs(2),
            "shutdown wake should be immediate, took {:?}",
            shut_start.elapsed()
        );
        assert!(runtime.stop_all_containers());
        assert_eq!(runtime.state.lock().unwrap().active_waiters, 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn os_wait_container_reports_unknown_when_monitor_reaped_externally_and_handles_concurrent_keep_state_stop()
     {
        use std::{
            sync::Arc,
            time::{Duration, Instant},
        };

        // Case 1: Monitor child exits non-zero (23) and is reaped externally without a cached
        // status -> `wait_container` must return Unknown (`ErrorKind::Other`), NEVER `Exited(0)`,
        // and `stop_container` must clean up without signaling any recycled PID.
        let runtime = Arc::new(OsContainerRuntime::default());
        let (reaped_pid, release_reaped) = spawn_pipe_gated_exit_child(23);
        insert_wait_test_slot(&runtime, "lost-owner", 1, reaped_pid, None);
        drop(release_reaped);
        let mut st: libc::c_int = 0;
        let waited = unsafe { libc::waitpid(reaped_pid, &mut st, 0) };
        assert_eq!(waited, reaped_pid);

        let err = runtime
            .wait_container("lost-owner", 1, 1_000)
            .expect_err("externally reaped monitor must not fabricate exit_code 0");
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert_eq!(
            handle_container_wait(&*runtime, "lost-owner".to_owned(), 1, 1_000),
            Response::Unknown {}
        );
        let stopped = runtime
            .stop_container("lost-owner", 100)
            .expect("stop cleans up unknown-exit slot safely");
        assert_eq!(stopped.exit_code, -1);

        // Case 2: Concurrent `stop_container_keep_state` while a waiter is parked on generation 1
        // wakes the waiter immediately via pidfd and fails closed with Absent/Conflict rather than
        // reporting the stopped or replacement generation's status.
        let (pid1, _release1) = spawn_pipe_gated_exit_child(0);
        let (pid2, release2) = spawn_pipe_gated_exit_child(0);
        insert_wait_test_slot(&runtime, "keep-svc", 1, pid1, None);

        let rt_wait = Arc::clone(&runtime);
        let waiter = std::thread::spawn(move || rt_wait.wait_container("keep-svc", 1, 10_000));
        assert!(runtime.wait_until_active_waiters(1, Duration::from_secs(2)));

        let stop_start = Instant::now();
        let stop_res = runtime
            .stop_container_keep_state("keep-svc", 20)
            .expect("keep-state stop succeeds on parked slot");
        assert_eq!(stop_res.exit_code, 137);
        insert_wait_test_slot(&runtime, "keep-svc", 2, pid2, None);

        let wait_err = waiter
            .join()
            .unwrap()
            .expect_err("waiter on stopped generation must fail closed");
        assert!(
            matches!(
                wait_err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::AlreadyExists
            ),
            "expected NotFound or AlreadyExists after keep-state stop + replacement, got {wait_err:?}"
        );
        assert!(
            stop_start.elapsed() < Duration::from_secs(2),
            "waiter must wake promptly after keep-state stop, took {:?}",
            stop_start.elapsed()
        );

        drop(release2);
        let gen2 = runtime
            .wait_container("keep-svc", 2, 2_000)
            .expect("generation 2 waiter succeeds");
        assert!(gen2.exited && gen2.exit_code == 0);
        assert!(runtime.stop_all_containers());
        assert_eq!(runtime.state.lock().unwrap().active_waiters, 0);
    }

    #[test]
    fn handle_container_stop_with_signal_forwards_signal_validates_and_respects_default_trait() {
        use std::sync::Mutex;

        struct SignalMock {
            calls: Mutex<Vec<(String, u32, ContainerStopSignal, bool)>>,
        }
        impl ContainerOps for SignalMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                unreachable!()
            }
            fn stop_container_with_signal(
                &self,
                id: &str,
                grace_ms: u32,
                signal: ContainerStopSignal,
            ) -> io::Result<ContainerStopOutcome> {
                self.calls
                    .lock()
                    .unwrap()
                    .push((id.to_owned(), grace_ms, signal, false));
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 42,
                })
            }
            fn stop_container_keep_state_with_signal(
                &self,
                id: &str,
                grace_ms: u32,
                signal: ContainerStopSignal,
            ) -> io::Result<ContainerStopOutcome> {
                self.calls
                    .lock()
                    .unwrap()
                    .push((id.to_owned(), grace_ms, signal, true));
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 21,
                })
            }
        }

        let mock = SignalMock {
            calls: Mutex::new(Vec::new()),
        };
        assert_eq!(
            handle_container_stop_with_signal(
                &mock,
                "bad id".into(),
                100,
                ContainerStopSignal::Int
            ),
            Response::Invalid {}
        );
        assert_eq!(
            handle_container_stop_with_signal(
                &mock,
                "pg".into(),
                MAX_CONTAINER_GRACE_MS + 1,
                ContainerStopSignal::Int
            ),
            Response::Invalid {}
        );
        assert_eq!(
            handle_container_stop_with_signal(&mock, "pg".into(), 1_500, ContainerStopSignal::Int),
            Response::ContainerStopped {
                id: "pg".into(),
                exit_code: 0,
                stop_us: 42,
            }
        );
        assert_eq!(
            handle_container_stop_keep_state_with_signal(
                &mock,
                "pg".into(),
                1_500,
                ContainerStopSignal::Quit
            ),
            Response::ContainerStopped {
                id: "pg".into(),
                exit_code: 0,
                stop_us: 21,
            }
        );
        assert_eq!(
            *mock.calls.lock().unwrap(),
            vec![
                ("pg".to_owned(), 1_500, ContainerStopSignal::Int, false),
                ("pg".to_owned(), 1_500, ContainerStopSignal::Quit, true),
            ]
        );

        assert_eq!(
            handle_container_stop_report(&mock, "pg".into(), 100, ContainerStopSignal::Term),
            Response::ContainerStopReported {
                id: "pg".into(),
                exit_code: 0,
                stop_us: 42,
                kill_timeout_ms: None,
            }
        );
        assert_eq!(mock.calls.lock().unwrap().len(), 3);

        // Default ContainerOps trait delegates Term to stop_container* and rejects non-Term
        // with Unsupported (mapped to Invalid) rather than silently sending SIGTERM.
        struct LegacyMock;
        impl ContainerOps for LegacyMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                unreachable!()
            }
            fn stop_container(
                &self,
                _id: &str,
                _grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 10,
                })
            }
            fn stop_container_keep_state(
                &self,
                _id: &str,
                _grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 11,
                })
            }
        }
        assert_eq!(
            handle_container_stop_with_signal(
                &LegacyMock,
                "pg".into(),
                100,
                ContainerStopSignal::Term
            ),
            Response::ContainerStopped {
                id: "pg".into(),
                exit_code: 0,
                stop_us: 10,
            }
        );
        assert_eq!(
            handle_container_stop_with_signal(
                &LegacyMock,
                "pg".into(),
                100,
                ContainerStopSignal::Int
            ),
            Response::Unknown {}
        );
        assert_eq!(
            handle_container_stop_keep_state_with_signal(
                &LegacyMock,
                "pg".into(),
                100,
                ContainerStopSignal::Term
            ),
            Response::ContainerStopped {
                id: "pg".into(),
                exit_code: 0,
                stop_us: 11,
            }
        );
        assert_eq!(
            handle_container_stop_keep_state_with_signal(
                &LegacyMock,
                "pg".into(),
                100,
                ContainerStopSignal::Int
            ),
            Response::Unknown {}
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn terminate_persistent_container_with_signal_delivers_oci_stop_signal_to_pid1() {
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::time::{Duration, Instant};

        extern "C" fn exit_zero_handler(_: libc::c_int) {
            unsafe { libc::_exit(0) };
        }
        extern "C" fn exit_42_handler(_: libc::c_int) {
            unsafe { libc::_exit(42) };
        }

        // Spawn monitor -> PID 1 child that ignores SIGTERM and either traps `trap_sig` to exit
        // with `exit_code` or ignores `trap_sig` as well to test escalation.
        fn spawn_signal_test_pair(
            trap_sig: libc::c_int,
            handler: Option<extern "C" fn(libc::c_int)>,
        ) -> (libc::pid_t, libc::pid_t) {
            let mut pid_fds = [0 as libc::c_int; 2];
            assert_eq!(
                unsafe { libc::pipe2(pid_fds.as_mut_ptr(), libc::O_CLOEXEC) },
                0
            );
            let mut ready_fds = [0 as libc::c_int; 2];
            assert_eq!(
                unsafe { libc::pipe2(ready_fds.as_mut_ptr(), libc::O_CLOEXEC) },
                0
            );
            let monitor_pid = unsafe { libc::fork() };
            assert!(monitor_pid >= 0);
            if monitor_pid == 0 {
                unsafe {
                    libc::close(pid_fds[0]);
                    libc::close(ready_fds[0]);
                    let _ = libc::setsid();
                    let child_pid = libc::fork();
                    if child_pid < 0 {
                        libc::_exit(99);
                    }
                    if child_pid == 0 {
                        libc::close(pid_fds[1]);
                        let _ = libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0);
                        // Ignore SIGTERM (models PostgreSQL Smart Shutdown stall on active clients).
                        libc::signal(libc::SIGTERM, libc::SIG_IGN);
                        match handler {
                            Some(h) => {
                                let mut sa: libc::sigaction = std::mem::zeroed();
                                sa.sa_sigaction = h as *const () as usize;
                                libc::sigemptyset(&mut sa.sa_mask);
                                libc::sigaction(trap_sig, &sa, std::ptr::null_mut());
                            }
                            None => {
                                libc::signal(trap_sig, libc::SIG_IGN);
                            }
                        }
                        let _ = libc::write(ready_fds[1], b"r".as_ptr().cast(), 1);
                        libc::close(ready_fds[1]);
                        loop {
                            libc::pause();
                        }
                    }
                    libc::close(ready_fds[1]);
                    let pid_bytes = (child_pid as i32).to_be_bytes();
                    let _ = libc::write(pid_fds[1], pid_bytes.as_ptr().cast(), 4);
                    libc::close(pid_fds[1]);
                    let mut st: libc::c_int = 0;
                    loop {
                        let rc = libc::waitpid(child_pid, &mut st, 0);
                        if rc < 0 {
                            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                                continue;
                            }
                            libc::_exit(1);
                        }
                        break;
                    }
                    if libc::WIFEXITED(st) {
                        libc::_exit(libc::WEXITSTATUS(st));
                    }
                    if libc::WIFSIGNALED(st) {
                        libc::_exit(128 + libc::WTERMSIG(st));
                    }
                    libc::_exit(1);
                }
            }
            let pid_r = unsafe { std::os::fd::OwnedFd::from_raw_fd(pid_fds[0]) };
            let ready_r = unsafe { std::os::fd::OwnedFd::from_raw_fd(ready_fds[0]) };
            unsafe {
                libc::close(pid_fds[1]);
                libc::close(ready_fds[1]);
            }
            let mut pid_buf = [0u8; 4];
            let n = unsafe { libc::read(pid_r.as_raw_fd(), pid_buf.as_mut_ptr().cast(), 4) };
            assert_eq!(n, 4);
            let mut rb = [0u8; 1];
            let rn = unsafe { libc::read(ready_r.as_raw_fd(), rb.as_mut_ptr().cast(), 1) };
            assert_eq!(rn, 1);
            (monitor_pid, i32::from_be_bytes(pid_buf) as libc::pid_t)
        }

        // Case 1: SIGINT fast-shutdown (ignores SIGTERM, exits 0 immediately on SIGINT).
        let (mon1, child1) = spawn_signal_test_pair(libc::SIGINT, Some(exit_zero_handler));
        let mon1_pidfd = linux_runtime::pidfd_open_cloexec(mon1).expect("pidfd_open monitor 1");
        let child1_pidfd = linux_runtime::pidfd_open_cloexec(child1).expect("pidfd_open child 1");
        let mut ctr1 = linux_runtime::PersistentContainer::new_for_test(
            mon1,
            Some(mon1_pidfd),
            child1,
            Some(child1_pidfd),
        );
        let t1 = Instant::now();
        assert_eq!(
            linux_runtime::terminate_persistent_container_with_signal(
                &mut ctr1,
                2_000,
                ContainerStopSignal::Int,
            ),
            None
        );
        assert_eq!(ctr1.exit_code_for_test(), Some(0));
        assert!(
            t1.elapsed() < Duration::from_millis(500),
            "SIGINT stop should finish immediately without waiting grace_ms, took {:?}",
            t1.elapsed()
        );
        let mut st = 0;
        assert_eq!(unsafe { libc::waitpid(mon1, &mut st, libc::WNOHANG) }, -1);
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );

        // Case 2: SIGUSR1 custom trap exits 42 immediately.
        let (mon2, child2) = spawn_signal_test_pair(libc::SIGUSR1, Some(exit_42_handler));
        let mon2_pidfd = linux_runtime::pidfd_open_cloexec(mon2).expect("pidfd_open monitor 2");
        let child2_pidfd = linux_runtime::pidfd_open_cloexec(child2).expect("pidfd_open child 2");
        let mut ctr2 = linux_runtime::PersistentContainer::new_for_test(
            mon2,
            Some(mon2_pidfd),
            child2,
            Some(child2_pidfd),
        );
        let t2 = Instant::now();
        assert_eq!(
            linux_runtime::terminate_persistent_container_with_signal(
                &mut ctr2,
                2_000,
                ContainerStopSignal::Usr1,
            ),
            None
        );
        assert_eq!(ctr2.exit_code_for_test(), Some(42));
        assert!(t2.elapsed() < Duration::from_millis(500));

        // Case 3: Child ignoring SIGINT waits out grace_ms then escalates to SIGKILL (137).
        let (mon3, child3) = spawn_signal_test_pair(libc::SIGINT, None);
        let mon3_pidfd = linux_runtime::pidfd_open_cloexec(mon3).expect("pidfd_open monitor 3");
        let child3_pidfd = linux_runtime::pidfd_open_cloexec(child3).expect("pidfd_open child 3");
        let mut ctr3 = linux_runtime::PersistentContainer::new_for_test(
            mon3,
            Some(mon3_pidfd),
            child3,
            Some(child3_pidfd),
        );
        let t3 = Instant::now();
        assert!(
            linux_runtime::terminate_persistent_container_with_signal(
                &mut ctr3,
                35,
                ContainerStopSignal::Int,
            )
            .is_some_and(|ms| ms >= 35)
        );
        assert_eq!(ctr3.exit_code_for_test(), Some(137));
        assert!(t3.elapsed() >= Duration::from_millis(30));
    }

    #[test]
    fn handle_container_wait_ready_validates_inputs_and_maps_outcomes() {
        struct ReadyMock {
            result: fn(&ContainerWaitReadyInput) -> io::Result<ContainerWaitReadyOutcome>,
        }
        impl ContainerOps for ReadyMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                unreachable!()
            }
            fn wait_container_ready(
                &self,
                input: &ContainerWaitReadyInput,
            ) -> io::Result<ContainerWaitReadyOutcome> {
                (self.result)(input)
            }
        }

        let valid_input = || ContainerWaitReadyInput {
            id: "postgres".into(),
            generation: 3,
            argv: vec!["pg_isready".into()],
            env: vec!["PGUSER=postgres".into()],
            workdir: "/".into(),
            timeout_ms: 1_000,
            interval_ms: 20,
            probe_timeout_ms: 500,
        };

        let ok_mock = ReadyMock {
            result: |_| {
                Ok(ContainerWaitReadyOutcome {
                    ready: true,
                    container_exited: false,
                    exit_code: 0,
                    attempts: 3,
                    wait_us: 45_000,
                })
            },
        };

        // Invalid fields rejected before calling backend.
        let mut bad_gen = valid_input();
        bad_gen.generation = 0;
        assert_eq!(
            handle_container_wait_ready(&ok_mock, bad_gen),
            Response::Invalid {}
        );
        let mut bad_interval = valid_input();
        bad_interval.interval_ms = 5;
        assert_eq!(
            handle_container_wait_ready(&ok_mock, bad_interval),
            Response::Invalid {}
        );
        let mut bad_probe = valid_input();
        bad_probe.probe_timeout_ms = 25;
        assert_eq!(
            handle_container_wait_ready(&ok_mock, bad_probe),
            Response::Invalid {}
        );
        let mut bad_argv = valid_input();
        bad_argv.argv.clear();
        assert_eq!(
            handle_container_wait_ready(&ok_mock, bad_argv),
            Response::Invalid {}
        );

        assert_eq!(
            handle_container_wait_ready(&ok_mock, valid_input()),
            Response::ContainerWaitReadyResult {
                id: "postgres".into(),
                generation: 3,
                ready: true,
                container_exited: false,
                exit_code: 0,
                attempts: 3,
                wait_us: 45_000,
            }
        );

        // Contradictory backend states map to Response::Unknown instead of being silently normalized:
        // (1) ready && container_exited, (2) ready && exit_code != 0, (3) ready && attempts == 0.
        for bad_result in [
            (|_| {
                Ok(ContainerWaitReadyOutcome {
                    ready: true,
                    container_exited: true,
                    exit_code: 0,
                    attempts: 1,
                    wait_us: 10,
                })
            }) as fn(&ContainerWaitReadyInput) -> io::Result<ContainerWaitReadyOutcome>,
            |_| {
                Ok(ContainerWaitReadyOutcome {
                    ready: true,
                    container_exited: false,
                    exit_code: 1,
                    attempts: 1,
                    wait_us: 10,
                })
            },
            |_| {
                Ok(ContainerWaitReadyOutcome {
                    ready: true,
                    container_exited: false,
                    exit_code: 0,
                    attempts: 0,
                    wait_us: 10,
                })
            },
        ] {
            let mock = ReadyMock { result: bad_result };
            assert_eq!(
                handle_container_wait_ready(&mock, valid_input()),
                Response::Unknown {}
            );
        }

        // Error mappings: Absent, Conflict, Full, Unknown.
        for (err_kind, expected) in [
            (io::ErrorKind::NotFound, Response::Absent {}),
            (io::ErrorKind::AlreadyExists, Response::Conflict {}),
            (io::ErrorKind::OutOfMemory, Response::Full {}),
            (io::ErrorKind::Other, Response::Unknown {}),
        ] {
            let mock = ReadyMock {
                result: match err_kind {
                    io::ErrorKind::NotFound => |_| Err(io::Error::from(io::ErrorKind::NotFound)),
                    io::ErrorKind::AlreadyExists => {
                        |_| Err(io::Error::from(io::ErrorKind::AlreadyExists))
                    }
                    io::ErrorKind::OutOfMemory => {
                        |_| Err(io::Error::from(io::ErrorKind::OutOfMemory))
                    }
                    _ => |_| Err(io::Error::other("unknown")),
                },
            };
            assert_eq!(handle_container_wait_ready(&mock, valid_input()), expected);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn os_wait_container_ready_polls_probes_wakes_on_pidfd_exit_caps_waiters_and_handles_shutdown_and_unknown()
     {
        use std::{
            os::fd::{AsRawFd, FromRawFd, OwnedFd},
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            },
            time::{Duration, Instant},
        };

        fn insert_ready_slot(
            runtime: &OsContainerRuntime,
            id: &str,
            generation: u64,
            monitor_pid: libc::pid_t,
            container_pid: libc::pid_t,
        ) {
            let mon_pidfd =
                linux_runtime::pidfd_open_cloexec(monitor_pid).expect("pidfd_open monitor");
            let ctr_pidfd =
                linux_runtime::pidfd_open_cloexec(container_pid).expect("pidfd_open container");
            let mut state = runtime.state.lock().unwrap();
            state.slots.insert(
                id.to_owned(),
                linux_runtime::ContainerSlot::Active(Box::new(
                    linux_runtime::PersistentContainer::new_for_wait_ready_test(
                        generation,
                        monitor_pid,
                        Some(mon_pidfd),
                        container_pid,
                        Some(ctr_pidfd),
                    ),
                )),
            );
        }

        // Spawn distinct monitor -> PID 1 pair where PID 1 exits with `exit_code` when
        // `pid1_release` closes, monitor notifies `pid1_dead_r`, and monitor delays its own
        // exit until `monitor_release` closes (deterministically opening the P1-2 window).
        fn spawn_distinct_monitor_and_pid1(
            exit_code: i32,
        ) -> (libc::pid_t, libc::pid_t, OwnedFd, OwnedFd, OwnedFd) {
            let mk_pipe = || {
                let mut fds = [0 as libc::c_int; 2];
                assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
                (unsafe { OwnedFd::from_raw_fd(fds[0]) }, unsafe {
                    OwnedFd::from_raw_fd(fds[1])
                })
            };
            let (pid_r, pid_w) = mk_pipe();
            let (pid1_rel_r, pid1_rel_w) = mk_pipe();
            let (pid1_dead_r, pid1_dead_w) = mk_pipe();
            let (mon_rel_r, mon_rel_w) = mk_pipe();

            let monitor_pid = unsafe { libc::fork() };
            assert!(monitor_pid >= 0);
            if monitor_pid == 0 {
                unsafe {
                    let _ = libc::setpgid(0, 0);
                    let pid1_rel_r_fd = pid1_rel_r.as_raw_fd();
                    let pid_w_fd = pid_w.as_raw_fd();
                    let pid1_dead_w_fd = pid1_dead_w.as_raw_fd();
                    let mon_rel_r_fd = mon_rel_r.as_raw_fd();
                    libc::close(pid_r.as_raw_fd());
                    libc::close(pid1_rel_w.as_raw_fd());
                    libc::close(pid1_dead_r.as_raw_fd());
                    libc::close(mon_rel_w.as_raw_fd());

                    let child_pid = libc::fork();
                    if child_pid < 0 {
                        libc::_exit(99);
                    }
                    if child_pid == 0 {
                        libc::close(pid_w_fd);
                        libc::close(pid1_dead_w_fd);
                        libc::close(mon_rel_r_fd);
                        let mut b = [0u8; 1];
                        let _ = libc::read(pid1_rel_r_fd, b.as_mut_ptr().cast(), 1);
                        libc::_exit(exit_code);
                    }
                    libc::close(pid1_rel_r_fd);
                    let bytes = (child_pid as i32).to_be_bytes();
                    let _ = libc::write(pid_w_fd, bytes.as_ptr().cast(), 4);
                    libc::close(pid_w_fd);

                    let mut st: libc::c_int = 0;
                    loop {
                        let rc = libc::waitpid(child_pid, &mut st, 0);
                        if rc < 0 {
                            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                                continue;
                            }
                            libc::_exit(1);
                        }
                        break;
                    }
                    let _ = libc::write(pid1_dead_w_fd, b"d".as_ptr().cast(), 1);
                    libc::close(pid1_dead_w_fd);

                    let mut mb = [0u8; 1];
                    let _ = libc::read(mon_rel_r_fd, mb.as_mut_ptr().cast(), 1);
                    libc::close(mon_rel_r_fd);
                    libc::_exit(if libc::WIFEXITED(st) {
                        libc::WEXITSTATUS(st)
                    } else {
                        1
                    });
                }
            }
            drop(pid_w);
            drop(pid1_rel_r);
            drop(pid1_dead_w);
            drop(mon_rel_r);
            let mut pid_buf = [0u8; 4];
            let n = unsafe { libc::read(pid_r.as_raw_fd(), pid_buf.as_mut_ptr().cast(), 4) };
            assert_eq!(n, 4);
            let container_pid = i32::from_be_bytes(pid_buf) as libc::pid_t;
            (
                monitor_pid,
                container_pid,
                pid1_rel_w,
                pid1_dead_r,
                mon_rel_w,
            )
        }

        let runtime = Arc::new(OsContainerRuntime::default());
        let make_input = |id: &str, generation: u64, timeout_ms: u32, interval_ms: u32| {
            ContainerWaitReadyInput {
                id: id.to_owned(),
                generation,
                argv: vec!["pg_isready".into()],
                env: vec![],
                workdir: "/".into(),
                timeout_ms,
                interval_ms,
                probe_timeout_ms: 500,
            }
        };

        // Case 1: Probe fails twice then succeeds on attempt 3 while container stays live.
        let (pid1, release1) = spawn_pipe_gated_exit_child(0);
        insert_ready_slot(&runtime, "pg-ok", 1, pid1, pid1);
        let probe_calls = AtomicUsize::new(0);
        let outcome1 = runtime
            .wait_container_ready_with_probe(&make_input("pg-ok", 1, 2_000, 15), |_| {
                let n = probe_calls.fetch_add(1, Ordering::SeqCst);
                Ok(ContainerExecOutcome {
                    exit_code: if n < 2 { 1 } else { 0 },
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    exec_us: 100,
                })
            })
            .expect("probe should become ready on attempt 3");
        assert!(outcome1.ready && !outcome1.container_exited);
        assert_eq!(outcome1.attempts, 3);
        assert_eq!(outcome1.exit_code, 0);
        drop(release1);

        // Case 2: Container exits (exit 7) during long interval sleep -> wakes immediately via
        // monitor_pidfd without waiting out the 1,000 ms interval.
        let (pid2, release2) = spawn_pipe_gated_exit_child(7);
        insert_ready_slot(&runtime, "pg-crash", 2, pid2, pid2);
        let rt2 = Arc::clone(&runtime);
        let t2 = Instant::now();
        let release_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            drop(release2);
        });
        let crash_probes = AtomicUsize::new(0);
        let outcome2 = rt2
            .wait_container_ready_with_probe(&make_input("pg-crash", 2, 3_000, 1_000), |_| {
                crash_probes.fetch_add(1, Ordering::SeqCst);
                Ok(ContainerExecOutcome {
                    exit_code: 1,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    exec_us: 50,
                })
            })
            .expect("container exit during interval must return ContainerExited");
        release_thread.join().unwrap();
        assert!(!outcome2.ready && outcome2.container_exited);
        assert_eq!(outcome2.exit_code, 7);
        assert_eq!(crash_probes.load(Ordering::SeqCst), 1);
        assert!(
            t2.elapsed() < Duration::from_millis(500),
            "pidfd wakeup should avoid waiting out 1s interval, took {:?}",
            t2.elapsed()
        );

        // Case 3 (P1-2 deterministic regression): Distinct monitor and container PID 1 where PID 1
        // dies (exit 11) BEFORE the monitor exits, and probe returns exit_code == 0 during that
        // window. Zero-timeout `container_pidfd` poll catches PID 1 death, refuses `Ready`, awaits
        // authoritative monitor exit, and returns `ContainerExited { exit_code: 11 }`.
        let (mon3, ctr3, pid1_rel3, pid1_dead_r3, mon_rel3) = spawn_distinct_monitor_and_pid1(11);
        insert_ready_slot(&runtime, "pg-pid1-race", 3, mon3, ctr3);
        let mut pid1_rel3_opt = Some(pid1_rel3);
        let mut pid1_dead_r3_opt = Some(pid1_dead_r3);
        let mut mon_rel3_opt = Some(mon_rel3);
        let mut mon_thread = None;
        let outcome3 = runtime
            .wait_container_ready_with_probe(&make_input("pg-pid1-race", 3, 2_000, 20), |_| {
                // Kill PID 1 and wait for monitor's deterministic signal that PID 1 is dead while
                // monitor is STILL alive.
                drop(pid1_rel3_opt.take());
                let dead_r = pid1_dead_r3_opt.take().unwrap();
                let mut b = [0u8; 1];
                assert_eq!(
                    unsafe { libc::read(dead_r.as_raw_fd(), b.as_mut_ptr().cast(), 1) },
                    1
                );
                let rel_mon = mon_rel3_opt.take().unwrap();
                mon_thread = Some(std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(50));
                    drop(rel_mon);
                }));
                Ok(ContainerExecOutcome {
                    exit_code: 0,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    exec_us: 50,
                })
            })
            .expect("dead PID 1 with delayed monitor must report ContainerExited, never Ready");
        if let Some(h) = mon_thread {
            h.join().unwrap();
        }
        assert!(!outcome3.ready && outcome3.container_exited);
        assert_eq!(outcome3.exit_code, 11);

        // Case 4 (P2-2 regression): Concurrent freeze completing mid-probe rejects `Ready` with
        // WouldBlock (mapped to Conflict).
        let (pid_frz, release_frz) = spawn_pipe_gated_exit_child(0);
        insert_ready_slot(&runtime, "pg-freeze", 40, pid_frz, pid_frz);
        let rt_frz = Arc::clone(&runtime);
        let frz_err = runtime
            .wait_container_ready_with_probe(&make_input("pg-freeze", 40, 2_000, 20), |_| {
                let mut st = rt_frz.state.lock().unwrap();
                if let Some(linux_runtime::ContainerSlot::Active(ctr)) =
                    st.slots.get_mut("pg-freeze")
                {
                    ctr.set_frozen_for_test(true);
                }
                Ok(ContainerExecOutcome {
                    exit_code: 0,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    exec_us: 20,
                })
            })
            .expect_err("concurrent freeze mid-probe must fail with WouldBlock (Conflict)");
        assert_eq!(frz_err.kind(), io::ErrorKind::WouldBlock);
        drop(release_frz);

        // Case 5: Generation mismatch returns Conflict; externally reaped monitor returns Unknown.
        let (pid4, release4) = spawn_pipe_gated_exit_child(5);
        insert_ready_slot(&runtime, "pg-gen", 4, pid4, pid4);
        let gen_err = runtime
            .wait_container_ready_with_probe(&make_input("pg-gen", 99, 500, 20), |_| {
                unreachable!("wrong generation must fail before probing")
            })
            .expect_err("generation mismatch must return AlreadyExists");
        assert_eq!(gen_err.kind(), io::ErrorKind::AlreadyExists);
        drop(release4);
        let mut st = 0;
        let _ = unsafe { libc::waitpid(pid4, &mut st, 0) };
        let unk_err = runtime
            .wait_container_ready_with_probe(&make_input("pg-gen", 4, 500, 20), |_| {
                unreachable!("externally reaped monitor must fail before probing")
            })
            .expect_err("ECHILD must report Unknown (ErrorKind::Other)");
        assert_eq!(unk_err.kind(), io::ErrorKind::Other);

        // Case 6: Shared MAX_CONCURRENT_CONTAINER_WAITERS cap rejects 9th waiter with OutOfMemory,
        // and stop_all_containers wakes all parked readiness waiters via shutdown_wake.
        let (pid5, _release5) = spawn_pipe_gated_exit_child(0);
        insert_ready_slot(&runtime, "pg-cap", 5, pid5, pid5);
        let mut parked = Vec::new();
        for _ in 0..MAX_CONCURRENT_CONTAINER_WAITERS {
            let rt = Arc::clone(&runtime);
            let inp = make_input("pg-cap", 5, 10_000, 1_000);
            parked.push(std::thread::spawn(move || {
                rt.wait_container_ready_with_probe(&inp, |_| {
                    Ok(ContainerExecOutcome {
                        exit_code: 1,
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                        exec_us: 10,
                    })
                })
            }));
        }
        assert!(
            runtime.wait_until_active_waiters(
                MAX_CONCURRENT_CONTAINER_WAITERS,
                Duration::from_secs(2)
            )
        );
        let cap_err = runtime
            .wait_container_ready_with_probe(&make_input("pg-cap", 5, 1_000, 20), |_| {
                unreachable!("9th waiter must be capped before probing")
            })
            .expect_err("9th waiter must return OutOfMemory (Full)");
        assert_eq!(cap_err.kind(), io::ErrorKind::OutOfMemory);

        let shutdown_start = Instant::now();
        assert!(runtime.stop_all_containers());
        for handle in parked {
            let res = handle.join().unwrap();
            assert_eq!(
                res.expect_err("parked waiter must abort on shutdown")
                    .kind(),
                io::ErrorKind::BrokenPipe
            );
        }
        assert!(shutdown_start.elapsed() < Duration::from_secs(2));
        assert_eq!(runtime.state.lock().unwrap().active_waiters, 0);
    }

    #[cfg(target_os = "linux")]
    fn spawn_pid1_init_test_child(
        exec: &str,
        argv: &[&str],
        sibling_pipe_w: Option<libc::c_int>,
    ) -> (libc::pid_t, std::os::fd::OwnedFd) {
        use std::ffi::CString;
        use std::os::fd::AsRawFd;

        let exec_c = CString::new(exec).unwrap();
        let argv_cs: Vec<CString> = argv.iter().map(|s| CString::new(*s).unwrap()).collect();
        let mut argv_ptrs: Vec<*const libc::c_char> = argv_cs.iter().map(|s| s.as_ptr()).collect();
        argv_ptrs.push(std::ptr::null());
        let env_cs =
            [
                CString::new("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
                    .unwrap(),
            ];
        let env_ptrs = [env_cs[0].as_ptr(), std::ptr::null()];

        let (err_r, err_w) = linux_runtime::create_cloexec_pipe().unwrap();
        let child = unsafe { libc::fork() };
        assert!(child >= 0, "fork failed");
        if child == 0 {
            unsafe {
                let _ = libc::close(err_r.as_raw_fd());
                let _ = libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
                // Keep sibling_pipe_w open across fork() so PID 1 must close it.
                let _ = sibling_pipe_w;
                linux_runtime::run_container_pid1_init(
                    err_w.as_raw_fd(),
                    None,
                    std::slice::from_ref(&exec_c),
                    &argv_ptrs,
                    &env_ptrs,
                );
            }
        }
        drop(err_w);
        (child, err_r)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pid1_init_forwards_signals_reaps_orphans_preserves_exit_codes_and_closes_sibling_fds() {
        use std::os::fd::AsRawFd;
        use std::time::{Duration, Instant};

        // 1. Exit code preservation (`exit 42`).
        let (pid, err_r) = spawn_pid1_init_test_child("/bin/sh", &["sh", "-c", "exit 42"], None);
        assert!(matches!(
            unix_helpers::read_fd_until_eof_outcome(err_r.as_raw_fd(), 8, Duration::from_secs(5)),
            unix_helpers::PipeReadOutcome::Eof(ref b) if b.is_empty()
        ));
        let mut st = 0;
        assert_eq!(unsafe { libc::waitpid(pid, &mut st, 0) }, pid);
        assert_eq!(linux_runtime::decode_wait_status(st), 42);

        // 2. Missing binary surfaces STAGE_EXEC + ENOENT on err_r.
        let (pid, err_r) = spawn_pid1_init_test_child(
            "/nonexistent-hack-pid1-init-bin",
            &["/nonexistent-hack-pid1-init-bin"],
            None,
        );
        match unix_helpers::read_fd_until_eof_outcome(err_r.as_raw_fd(), 8, Duration::from_secs(5))
        {
            unix_helpers::PipeReadOutcome::Eof(bytes) if bytes.len() >= 5 => {
                assert_eq!(bytes[0], linux_runtime::STAGE_EXEC);
                let errno = i32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
                assert_eq!(errno, libc::ENOENT);
            }
            other => panic!("expected STAGE_EXEC ENOENT, got {other:?}"),
        }
        let mut st = 0;
        assert_eq!(unsafe { libc::waitpid(pid, &mut st, 0) }, pid);

        // 3. SIGTERM and SIGINT are forwarded promptly and sibling pipe fd is closed before exit.
        for (sig, expected_exit) in [(libc::SIGTERM, 143), (libc::SIGINT, 130)] {
            let (sib_r, sib_w) = linux_runtime::create_cloexec_pipe().unwrap();
            let (pid, err_r) =
                spawn_pid1_init_test_child("/bin/sleep", &["sleep", "30"], Some(sib_w.as_raw_fd()));
            drop(sib_w);
            assert!(matches!(
                unix_helpers::read_fd_until_eof_outcome(
                    err_r.as_raw_fd(),
                    8,
                    Duration::from_secs(5)
                ),
                unix_helpers::PipeReadOutcome::Eof(ref b) if b.is_empty()
            ));
            // Sibling pipe must hit EOF immediately while `sleep 30` is still alive!
            assert!(
                matches!(
                    unix_helpers::read_fd_until_eof_outcome(
                        sib_r.as_raw_fd(),
                        8,
                        Duration::from_secs(2)
                    ),
                    unix_helpers::PipeReadOutcome::Eof(ref b) if b.is_empty()
                ),
                "PID 1 init shim must close inherited sibling fds immediately"
            );

            let t0 = Instant::now();
            assert_eq!(unsafe { libc::kill(pid, sig) }, 0);
            let mut st = 0;
            assert_eq!(unsafe { libc::waitpid(pid, &mut st, 0) }, pid);
            assert!(
                t0.elapsed() < Duration::from_secs(2),
                "signal {sig} forwarding must complete promptly"
            );
            assert_eq!(linux_runtime::decode_wait_status(st), expected_exit);
        }

        // 4. Adopted orphan grandchild is reaped by PID 1 while workload continues running.
        let dir = std::env::temp_dir().join(format!("hack-pid1-orphan-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let orphan_pid_file = dir.join("orphan.pid");
        let _ = std::fs::remove_file(&orphan_pid_file);
        let script = format!(
            "sh -c 'sleep 0.05 & echo $! > {}' && sleep 10",
            orphan_pid_file.display()
        );
        let (pid, err_r) = spawn_pid1_init_test_child("/bin/sh", &["sh", "-c", &script], None);
        assert!(matches!(
            unix_helpers::read_fd_until_eof_outcome(err_r.as_raw_fd(), 8, Duration::from_secs(5)),
            unix_helpers::PipeReadOutcome::Eof(ref b) if b.is_empty()
        ));

        let deadline = Instant::now() + Duration::from_secs(3);
        let orphan_pid: i32 = loop {
            if let Ok(raw) = std::fs::read_to_string(&orphan_pid_file)
                && let Ok(p) = raw.trim().parse::<i32>()
            {
                break p;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for orphan pid"
            );
            std::thread::sleep(Duration::from_millis(20));
        };

        // Wait until the orphan grandchild is completely reaped (not left as a zombie!).
        let reap_deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if unsafe { libc::kill(orphan_pid, 0) } != 0
                && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                break;
            }
            assert!(
                Instant::now() < reap_deadline,
                "orphan grandchild {orphan_pid} remained unreaped/zombie"
            );
            std::thread::sleep(Duration::from_millis(20));
        }

        // Workload (sleep 10) must STILL be alive after orphan reaping, then exit cleanly on SIGTERM.
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        let mut st = 0;
        assert_eq!(unsafe { libc::waitpid(pid, &mut st, 0) }, pid);

        // 5. Unexpected monitor death (SIGKILL) terminates both PID 1 init shim and PID 2 workload
        //    via PR_SET_PDEATHSIG rather than leaving orphaned live processes behind.
        let workload_pid_file = dir.join("workload.pid");
        let _ = std::fs::remove_file(&workload_pid_file);
        let mon_script = format!("echo $$ > {} && exec sleep 30", workload_pid_file.display());
        let exec_c = std::ffi::CString::new("/bin/sh").unwrap();
        let arg0 = std::ffi::CString::new("sh").unwrap();
        let arg1 = std::ffi::CString::new("-c").unwrap();
        let arg2 = std::ffi::CString::new(mon_script).unwrap();
        let argv_ptrs = [
            arg0.as_ptr(),
            arg1.as_ptr(),
            arg2.as_ptr(),
            std::ptr::null(),
        ];
        let env0 = std::ffi::CString::new("PATH=/usr/local/bin:/usr/bin:/bin").unwrap();
        let env_ptrs = [env0.as_ptr(), std::ptr::null()];
        let (pid_r, pid_w) = linux_runtime::create_cloexec_pipe().unwrap();
        let (err_r, err_w) = linux_runtime::create_cloexec_pipe().unwrap();
        let monitor = unsafe { libc::fork() };
        assert!(monitor >= 0);
        if monitor == 0 {
            unsafe {
                let _ = libc::close(pid_r.as_raw_fd());
                let _ = libc::close(err_r.as_raw_fd());
                let monitor_self_pidfd =
                    linux_runtime::open_self_pidfd_for_child(err_w.as_raw_fd());
                let gpid = libc::fork();
                if gpid < 0 {
                    libc::_exit(98);
                }
                if gpid == 0 {
                    let _ = libc::close(pid_w.as_raw_fd());
                    linux_runtime::run_container_pid1_init(
                        err_w.as_raw_fd(),
                        Some(monitor_self_pidfd),
                        std::slice::from_ref(&exec_c),
                        &argv_ptrs,
                        &env_ptrs,
                    );
                }
                let _ = libc::close(monitor_self_pidfd);
                let bytes = (gpid as i32).to_be_bytes();
                let _ = libc::write(pid_w.as_raw_fd(), bytes.as_ptr().cast(), 4);
                let _ = libc::close(pid_w.as_raw_fd());
                let _ = libc::close(err_w.as_raw_fd());
                linux_runtime::wait_for_workload(gpid);
            }
        }
        drop(pid_w);
        drop(err_w);
        let pid1_bytes = match unix_helpers::read_fd_until_eof_outcome(
            pid_r.as_raw_fd(),
            4,
            Duration::from_secs(5),
        ) {
            unix_helpers::PipeReadOutcome::Eof(b) if b.len() == 4 => b,
            other => panic!("failed reading monitor child pid1: {other:?}"),
        };
        let pid1 = i32::from_be_bytes([pid1_bytes[0], pid1_bytes[1], pid1_bytes[2], pid1_bytes[3]]);
        assert!(matches!(
            unix_helpers::read_fd_until_eof_outcome(err_r.as_raw_fd(), 8, Duration::from_secs(5)),
            unix_helpers::PipeReadOutcome::Eof(ref b) if b.is_empty()
        ));
        let wpid_deadline = Instant::now() + Duration::from_secs(3);
        let pid2: i32 = loop {
            if let Ok(raw) = std::fs::read_to_string(&workload_pid_file)
                && let Ok(p) = raw.trim().parse::<i32>()
            {
                break p;
            }
            assert!(
                Instant::now() < wpid_deadline,
                "timed out waiting for workload pid2"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(unsafe { libc::kill(pid1, 0) }, 0);
        assert_eq!(unsafe { libc::kill(pid2, 0) }, 0);

        // Kill the monitor abruptly; both PID 1 and PID 2 must exit promptly via PR_SET_PDEATHSIG.
        assert_eq!(unsafe { libc::kill(monitor, libc::SIGKILL) }, 0);
        let mut mon_st = 0;
        assert_eq!(unsafe { libc::waitpid(monitor, &mut mon_st, 0) }, monitor);
        let is_dead = |p: i32| -> bool {
            let mut st = 0;
            if unsafe { libc::waitpid(p, &mut st, libc::WNOHANG) } == p {
                return true;
            }
            if unsafe { libc::kill(p, 0) } != 0
                && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return true;
            }
            if let Ok(stat) = std::fs::read_to_string(format!("/proc/{p}/stat"))
                && let Some(idx) = stat.rfind(')')
                && let Some(state) = stat[idx + 1..].trim_start().chars().next()
            {
                return matches!(state, 'Z' | 'X' | 'x');
            }
            false
        };
        let death_deadline = Instant::now() + Duration::from_secs(3);
        let mut p1_gone = false;
        let mut p2_gone = false;
        loop {
            p1_gone = p1_gone || is_dead(pid1);
            p2_gone = p2_gone || is_dead(pid2);
            if p1_gone && p2_gone {
                break;
            }
            assert!(
                Instant::now() < death_deadline,
                "monitor SIGKILL left pid1={pid1} (gone={p1_gone}) or pid2={pid2} (gone={p2_gone}) alive"
            );
            std::thread::sleep(Duration::from_millis(20));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pid1_init_in_real_pid_namespace_forwards_sigterm_despite_signal_unkillable() {
        use std::ffi::CString;
        use std::os::fd::AsRawFd;
        use std::time::{Duration, Instant};

        if unsafe { libc::geteuid() } != 0 {
            return;
        }

        // UID 0 does not guarantee CAP_SYS_ADMIN (e.g. restricted root inside unprivileged Docker).
        // Probe `unshare(CLONE_NEWPID)` in a disposable child so unavailable namespace privileges
        // skip cleanly rather than panicking on an empty PID pipe.
        let (probe_r, probe_w) = linux_runtime::create_cloexec_pipe().unwrap();
        let probe = unsafe { libc::fork() };
        assert!(probe >= 0);
        if probe == 0 {
            unsafe {
                let _ = libc::close(probe_r.as_raw_fd());
                let errno = if libc::unshare(libc::CLONE_NEWPID) == 0 {
                    0i32
                } else {
                    io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or(libc::EPERM)
                };
                let bytes = errno.to_be_bytes();
                let _ = libc::write(probe_w.as_raw_fd(), bytes.as_ptr().cast(), 4);
                let _ = libc::close(probe_w.as_raw_fd());
                libc::_exit(0);
            }
        }
        drop(probe_w);
        let probe_bytes = match unix_helpers::read_fd_until_eof_outcome(
            probe_r.as_raw_fd(),
            4,
            Duration::from_secs(5),
        ) {
            unix_helpers::PipeReadOutcome::Eof(b) if b.len() == 4 => b,
            other => panic!("CLONE_NEWPID capability probe failed unexpectedly: {other:?}"),
        };
        let mut probe_st = 0;
        assert_eq!(unsafe { libc::waitpid(probe, &mut probe_st, 0) }, probe);
        let probe_errno = i32::from_be_bytes([
            probe_bytes[0],
            probe_bytes[1],
            probe_bytes[2],
            probe_bytes[3],
        ]);
        if matches!(probe_errno, libc::EPERM | libc::EACCES | libc::ENOSYS) {
            return;
        }
        assert_eq!(
            probe_errno, 0,
            "unexpected CLONE_NEWPID probe errno: {probe_errno}"
        );

        let exec_c = CString::new("/bin/sleep").unwrap();
        let arg0 = CString::new("sleep").unwrap();
        let arg1 = CString::new("30").unwrap();
        let argv_ptrs = [arg0.as_ptr(), arg1.as_ptr(), std::ptr::null()];
        let env0 = CString::new("PATH=/usr/local/bin:/usr/bin:/bin").unwrap();
        let env_ptrs = [env0.as_ptr(), std::ptr::null()];

        // 1. Real CLONE_NEWPID PID 1 after `apply_workload_privileges` forwards SIGTERM & SIGINT
        //    despite `SIGNAL_UNKILLABLE`.
        for (sig, expected_exit) in [(libc::SIGTERM, 143), (libc::SIGINT, 130)] {
            let (pid_r, pid_w) = linux_runtime::create_cloexec_pipe().unwrap();
            let (err_r, err_w) = linux_runtime::create_cloexec_pipe().unwrap();
            let monitor = unsafe { libc::fork() };
            assert!(monitor >= 0);
            if monitor == 0 {
                unsafe {
                    let _ = libc::close(pid_r.as_raw_fd());
                    let _ = libc::close(err_r.as_raw_fd());
                    if libc::unshare(libc::CLONE_NEWPID) != 0 {
                        libc::_exit(99);
                    }
                    let monitor_self_pidfd =
                        linux_runtime::open_self_pidfd_for_child(err_w.as_raw_fd());
                    let gpid = libc::fork();
                    if gpid < 0 {
                        libc::_exit(98);
                    }
                    if gpid == 0 {
                        let _ = libc::close(pid_w.as_raw_fd());
                        linux_runtime::rearm_pdeathsig_and_verify_parent(
                            Some(monitor_self_pidfd),
                            libc::getppid(),
                            err_w.as_raw_fd(),
                            linux_runtime::STAGE_EXEC,
                        );
                        linux_runtime::apply_workload_privileges(
                            WorkloadPrivilegePolicy::default_unprivileged(),
                            Some(monitor_self_pidfd),
                            err_w.as_raw_fd(),
                        );
                        linux_runtime::run_container_pid1_init(
                            err_w.as_raw_fd(),
                            Some(monitor_self_pidfd),
                            std::slice::from_ref(&exec_c),
                            &argv_ptrs,
                            &env_ptrs,
                        );
                    }
                    let _ = libc::close(monitor_self_pidfd);
                    let bytes = (gpid as i32).to_be_bytes();
                    let _ = libc::write(pid_w.as_raw_fd(), bytes.as_ptr().cast(), 4);
                    let _ = libc::close(pid_w.as_raw_fd());
                    let _ = libc::close(err_w.as_raw_fd());
                    linux_runtime::wait_for_workload(gpid);
                }
            }
            drop(pid_w);
            drop(err_w);

            let pid_bytes = match unix_helpers::read_fd_until_eof_outcome(
                pid_r.as_raw_fd(),
                4,
                Duration::from_secs(5),
            ) {
                unix_helpers::PipeReadOutcome::Eof(b) if b.len() == 4 => b,
                other => panic!("failed reading real pid1 pid: {other:?}"),
            };
            let pid1 = i32::from_be_bytes([pid_bytes[0], pid_bytes[1], pid_bytes[2], pid_bytes[3]]);
            assert!(matches!(
                unix_helpers::read_fd_until_eof_outcome(
                    err_r.as_raw_fd(),
                    8,
                    Duration::from_secs(5)
                ),
                unix_helpers::PipeReadOutcome::Eof(ref b) if b.is_empty()
            ));

            let t0 = Instant::now();
            assert_eq!(unsafe { libc::kill(pid1, sig) }, 0);
            let mut st = 0;
            assert_eq!(unsafe { libc::waitpid(monitor, &mut st, 0) }, monitor);
            assert!(
                t0.elapsed() < Duration::from_secs(2),
                "real CLONE_NEWPID PID 1 must forward signal {sig} promptly"
            );
            assert_eq!(linux_runtime::decode_wait_status(st), expected_exit);
        }

        // 2. Real CLONE_NEWPID PID 1 after `apply_workload_privileges` (credential drop!) STILL
        //    dies immediately via re-armed `PR_SET_PDEATHSIG` if the monitor is SIGKILLed.
        let (pid_r, pid_w) = linux_runtime::create_cloexec_pipe().unwrap();
        let (err_r, err_w) = linux_runtime::create_cloexec_pipe().unwrap();
        let monitor = unsafe { libc::fork() };
        assert!(monitor >= 0);
        if monitor == 0 {
            unsafe {
                let _ = libc::close(pid_r.as_raw_fd());
                let _ = libc::close(err_r.as_raw_fd());
                if libc::unshare(libc::CLONE_NEWPID) != 0 {
                    libc::_exit(99);
                }
                let monitor_self_pidfd =
                    linux_runtime::open_self_pidfd_for_child(err_w.as_raw_fd());
                let gpid = libc::fork();
                if gpid < 0 {
                    libc::_exit(98);
                }
                if gpid == 0 {
                    let _ = libc::close(pid_w.as_raw_fd());
                    linux_runtime::rearm_pdeathsig_and_verify_parent(
                        Some(monitor_self_pidfd),
                        libc::getppid(),
                        err_w.as_raw_fd(),
                        linux_runtime::STAGE_EXEC,
                    );
                    linux_runtime::apply_workload_privileges(
                        WorkloadPrivilegePolicy::default_unprivileged(),
                        Some(monitor_self_pidfd),
                        err_w.as_raw_fd(),
                    );
                    linux_runtime::run_container_pid1_init(
                        err_w.as_raw_fd(),
                        Some(monitor_self_pidfd),
                        std::slice::from_ref(&exec_c),
                        &argv_ptrs,
                        &env_ptrs,
                    );
                }
                let _ = libc::close(monitor_self_pidfd);
                let bytes = (gpid as i32).to_be_bytes();
                let _ = libc::write(pid_w.as_raw_fd(), bytes.as_ptr().cast(), 4);
                let _ = libc::close(pid_w.as_raw_fd());
                let _ = libc::close(err_w.as_raw_fd());
                linux_runtime::wait_for_workload(gpid);
            }
        }
        drop(pid_w);
        drop(err_w);
        let pid_bytes = match unix_helpers::read_fd_until_eof_outcome(
            pid_r.as_raw_fd(),
            4,
            Duration::from_secs(5),
        ) {
            unix_helpers::PipeReadOutcome::Eof(b) if b.len() == 4 => b,
            other => panic!("failed reading real pid1 pid for monitor-death test: {other:?}"),
        };
        let pid1 = i32::from_be_bytes([pid_bytes[0], pid_bytes[1], pid_bytes[2], pid_bytes[3]]);
        assert!(matches!(
            unix_helpers::read_fd_until_eof_outcome(err_r.as_raw_fd(), 8, Duration::from_secs(5)),
            unix_helpers::PipeReadOutcome::Eof(ref b) if b.is_empty()
        ));
        assert_eq!(unsafe { libc::kill(pid1, 0) }, 0);
        assert_eq!(unsafe { libc::kill(monitor, libc::SIGKILL) }, 0);
        let mut st = 0;
        assert_eq!(unsafe { libc::waitpid(monitor, &mut st, 0) }, monitor);
        let death_deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let mut reap_st = 0;
            let reaped = unsafe { libc::waitpid(pid1, &mut reap_st, libc::WNOHANG) } == pid1;
            let esrch = unsafe { libc::kill(pid1, 0) } != 0
                && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            let zombie = std::fs::read_to_string(format!("/proc/{pid1}/stat"))
                .ok()
                .and_then(|stat| {
                    stat.rfind(')')
                        .and_then(|idx| stat[idx + 1..].trim_start().chars().next())
                })
                .is_some_and(|c| matches!(c, 'Z' | 'X' | 'x'));
            if reaped || esrch || zombie {
                break;
            }
            assert!(
                Instant::now() < death_deadline,
                "CLONE_NEWPID PID 1 survived monitor SIGKILL after apply_workload_privileges"
            );
            std::thread::sleep(Duration::from_millis(20));
        }

        // 3. Deterministic credential-drop race inside CLONE_NEWPID (where `getppid() == 0`):
        //    pause PID 1 right after `setresgid`/`setresuid` clears `PR_SET_PDEATHSIG`.
        //    First run a positive control (monitor stays alive) proving the UID-65534 workload can
        //    write the marker; then run the race case (SIGKILL monitor during the window) proving
        //    the inherited `monitor_self_pidfd` aborts PID 1 before the workload ever executes.
        let race_dir =
            std::env::temp_dir().join(format!("hack-pid1-cred-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&race_dir);
        std::fs::create_dir_all(&race_dir).unwrap();
        std::fs::set_permissions(
            &race_dir,
            std::os::unix::fs::PermissionsExt::from_mode(0o777),
        )
        .unwrap();

        for kill_monitor_in_window in [false, true] {
            let marker = race_dir.join(if kill_monitor_in_window {
                "must-not-run"
            } else {
                "control-ran"
            });
            let _ = std::fs::remove_file(&marker);
            let race_script = format!("echo ran > {} && exec sleep 30", marker.display());
            let race_exec = CString::new("/bin/sh").unwrap();
            let race_a0 = CString::new("sh").unwrap();
            let race_a1 = CString::new("-c").unwrap();
            let race_a2 = CString::new(race_script).unwrap();
            let race_argv = [
                race_a0.as_ptr(),
                race_a1.as_ptr(),
                race_a2.as_ptr(),
                std::ptr::null(),
            ];
            let (pid_r, pid_w) = linux_runtime::create_cloexec_pipe().unwrap();
            let (err_r, err_w) = linux_runtime::create_cloexec_pipe().unwrap();
            let (cred_r, cred_w) = linux_runtime::create_cloexec_pipe().unwrap();
            let (go_r, go_w) = linux_runtime::create_cloexec_pipe().unwrap();
            let monitor = unsafe { libc::fork() };
            assert!(monitor >= 0);
            if monitor == 0 {
                unsafe {
                    let _ = libc::close(pid_r.as_raw_fd());
                    let _ = libc::close(err_r.as_raw_fd());
                    let _ = libc::close(cred_r.as_raw_fd());
                    let _ = libc::close(go_w.as_raw_fd());
                    if libc::unshare(libc::CLONE_NEWPID) != 0 {
                        libc::_exit(99);
                    }
                    let monitor_self_pidfd =
                        linux_runtime::open_self_pidfd_for_child(err_w.as_raw_fd());
                    let gpid = libc::fork();
                    if gpid < 0 {
                        libc::_exit(98);
                    }
                    if gpid == 0 {
                        let _ = libc::close(pid_w.as_raw_fd());
                        // Arm PDEATHSIG, then drop credentials (which clears PDEATHSIG in Linux!).
                        if libc::prctl(
                            libc::PR_SET_PDEATHSIG,
                            libc::SIGKILL as libc::c_ulong,
                            0,
                            0,
                            0,
                        ) != 0
                            || libc::getppid() != 0
                            || libc::setresgid(
                                DEFAULT_WORKLOAD_GID,
                                DEFAULT_WORKLOAD_GID,
                                DEFAULT_WORKLOAD_GID,
                            ) != 0
                            || libc::setresuid(
                                DEFAULT_WORKLOAD_UID,
                                DEFAULT_WORKLOAD_UID,
                                DEFAULT_WORKLOAD_UID,
                            ) != 0
                        {
                            libc::_exit(97);
                        }
                        // Signal parent that we are inside the post-cred-drop, pre-rearm window.
                        let _ = libc::write(cred_w.as_raw_fd(), b"1".as_ptr().cast(), 1);
                        let _ = libc::close(cred_w.as_raw_fd());
                        // Wait until parent either leaves monitor alive or kills monitor and closes `go_w`.
                        let mut b = [0u8; 1];
                        let _ = libc::read(go_r.as_raw_fd(), b.as_mut_ptr().cast(), 1);
                        let _ = libc::close(go_r.as_raw_fd());
                        linux_runtime::run_container_pid1_init(
                            err_w.as_raw_fd(),
                            Some(monitor_self_pidfd),
                            std::slice::from_ref(&race_exec),
                            &race_argv,
                            &env_ptrs,
                        );
                    }
                    let _ = libc::close(monitor_self_pidfd);
                    let _ = libc::close(cred_w.as_raw_fd());
                    let _ = libc::close(go_r.as_raw_fd());
                    let bytes = (gpid as i32).to_be_bytes();
                    let _ = libc::write(pid_w.as_raw_fd(), bytes.as_ptr().cast(), 4);
                    let _ = libc::close(pid_w.as_raw_fd());
                    let _ = libc::close(err_w.as_raw_fd());
                    linux_runtime::wait_for_workload(gpid);
                }
            }
            drop(pid_w);
            drop(err_w);
            drop(cred_w);
            drop(go_r);
            let pid_bytes = match unix_helpers::read_fd_until_eof_outcome(
                pid_r.as_raw_fd(),
                4,
                Duration::from_secs(5),
            ) {
                unix_helpers::PipeReadOutcome::Eof(b) if b.len() == 4 => b,
                other => panic!("failed reading cred-race pid1: {other:?}"),
            };
            let race_pid1 =
                i32::from_be_bytes([pid_bytes[0], pid_bytes[1], pid_bytes[2], pid_bytes[3]]);
            assert!(matches!(
                unix_helpers::read_fd_until_eof_outcome(
                    cred_r.as_raw_fd(),
                    4,
                    Duration::from_secs(5)
                ),
                unix_helpers::PipeReadOutcome::Eof(ref b) if b == b"1"
            ));

            if kill_monitor_in_window {
                // Kill and reap monitor while PID 1 is paused in the post-cred-drop window.
                assert_eq!(unsafe { libc::kill(monitor, libc::SIGKILL) }, 0);
                let mut st = 0;
                assert_eq!(unsafe { libc::waitpid(monitor, &mut st, 0) }, monitor);
            }
            // Release PID 1 into `run_container_pid1_init`.
            drop(go_w);
            assert!(matches!(
                unix_helpers::read_fd_until_eof_outcome(
                    err_r.as_raw_fd(),
                    8,
                    Duration::from_secs(5)
                ),
                unix_helpers::PipeReadOutcome::Eof(ref b) if b.is_empty()
            ));

            if kill_monitor_in_window {
                let race_deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    let mut reap_st = 0;
                    let reaped = unsafe { libc::waitpid(race_pid1, &mut reap_st, libc::WNOHANG) }
                        == race_pid1;
                    let esrch = unsafe { libc::kill(race_pid1, 0) } != 0
                        && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
                    let zombie = std::fs::read_to_string(format!("/proc/{race_pid1}/stat"))
                        .ok()
                        .and_then(|stat| {
                            stat.rfind(')')
                                .and_then(|idx| stat[idx + 1..].trim_start().chars().next())
                        })
                        .is_some_and(|c| matches!(c, 'Z' | 'X' | 'x'));
                    if reaped || esrch || zombie {
                        break;
                    }
                    assert!(
                        Instant::now() < race_deadline,
                        "CLONE_NEWPID PID 1 survived monitor death during post-credential-drop window"
                    );
                    std::thread::sleep(Duration::from_millis(20));
                }
                assert!(
                    !marker.exists(),
                    "workload must not execute when monitor died during credential transition"
                );
            } else {
                // Positive control: with monitor alive, the UID-65534 workload must write the marker.
                let ctrl_deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    if let Ok(contents) = std::fs::read_to_string(&marker)
                        && contents.trim() == "ran"
                    {
                        break;
                    }
                    assert!(
                        Instant::now() < ctrl_deadline,
                        "positive control UID-65534 workload failed to write marker"
                    );
                    std::thread::sleep(Duration::from_millis(20));
                }
                assert_eq!(unsafe { libc::kill(race_pid1, libc::SIGTERM) }, 0);
                let mut st = 0;
                assert_eq!(unsafe { libc::waitpid(monitor, &mut st, 0) }, monitor);
                assert_eq!(linux_runtime::decode_wait_status(st), 143);
            }
        }
        let _ = std::fs::remove_dir_all(&race_dir);
    }

    #[test]
    fn resolve_container_bind_mounts_enforces_registered_roots_longest_match_and_readonly() {
        let mut registered = HashMap::new();
        registered.insert(
            "workspace".to_owned(),
            RegisteredGuestMount {
                guest_path: PathBuf::from("/mnt/shares/work/"),
                readonly: false,
                dev_ino: Some((10, 100)),
            },
        );
        registered.insert(
            "secrets_ro".to_owned(),
            RegisteredGuestMount {
                guest_path: PathBuf::from("/mnt/shares/work/readonly"),
                readonly: true,
                dev_ino: Some((10, 200)),
            },
        );

        // Allowed RW subpath under RW share, and RO subpath under nested RO share.
        let ok = resolve_container_bind_mounts(
            vec![
                ContainerBindMount {
                    source: "/mnt/shares/work/data".into(),
                    target: "/data".into(),
                    readonly: false,
                },
                ContainerBindMount {
                    source: "/mnt/shares/work/readonly/cfg".into(),
                    target: "/cfg".into(),
                    readonly: true,
                },
            ],
            &registered,
        )
        .expect("valid mounts must resolve");
        assert_eq!(ok[0].allowed_root, PathBuf::from("/mnt/shares/work"));
        assert_eq!(ok[0].expected_root_dev_ino, Some((10, 100)));
        assert_eq!(
            ok[1].allowed_root,
            PathBuf::from("/mnt/shares/work/readonly")
        );
        assert_eq!(ok[1].expected_root_dev_ino, Some((10, 200)));

        // Longest matching root `/mnt/shares/work/readonly` is RO -> RW request rejected.
        assert!(
            resolve_container_bind_mounts(
                vec![ContainerBindMount {
                    source: "/mnt/shares/work/readonly/cfg".into(),
                    target: "/cfg".into(),
                    readonly: false,
                }],
                &registered,
            )
            .is_err()
        );

        // Prefix collision (`/mnt/shares/work2` is NOT under `/mnt/shares/work`).
        assert!(
            resolve_container_bind_mounts(
                vec![ContainerBindMount {
                    source: "/mnt/shares/work2".into(),
                    target: "/data".into(),
                    readonly: true,
                }],
                &registered,
            )
            .is_err()
        );

        // Unregistered host path rejected.
        assert!(
            resolve_container_bind_mounts(
                vec![ContainerBindMount {
                    source: "/etc".into(),
                    target: "/host-etc".into(),
                    readonly: true,
                }],
                &registered,
            )
            .is_err()
        );

        // Executable PATH candidates preserve literal POSIX PATH components (spaces, relative,
        // `..`, empty CWD entries, and trailing slashes).
        assert_eq!(
            build_container_exec_candidates(
                "mounted-tool",
                &["PATH=bin: /with space:/opt/../usr/bin::/".into()]
            ),
            vec![
                "bin/mounted-tool".to_owned(),
                " /with space/mounted-tool".to_owned(),
                "/opt/../usr/bin/mounted-tool".to_owned(),
                "./mounted-tool".to_owned(),
                "/mounted-tool".to_owned(),
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn container_bind_mounts_persist_enforce_ro_order_nested_and_reject_symlinks_and_files() {
        use std::ffi::CString;
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::{PermissionsExt, symlink};
        use std::time::Duration;

        if unsafe { libc::geteuid() } != 0 {
            return;
        }
        // Probe CLONE_NEWNS + open_tree/mount_setattr capability in a disposable child so
        // restricted root skips cleanly.
        let (probe_r, probe_w) = linux_runtime::create_cloexec_pipe().unwrap();
        let probe = unsafe { libc::fork() };
        assert!(probe >= 0);
        if probe == 0 {
            unsafe {
                let _ = libc::close(probe_r.as_raw_fd());
                let errno = if libc::unshare(libc::CLONE_NEWNS) == 0
                    && libc::mount(
                        std::ptr::null(),
                        c"/".as_ptr(),
                        std::ptr::null(),
                        libc::MS_REC | libc::MS_PRIVATE,
                        std::ptr::null(),
                    ) == 0
                {
                    0i32
                } else {
                    io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or(libc::EPERM)
                };
                let bytes = errno.to_be_bytes();
                let _ = libc::write(probe_w.as_raw_fd(), bytes.as_ptr().cast(), 4);
                let _ = libc::close(probe_w.as_raw_fd());
                libc::_exit(0);
            }
        }
        drop(probe_w);
        let probe_bytes = match unix_helpers::read_fd_until_eof_outcome(
            probe_r.as_raw_fd(),
            4,
            Duration::from_secs(5),
        ) {
            unix_helpers::PipeReadOutcome::Eof(b) if b.len() == 4 => b,
            other => panic!("CLONE_NEWNS capability probe failed unexpectedly: {other:?}"),
        };
        let mut st = 0;
        assert_eq!(unsafe { libc::waitpid(probe, &mut st, 0) }, probe);
        let probe_errno = i32::from_be_bytes([
            probe_bytes[0],
            probe_bytes[1],
            probe_bytes[2],
            probe_bytes[3],
        ]);
        if matches!(probe_errno, libc::EPERM | libc::EACCES | libc::ENOSYS) {
            return;
        }
        assert_eq!(probe_errno, 0, "unexpected probe errno: {probe_errno}");

        let base = std::env::temp_dir().join(format!("hack-bind-mounts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let share_root = base.join("share");
        let app_dir = share_root.join("app");
        let app_bin_dir = app_dir.join("bin");
        let app_cache_in_app = app_dir.join("cache");
        let cache_src = share_root.join("cache-rw");
        let data_src = share_root.join("pgdata");
        let reg_file = share_root.join("regular.txt");
        let merged = base.join("merged");
        std::fs::create_dir_all(&app_bin_dir).unwrap();
        std::fs::create_dir_all(&app_cache_in_app).unwrap();
        std::fs::create_dir_all(&cache_src).unwrap();
        std::fs::create_dir_all(&data_src).unwrap();
        std::fs::create_dir_all(&merged).unwrap();
        std::fs::write(&reg_file, b"file").unwrap();
        std::fs::write(app_dir.join("index.txt"), b"hello").unwrap();
        let mounted_tool = app_bin_dir.join("mounted-tool");
        std::fs::write(&mounted_tool, b"#!/bin/sh\nexit 42\n").unwrap();
        std::fs::set_permissions(&mounted_tool, PermissionsExt::from_mode(0o755)).unwrap();
        symlink("/etc", share_root.join("evil-link")).unwrap();
        // Intermediate symlink in allowed_root (`base/root-sym -> base/share`).
        symlink(&share_root, base.join("root-sym")).unwrap();
        symlink("/etc", merged.join("target-link")).unwrap();
        std::fs::write(merged.join("target-file"), b"not-a-dir").unwrap();

        let share_dev_ino = capture_registered_mount_dev_ino(share_root.to_str().unwrap()).unwrap();

        let run_mount_case = |mounts: Vec<ContainerBindMountInput>,
                              check_fn: fn() -> i32|
         -> Result<i32, (u8, i32)> {
            let prepared = linux_runtime::prepare_bind_mounts(&mounts).unwrap();
            let merged_c = CString::new(merged.to_str().unwrap()).unwrap();
            let (err_r, err_w) = linux_runtime::create_cloexec_pipe().unwrap();
            let pid = unsafe { libc::fork() };
            assert!(pid >= 0);
            if pid == 0 {
                unsafe {
                    let _ = libc::close(err_r.as_raw_fd());
                    if libc::unshare(libc::CLONE_NEWNS) != 0 {
                        libc::_exit(99);
                    }
                    if libc::mount(
                        std::ptr::null(),
                        c"/".as_ptr(),
                        std::ptr::null(),
                        libc::MS_REC | libc::MS_PRIVATE,
                        std::ptr::null(),
                    ) != 0
                    {
                        libc::_exit(98);
                    }
                    let merged_fd = libc::open(
                        merged_c.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                    );
                    if merged_fd < 0 {
                        libc::_exit(97);
                    }
                    linux_runtime::apply_container_bind_mounts(
                        merged_fd,
                        &prepared,
                        err_w.as_raw_fd(),
                    );
                    if libc::fchdir(merged_fd) != 0
                        || libc::chroot(c".".as_ptr()) != 0
                        || libc::chdir(c"/".as_ptr()) != 0
                    {
                        libc::_exit(96);
                    }
                    let _ = libc::close(merged_fd);
                    let _ = libc::close(err_w.as_raw_fd());
                    libc::_exit(check_fn());
                }
            }
            drop(err_w);
            let err_bytes = match unix_helpers::read_fd_until_eof_outcome(
                err_r.as_raw_fd(),
                8,
                Duration::from_secs(5),
            ) {
                unix_helpers::PipeReadOutcome::Eof(b) => b,
                other => panic!("unexpected err_r outcome: {other:?}"),
            };
            let mut status = 0;
            assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
            if err_bytes.len() >= 5 {
                let stage = err_bytes[0];
                let errno =
                    i32::from_be_bytes([err_bytes[1], err_bytes[2], err_bytes[3], err_bytes[4]]);
                Err((stage, errno))
            } else {
                Ok(linux_runtime::decode_wait_status(status))
            }
        };

        // 1. RW persistence + RO enforcement + reverse-ordered nested mounts (`/app/cache` RW over `/app` RO).
        let code = run_mount_case(
            vec![
                // Deliberately pass child before parent to verify depth sorting!
                ContainerBindMountInput {
                    allowed_root: share_root.clone(),
                    expected_root_dev_ino: Some(share_dev_ino),
                    source: cache_src.to_str().unwrap().to_owned(),
                    target: "/app/cache".into(),
                    readonly: false,
                },
                ContainerBindMountInput {
                    allowed_root: share_root.clone(),
                    expected_root_dev_ino: Some(share_dev_ino),
                    source: app_dir.to_str().unwrap().to_owned(),
                    target: "/app".into(),
                    readonly: true,
                },
                ContainerBindMountInput {
                    allowed_root: share_root.clone(),
                    expected_root_dev_ino: Some(share_dev_ino),
                    source: data_src.to_str().unwrap().to_owned(),
                    target: "/var/lib/postgresql/data".into(),
                    readonly: false,
                },
            ],
            || {
                let Ok(idx) = std::fs::read_to_string("/app/index.txt") else {
                    return 10;
                };
                if idx != "hello" {
                    return 11;
                }
                match std::fs::write("/app/denied.txt", b"no") {
                    Err(e) if e.raw_os_error() == Some(libc::EROFS) => {}
                    _ => return 12,
                }
                if std::fs::write("/app/cache/ok.txt", b"cached").is_err() {
                    return 13;
                }
                if std::fs::write("/var/lib/postgresql/data/persisted.txt", b"pg-ok").is_err() {
                    return 14;
                }
                0
            },
        )
        .expect("valid bind mount case must succeed");
        assert_eq!(code, 0);
        assert_eq!(
            std::fs::read_to_string(cache_src.join("ok.txt")).unwrap(),
            "cached"
        );
        assert_eq!(
            std::fs::read_to_string(data_src.join("persisted.txt")).unwrap(),
            "pg-ok"
        );
        assert!(!app_dir.join("denied.txt").exists());

        // 2. Second container sees persisted data cleanly.
        let code2 = run_mount_case(
            vec![ContainerBindMountInput {
                allowed_root: share_root.clone(),
                expected_root_dev_ino: Some(share_dev_ino),
                source: data_src.to_str().unwrap().to_owned(),
                target: "/var/lib/postgresql/data".into(),
                readonly: false,
            }],
            || match std::fs::read_to_string("/var/lib/postgresql/data/persisted.txt") {
                Ok(s) if s == "pg-ok" => 0,
                _ => 20,
            },
        )
        .expect("second container read must succeed");
        assert_eq!(code2, 0);

        // 3. Intermediate symlink inside `allowed_root` is rejected with ELOOP/ENOTDIR.
        let (stage_root_sym, errno_root_sym) = run_mount_case(
            vec![ContainerBindMountInput {
                allowed_root: base.join("root-sym/app"),
                expected_root_dev_ino: None,
                source: base.join("root-sym/app").to_str().unwrap().to_owned(),
                target: "/mnt/symroot".into(),
                readonly: true,
            }],
            || 0,
        )
        .expect_err("intermediate symlink in allowed_root must be rejected");
        assert_eq!(stage_root_sym, linux_runtime::STAGE_BIND_MOUNT);
        assert!(
            matches!(errno_root_sym, libc::ELOOP | libc::ENOTDIR),
            "expected ELOOP or ENOTDIR for intermediate symlink in allowed_root, got {errno_root_sym}"
        );

        // 4. Missing OR mismatched `expected_root_dev_ino` fails closed with EXDEV.
        let err_missing_dev_ino = run_mount_case(
            vec![ContainerBindMountInput {
                allowed_root: share_root.clone(),
                expected_root_dev_ino: None,
                source: app_dir.to_str().unwrap().to_owned(),
                target: "/mnt/missing-identity".into(),
                readonly: true,
            }],
            || 0,
        )
        .expect_err("missing root dev/ino must fail closed");
        assert_eq!(
            err_missing_dev_ino,
            (linux_runtime::STAGE_BIND_MOUNT, libc::EXDEV)
        );
        let err_dev_ino = run_mount_case(
            vec![ContainerBindMountInput {
                allowed_root: share_root.clone(),
                expected_root_dev_ino: Some((share_dev_ino.0, share_dev_ino.1.wrapping_add(1))),
                source: app_dir.to_str().unwrap().to_owned(),
                target: "/mnt/wrong-identity".into(),
                readonly: true,
            }],
            || 0,
        )
        .expect_err("mismatched root dev/ino must be rejected");
        assert_eq!(err_dev_ino, (linux_runtime::STAGE_BIND_MOUNT, libc::EXDEV));

        // 4b. Unregistered submount beneath `allowed_root` is rejected with EXDEV by `openat2(RESOLVE_NO_XDEV)`.
        {
            let submount_dir = share_root.join("unregistered-sub");
            std::fs::create_dir_all(&submount_dir).unwrap();
            let sub_c = CString::new(submount_dir.to_str().unwrap()).unwrap();
            let mounts = vec![ContainerBindMountInput {
                allowed_root: share_root.clone(),
                expected_root_dev_ino: Some(share_dev_ino),
                source: submount_dir.to_str().unwrap().to_owned(),
                target: "/mnt/sub".into(),
                readonly: true,
            }];
            let prepared = linux_runtime::prepare_bind_mounts(&mounts).unwrap();
            let merged_c = CString::new(merged.to_str().unwrap()).unwrap();
            let (err_r, err_w) = linux_runtime::create_cloexec_pipe().unwrap();
            let pid = unsafe { libc::fork() };
            assert!(pid >= 0);
            if pid == 0 {
                unsafe {
                    let _ = libc::close(err_r.as_raw_fd());
                    if libc::unshare(libc::CLONE_NEWNS) != 0
                        || libc::mount(
                            std::ptr::null(),
                            c"/".as_ptr(),
                            std::ptr::null(),
                            libc::MS_REC | libc::MS_PRIVATE,
                            std::ptr::null(),
                        ) != 0
                    {
                        libc::_exit(98);
                    }
                    // Mount a separate tmpfs submount inside `share_root` (NOT registered!).
                    if libc::mount(
                        c"tmpfs".as_ptr(),
                        sub_c.as_ptr(),
                        c"tmpfs".as_ptr(),
                        libc::MS_NOSUID | libc::MS_NODEV,
                        std::ptr::null(),
                    ) != 0
                    {
                        libc::_exit(97);
                    }
                    let merged_fd = libc::open(
                        merged_c.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                    );
                    if merged_fd < 0 {
                        libc::_exit(96);
                    }
                    linux_runtime::apply_container_bind_mounts(
                        merged_fd,
                        &prepared,
                        err_w.as_raw_fd(),
                    );
                    libc::_exit(0);
                }
            }
            drop(err_w);
            let err_bytes = match unix_helpers::read_fd_until_eof_outcome(
                err_r.as_raw_fd(),
                8,
                Duration::from_secs(5),
            ) {
                unix_helpers::PipeReadOutcome::Eof(b) => b,
                other => panic!("unexpected err_r outcome for submount test: {other:?}"),
            };
            let mut status = 0;
            assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
            assert!(
                err_bytes.len() >= 5,
                "unregistered submount crossing must fail closed"
            );
            assert_eq!(err_bytes[0], linux_runtime::STAGE_BIND_MOUNT);
            let errno =
                i32::from_be_bytes([err_bytes[1], err_bytes[2], err_bytes[3], err_bytes[4]]);
            assert_eq!(
                errno,
                libc::EXDEV,
                "expected EXDEV for unregistered submount crossing"
            );
        }

        // 5. Symlink in source rejected with ELOOP or ENOTDIR.
        let (stage_src_sym, errno_src_sym) = run_mount_case(
            vec![ContainerBindMountInput {
                allowed_root: share_root.clone(),
                expected_root_dev_ino: Some(share_dev_ino),
                source: share_root.join("evil-link").to_str().unwrap().to_owned(),
                target: "/mnt/evil".into(),
                readonly: true,
            }],
            || 0,
        )
        .expect_err("source symlink must be rejected");
        assert_eq!(stage_src_sym, linux_runtime::STAGE_BIND_MOUNT);
        assert!(
            matches!(errno_src_sym, libc::ELOOP | libc::ENOTDIR),
            "expected ELOOP or ENOTDIR for source symlink, got {errno_src_sym}"
        );

        // 6. Symlink in container rootfs target rejected with ELOOP or ENOTDIR.
        let (stage_dst_sym, errno_dst_sym) = run_mount_case(
            vec![ContainerBindMountInput {
                allowed_root: share_root.clone(),
                expected_root_dev_ino: Some(share_dev_ino),
                source: app_dir.to_str().unwrap().to_owned(),
                target: "/target-link/sub".into(),
                readonly: true,
            }],
            || 0,
        )
        .expect_err("target symlink must be rejected");
        assert_eq!(stage_dst_sym, linux_runtime::STAGE_BIND_MOUNT);
        assert!(
            matches!(errno_dst_sym, libc::ELOOP | libc::ENOTDIR),
            "expected ELOOP or ENOTDIR for target symlink, got {errno_dst_sym}"
        );

        // 7. Regular file as source or target rejected with ENOTDIR.
        let err_src_file = run_mount_case(
            vec![ContainerBindMountInput {
                allowed_root: share_root.clone(),
                expected_root_dev_ino: Some(share_dev_ino),
                source: reg_file.to_str().unwrap().to_owned(),
                target: "/mnt/file".into(),
                readonly: true,
            }],
            || 0,
        )
        .expect_err("regular file source must be rejected");
        assert_eq!(
            err_src_file,
            (linux_runtime::STAGE_BIND_MOUNT, libc::ENOTDIR)
        );
        let err_dst_file = run_mount_case(
            vec![ContainerBindMountInput {
                allowed_root: share_root.clone(),
                expected_root_dev_ino: Some(share_dev_ino),
                source: app_dir.to_str().unwrap().to_owned(),
                target: "/target-file".into(),
                readonly: true,
            }],
            || 0,
        )
        .expect_err("regular file target must be rejected");
        assert_eq!(
            err_dst_file,
            (linux_runtime::STAGE_BIND_MOUNT, libc::ENOTDIR)
        );

        // 8. Bare executable name supplied ONLY via a bind-mounted directory on a RELATIVE PATH
        //    (`PATH=bin:/bin` with `workdir=/app`) resolves inside the final chroot via
        //    `exec_container_candidates` and exits 42.
        if let (Ok(bin_dev_ino), Ok(lib_dev_ino)) = (
            capture_registered_mount_dev_ino("/bin"),
            capture_registered_mount_dev_ino("/lib"),
        ) && Path::new("/bin/sh").exists()
        {
            let env = vec!["PATH=bin:/bin".to_owned()];
            let exec_cands = linux_runtime::prepare_exec_candidates("mounted-tool", &env).unwrap();
            let argv0 = CString::new("mounted-tool").unwrap();
            let argv_ptrs = [argv0.as_ptr(), std::ptr::null()];
            let env0 = CString::new("PATH=bin:/bin").unwrap();
            let env_ptrs = [env0.as_ptr(), std::ptr::null()];
            let mounts = vec![
                ContainerBindMountInput {
                    allowed_root: share_root.clone(),
                    expected_root_dev_ino: Some(share_dev_ino),
                    source: app_dir.to_str().unwrap().to_owned(),
                    target: "/app".into(),
                    readonly: true,
                },
                ContainerBindMountInput {
                    allowed_root: PathBuf::from("/bin"),
                    expected_root_dev_ino: Some(bin_dev_ino),
                    source: "/bin".into(),
                    target: "/bin".into(),
                    readonly: true,
                },
                ContainerBindMountInput {
                    allowed_root: PathBuf::from("/lib"),
                    expected_root_dev_ino: Some(lib_dev_ino),
                    source: "/lib".into(),
                    target: "/lib".into(),
                    readonly: true,
                },
            ];
            let prepared = linux_runtime::prepare_bind_mounts(&mounts).unwrap();
            let merged_c = CString::new(merged.to_str().unwrap()).unwrap();
            let (err_r, err_w) = linux_runtime::create_cloexec_pipe().unwrap();
            let pid = unsafe { libc::fork() };
            assert!(pid >= 0);
            if pid == 0 {
                unsafe {
                    let _ = libc::close(err_r.as_raw_fd());
                    if libc::unshare(libc::CLONE_NEWNS) != 0
                        || libc::mount(
                            std::ptr::null(),
                            c"/".as_ptr(),
                            std::ptr::null(),
                            libc::MS_REC | libc::MS_PRIVATE,
                            std::ptr::null(),
                        ) != 0
                    {
                        libc::_exit(98);
                    }
                    let merged_fd = libc::open(
                        merged_c.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                    );
                    if merged_fd < 0 {
                        libc::_exit(97);
                    }
                    linux_runtime::apply_container_bind_mounts(
                        merged_fd,
                        &prepared,
                        err_w.as_raw_fd(),
                    );
                    if libc::fchdir(merged_fd) != 0
                        || libc::chroot(c".".as_ptr()) != 0
                        || libc::chdir(c"/app".as_ptr()) != 0
                    {
                        libc::_exit(96);
                    }
                    let _ = libc::close(merged_fd);
                    linux_runtime::exec_container_candidates(
                        &exec_cands,
                        &argv_ptrs,
                        &env_ptrs,
                        err_w.as_raw_fd(),
                    );
                }
            }
            drop(err_w);
            assert!(matches!(
                unix_helpers::read_fd_until_eof_outcome(
                    err_r.as_raw_fd(),
                    8,
                    Duration::from_secs(5)
                ),
                unix_helpers::PipeReadOutcome::Eof(ref b) if b.is_empty()
            ));
            let mut status = 0;
            assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
            assert_eq!(linux_runtime::decode_wait_status(status), 42);
        }

        // 9. Mount namespace isolation: base directory removes cleanly with zero EBUSY!
        std::fs::remove_dir_all(&base).expect("source and merged dirs must not be busy");
    }

    #[test]
    fn bounded_log_ring_evicts_oldest_and_slices_tail_lines_and_max_bytes() {
        let mut ring = BoundedLogRing::new(16);
        ring.push(b"line1\nline2\n");
        assert_eq!(ring.dropped_bytes(), 0);
        assert_eq!(ring.snapshot(0, 64), (b"line1\nline2\n".to_vec(), false, 0));
        assert_eq!(ring.snapshot(1, 64), (b"line2\n".to_vec(), true, 0));
        assert_eq!(ring.snapshot(2, 64), (b"line1\nline2\n".to_vec(), false, 0));

        // Overflow evicts oldest bytes and records exact dropped_bytes.
        ring.push(b"line3\nline4\n");
        // Total pushed = 24 bytes, capacity = 16 -> 8 dropped, retained = "ne2\nline3\nline4\n"
        assert_eq!(ring.dropped_bytes(), 8);
        assert_eq!(
            ring.snapshot(0, 64),
            (b"ne2\nline3\nline4\n".to_vec(), true, 8)
        );
        assert_eq!(ring.snapshot(2, 64), (b"line3\nline4\n".to_vec(), true, 8));
        assert_eq!(ring.snapshot(0, 6), (b"line4\n".to_vec(), true, 8));

        // Single push larger than capacity keeps only the trailing `capacity` bytes.
        let mut big_ring = BoundedLogRing::new(8);
        big_ring.push(b"abc");
        big_ring.push(b"0123456789ABCDEF");
        assert_eq!(big_ring.dropped_bytes(), 3 + 8);
        assert_eq!(big_ring.snapshot(0, 64), (b"89ABCDEF".to_vec(), true, 11));

        // Tail lines without trailing newline still selects the final line cleanly.
        let mut no_nl = BoundedLogRing::new(64);
        no_nl.push(b"first\nsecond\nthird");
        assert_eq!(no_nl.snapshot(1, 64), (b"third".to_vec(), true, 0));
        assert_eq!(no_nl.snapshot(2, 64), (b"second\nthird".to_vec(), true, 0));
    }

    #[test]
    fn bound_container_log_tail_bytes_keeps_newest_within_frame_headroom() {
        let mut big_out = vec![b'a'; 50_000];
        big_out.extend_from_slice(b"OUT_END");
        let mut big_err = vec![b'b'; 50_000];
        big_err.extend_from_slice(b"ERR_END");
        let (out, out_trimmed, err, err_trimmed) =
            bound_container_log_tail_bytes(&big_out, &big_err, MAX_CONTAINER_OUTPUT_BYTES as u32);
        assert!(out.len() + err.len() <= MAX_COMBINED_OUTPUT_BYTES);
        assert!(out_trimmed);
        assert!(err_trimmed);
        assert!(out.ends_with(b"OUT_END"));
        assert!(err.ends_with(b"ERR_END"));

        // Combined budget must strictly hold for small caller-supplied `max_bytes` too.
        let (s_out, s_ot, s_err, s_et) = bound_container_log_tail_bytes(&big_out, &big_err, 1024);
        assert_eq!(s_out.len() + s_err.len(), 1024);
        assert!(s_ot && s_et);
        assert!(s_out.ends_with(b"OUT_END"));
        assert!(s_err.ends_with(b"ERR_END"));

        // Asymmetric streams: short stderr keeps all bytes and stdout gets the remaining budget.
        let (a_out, a_ot, a_err, a_et) = bound_container_log_tail_bytes(b"0123456789AB", b"xy", 10);
        assert_eq!(a_out, b"456789AB");
        assert_eq!(a_err, b"xy");
        assert!(a_ot);
        assert!(!a_et);
        assert_eq!(a_out.len() + a_err.len(), 10);

        // Minimum 1-byte combined budget still never exceeds 1 byte.
        let (m_out, m_ot, m_err, m_et) = bound_container_log_tail_bytes(b"abc", b"xyz", 1);
        assert_eq!(m_out.len() + m_err.len(), 1);
        assert!(m_ot && m_et);
    }

    #[test]
    fn handle_container_logs_validates_and_dispatches() {
        struct LogsMock;
        impl ContainerOps for LogsMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn logs_container(
                &self,
                id: &str,
                _tail_lines: u32,
                _max_bytes: u32,
            ) -> io::Result<ContainerLogsOutcome> {
                if id == "missing" {
                    return Err(io::Error::from(io::ErrorKind::NotFound));
                }
                Ok(ContainerLogsOutcome {
                    stdout: b"hello-stdout\n".to_vec(),
                    stderr: b"hello-stderr\n".to_vec(),
                    stdout_truncated: false,
                    stderr_truncated: true,
                    stdout_dropped_bytes: 0,
                    stderr_dropped_bytes: 42,
                })
            }
        }

        let rt = LogsMock;
        assert_eq!(
            handle_container_logs(&rt, "bad.id".into(), 10, 1024),
            Response::Invalid {}
        );
        assert_eq!(
            handle_container_logs(&rt, "db".into(), MAX_CONTAINER_LOG_TAIL_LINES + 1, 1024),
            Response::Invalid {}
        );
        assert_eq!(
            handle_container_logs(&rt, "db".into(), 10, 0),
            Response::Invalid {}
        );
        assert_eq!(
            handle_container_logs(&rt, "db".into(), 10, MAX_CONTAINER_OUTPUT_BYTES as u32 + 1),
            Response::Invalid {}
        );
        assert_eq!(
            handle_container_logs(&rt, "missing".into(), 10, 1024),
            Response::Absent {}
        );
        assert_eq!(
            handle_container_logs(&rt, "db".into(), 10, 12),
            Response::ContainerLogsResult {
                id: "db".into(),
                stdout: b"tdout\n".to_vec(),
                stderr: b"tderr\n".to_vec(),
                stdout_truncated: true,
                stderr_truncated: true,
                stdout_dropped_bytes: 0,
                stderr_dropped_bytes: 42,
            }
        );
    }

    #[test]
    fn resolves_non_root_container_users_and_rejects_root_or_unknown() {
        let passwd = "\
root:x:0:0:root:/root:/bin/sh
postgres:x:70:70:PostgreSQL:/var/lib/postgresql:/bin/sh
redis:x:999:1000:Redis:/data:/sbin/nologin
root-gid:x:500:0:Bad:/tmp:/bin/sh
root-alias:x:0:70:BadRoot:/root:/bin/sh
sentinel-uid:x:4294967295:70:SentinelUid:/tmp:/bin/sh
sentinel-gid:x:501:4294967295:SentinelGid:/tmp:/bin/sh
";
        let group = "\
root:x:0:
postgres:x:70:
redis:x:1000:
sentinel-grp:x:4294967295:
";

        assert_eq!(
            resolve_user_spec_from_files(None, None, None).unwrap(),
            WorkloadPrivilegePolicy::default_unprivileged()
        );
        assert_eq!(
            resolve_user_spec_from_files(Some(""), None, None).unwrap(),
            WorkloadPrivilegePolicy::default_unprivileged()
        );

        let pg = resolve_user_spec_from_files(Some("postgres"), Some(passwd), None).unwrap();
        assert_eq!((pg.uid, pg.gid), (70, 70));
        assert!(pg.is_fully_unprivileged());

        let redis = resolve_user_spec_from_files(Some("redis"), Some(passwd), None).unwrap();
        assert_eq!((redis.uid, redis.gid), (999, 1000));

        let mixed = resolve_user_spec_from_files(Some("postgres:redis"), Some(passwd), Some(group))
            .unwrap();
        assert_eq!((mixed.uid, mixed.gid), (70, 1000));

        let num_pair = resolve_user_spec_from_files(Some("70:70"), None, None).unwrap();
        assert_eq!((num_pair.uid, num_pair.gid), (70, 70));

        let num_lookup = resolve_user_spec_from_files(Some("999"), Some(passwd), None).unwrap();
        assert_eq!((num_lookup.uid, num_lookup.gid), (999, 1000));

        let num_distroless = resolve_user_spec_from_files(Some("1001"), None, None).unwrap();
        assert_eq!((num_distroless.uid, num_distroless.gid), (1001, 1001));

        for forbidden in [
            "0",
            "0:70",
            "70:0",
            "4294967295",
            "4294967295:70",
            "70:4294967295",
            "root",
            "root:postgres",
            "postgres:root",
            "root-gid",
            "500",
            "root-alias",
            "sentinel-uid",
            "sentinel-gid",
            "501",
            "postgres:sentinel-grp",
            "nonexistent",
            "postgres:nonexistent",
        ] {
            let err = resolve_user_spec_from_files(Some(forbidden), Some(passwd), Some(group))
                .expect_err(&format!("user spec '{forbidden}' must be rejected"));
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }

        // WorkloadPrivilegePolicy itself must reject the Linux -1 credential sentinel too.
        let mut sentinel_policy = WorkloadPrivilegePolicy::default_unprivileged();
        sentinel_policy.uid = u32::MAX;
        assert!(!sentinel_policy.is_fully_unprivileged());
        sentinel_policy.uid = 70;
        sentinel_policy.gid = u32::MAX;
        assert!(!sentinel_policy.is_fully_unprivileged());

        // Bind mount targeting /etc must fail validation when hosts are configured.
        let mut etc_conflict = ContainerStartInput {
            id: "web".into(),
            erofs_devices: vec!["/dev/vda".into()],
            argv: vec!["/bin/sh".into()],
            env: Vec::new(),
            workdir: "/".into(),
            memory_max_mib: 0,
            init: false,
            mounts: vec![ContainerBindMountInput {
                allowed_root: PathBuf::from("/mnt/share"),
                expected_root_dev_ino: None,
                source: "/mnt/share".into(),
                target: "/etc".into(),
                readonly: true,
            }],
            user: None,
            hosts: vec!["db".into()],
        };
        assert!(validate_container_start_input(&etc_conflict).is_err());
        etc_conflict.mounts[0].target = "/etc/hosts".into();
        assert!(validate_container_start_input(&etc_conflict).is_err());
        etc_conflict.hosts.clear();
        assert!(validate_container_start_input(&etc_conflict).is_ok());

        // ContainerExec inherits running service env (overlaid by input.env) and configured workdir.
        let merged = merge_container_exec_env(
            &[
                "PGDATA=/var/lib/postgresql/data".into(),
                "APP_ENV=dev".into(),
                "PATH=/usr/local/bin:/usr/bin:/bin".into(),
            ],
            &["APP_ENV=test".into(), "EXTRA=1".into()],
        );
        assert_eq!(
            merged,
            vec![
                "PGDATA=/var/lib/postgresql/data".to_owned(),
                "APP_ENV=test".to_owned(),
                "PATH=/usr/local/bin:/usr/bin:/bin".to_owned(),
                "EXTRA=1".to_owned(),
            ]
        );
        assert_eq!(resolve_container_exec_workdir("/app", ""), "/app");
        assert_eq!(resolve_container_exec_workdir("/app", "/"), "/");
        assert!(
            validate_container_exec_input(&ContainerExecInput {
                id: "web".into(),
                argv: vec!["pwd".into()],
                env: Vec::new(),
                workdir: String::new(),
                timeout_ms: 5_000,
                max_output_bytes: 4096,
            })
            .is_ok()
        );
    }

    #[cfg(unix)]
    #[test]
    fn rootfs_user_resolution_and_etc_hosts_reject_symlinks_and_set_readable_mode() {
        use std::os::fd::AsRawFd as _;
        use std::os::unix::fs::{MetadataExt as _, symlink};

        let base = std::env::temp_dir().join(format!(
            "hack-vm-agent-rootfs-cfg-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("etc")).unwrap();
        fs::write(
            base.join("etc/passwd"),
            "postgres:x:70:70:PostgreSQL:/var/lib/postgresql:/bin/sh\n",
        )
        .unwrap();
        fs::write(base.join("etc/group"), "postgres:x:70:\napp:x:1001:\n").unwrap();

        let root_fd = unix_helpers::open_dir_nofollow_cloexec(&base).unwrap();
        let pg =
            unix_helpers::resolve_container_user_in_rootfs(root_fd.as_raw_fd(), Some("postgres"))
                .unwrap();
        assert_eq!((pg.uid, pg.gid), (70, 70));
        let pg_app = unix_helpers::resolve_container_user_in_rootfs(
            root_fd.as_raw_fd(),
            Some("postgres:app"),
        )
        .unwrap();
        assert_eq!((pg_app.uid, pg_app.gid), (70, 1001));

        // Write /etc/hosts with service aliases and verify mode 0644 and content.
        unix_helpers::write_container_etc_hosts(
            root_fd.as_raw_fd(),
            "web",
            &["db".into(), "cache".into(), "WEB".into()],
            1,
        )
        .unwrap();
        let hosts_meta = fs::symlink_metadata(base.join("etc/hosts")).unwrap();
        assert_eq!(hosts_meta.mode() & 0o777, 0o644);
        let hosts_text = fs::read_to_string(base.join("etc/hosts")).unwrap();
        assert_eq!(
            hosts_text,
            "127.0.0.1 localhost\n::1 localhost ip6-localhost ip6-loopback\n127.0.0.1 web\n127.0.0.1 db\n127.0.0.1 cache\n"
        );

        // Symlinked /etc/hosts must be rejected.
        fs::remove_file(base.join("etc/hosts")).unwrap();
        symlink("/etc/hosts", base.join("etc/hosts")).unwrap();
        let err =
            unix_helpers::write_container_etc_hosts(root_fd.as_raw_fd(), "web", &["db".into()], 2)
                .expect_err("symlinked /etc/hosts must fail closed");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        // Symlinked /etc/passwd must be rejected.
        fs::remove_file(base.join("etc/passwd")).unwrap();
        symlink("/etc/passwd", base.join("etc/passwd")).unwrap();
        let err =
            unix_helpers::resolve_container_user_in_rootfs(root_fd.as_raw_fd(), Some("postgres"))
                .expect_err("symlinked /etc/passwd must fail closed");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        // Symlinked /etc directory must be rejected by both helpers.
        let sym_root = base.join("sym-root");
        fs::create_dir_all(&sym_root).unwrap();
        symlink(base.join("etc"), sym_root.join("etc")).unwrap();
        let sym_fd = unix_helpers::open_dir_nofollow_cloexec(&sym_root).unwrap();
        assert_eq!(
            unix_helpers::resolve_container_user_in_rootfs(sym_fd.as_raw_fd(), Some("postgres"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            unix_helpers::write_container_etc_hosts(sym_fd.as_raw_fd(), "web", &["db".into()], 3)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );

        drop(sym_fd);
        drop(root_fd);
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn container_log_drainer_captures_live_exited_and_overflowing_pipes() {
        use std::io::Write as _;
        use std::os::fd::{FromRawFd as _, OwnedFd};
        use std::sync::Arc;

        fn pipe_pair() -> (OwnedFd, fs::File) {
            let mut fds = [0 as libc::c_int; 2];
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            unsafe {
                let _ = libc::fcntl(fds[0], libc::F_SETFD, libc::FD_CLOEXEC);
                let _ = libc::fcntl(fds[1], libc::F_SETFD, libc::FD_CLOEXEC);
                (OwnedFd::from_raw_fd(fds[0]), fs::File::from_raw_fd(fds[1]))
            }
        }

        let drainer = unix_helpers::ContainerLogDrainer::new();

        // Container 1: exited short-lived container (simulating wait_for_exit migration).
        let (out1_r, mut out1_w) = pipe_pair();
        let (err1_r, mut err1_w) = pipe_pair();
        let buf1 = Arc::new(Mutex::new(ContainerLogBuffers::new(1024)));
        let _reg1 = drainer.register(out1_r, err1_r, Arc::clone(&buf1)).unwrap();
        out1_w.write_all(b"migrate-1\nmigrate-2\n").unwrap();
        err1_w.write_all(b"warn-1\n").unwrap();
        drop(out1_w);
        drop(err1_w);

        // Container 2: live overflowing container pushing more than its 64-byte ring capacity.
        let (out2_r, mut out2_w) = pipe_pair();
        let (err2_r, err2_w) = pipe_pair();
        let buf2 = Arc::new(Mutex::new(ContainerLogBuffers::new(64)));
        let reg2 = drainer.register(out2_r, err2_r, Arc::clone(&buf2)).unwrap();
        let mut payload = vec![b'x'; 200];
        payload.extend_from_slice(b"\nTAIL_MARKER\n");
        out2_w.write_all(&payload).unwrap();

        drainer.flush(std::time::Duration::from_secs(2));

        let snap1 = buf1.lock().unwrap().snapshot(0, 4096);
        assert_eq!(snap1.stdout, b"migrate-1\nmigrate-2\n");
        assert_eq!(snap1.stderr, b"warn-1\n");
        assert!(!snap1.stdout_truncated);
        assert_eq!(snap1.stdout_dropped_bytes, 0);

        let snap2 = buf2.lock().unwrap().snapshot(1, 4096);
        assert_eq!(snap2.stdout, b"TAIL_MARKER\n");
        assert!(snap2.stdout_truncated);
        assert_eq!(snap2.stdout_dropped_bytes, (payload.len() - 64) as u64);

        drainer.unregister(reg2);
        drop(out2_w);
        drop(err2_w);
        drainer.shutdown();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_pid1_init_closes_log_pipes_and_drops_to_custom_non_root_user() {
        use std::ffi::CString;
        use std::os::fd::AsRawFd as _;
        use std::os::unix::fs::PermissionsExt as _;
        use std::sync::Arc;
        use std::time::Duration;

        if unsafe { libc::geteuid() } != 0 {
            return;
        }
        // Probe `unshare(CLONE_NEWPID)` in a disposable child so restricted-root environments skip cleanly.
        let (probe_r, probe_w) = linux_runtime::create_cloexec_pipe().unwrap();
        let probe = unsafe { libc::fork() };
        assert!(probe >= 0);
        if probe == 0 {
            unsafe {
                let _ = libc::close(probe_r.as_raw_fd());
                let errno = if libc::unshare(libc::CLONE_NEWPID) == 0 {
                    0i32
                } else {
                    io::Error::last_os_error()
                        .raw_os_error()
                        .unwrap_or(libc::EPERM)
                };
                let bytes = errno.to_be_bytes();
                let _ = libc::write(probe_w.as_raw_fd(), bytes.as_ptr().cast(), 4);
                let _ = libc::close(probe_w.as_raw_fd());
                libc::_exit(0);
            }
        }
        drop(probe_w);
        let probe_bytes = match unix_helpers::read_fd_until_eof_outcome(
            probe_r.as_raw_fd(),
            4,
            Duration::from_secs(5),
        ) {
            unix_helpers::PipeReadOutcome::Eof(b) if b.len() == 4 => b,
            other => panic!("CLONE_NEWPID capability probe failed unexpectedly: {other:?}"),
        };
        let mut probe_st = 0;
        assert_eq!(unsafe { libc::waitpid(probe, &mut probe_st, 0) }, probe);
        let probe_errno = i32::from_be_bytes([
            probe_bytes[0],
            probe_bytes[1],
            probe_bytes[2],
            probe_bytes[3],
        ]);
        if matches!(probe_errno, libc::EPERM | libc::EACCES | libc::ENOSYS) {
            return;
        }
        assert_eq!(probe_errno, 0);

        let base = std::env::temp_dir().join(format!(
            "hack-vm-agent-linux-cfg-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("etc")).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(base.join("etc"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            base.join("etc/passwd"),
            "appuser:x:7070:7070:App:/tmp:/bin/sh\n",
        )
        .unwrap();

        let root_fd = unix_helpers::open_dir_nofollow_cloexec(&base).unwrap();
        let policy =
            unix_helpers::resolve_container_user_in_rootfs(root_fd.as_raw_fd(), Some("appuser"))
                .unwrap();
        assert_eq!((policy.uid, policy.gid), (7070, 7070));
        unix_helpers::write_container_etc_hosts(
            root_fd.as_raw_fd(),
            "web",
            &["db".into(), "cache".into()],
            99,
        )
        .unwrap();
        drop(root_fd);

        let (stdout_r, stdout_w) = linux_runtime::create_cloexec_pipe().unwrap();
        let (stderr_r, stderr_w) = linux_runtime::create_cloexec_pipe().unwrap();
        let (err_r, err_w) = linux_runtime::create_cloexec_pipe().unwrap();
        let drainer = unix_helpers::ContainerLogDrainer::new();
        let buffers = Arc::new(Mutex::new(ContainerLogBuffers::new(4096)));
        let _reg = drainer
            .register(stdout_r, stderr_r, Arc::clone(&buffers))
            .unwrap();

        let sh_c = CString::new("/bin/sh").unwrap();
        let dash_c = CString::new("-c").unwrap();
        let script = CString::new(format!(
            "printf 'uid=%s:%s\\n' \"$(id -u)\" \"$(id -g)\"; grep -E '127\\.0\\.0\\.1 (db|cache)' '{}/etc/hosts'; echo 'err-line' >&2",
            base.display()
        ))
        .unwrap();
        let exec_cands = vec![sh_c.clone()];
        let argv_ptrs = [
            sh_c.as_ptr(),
            dash_c.as_ptr(),
            script.as_ptr(),
            std::ptr::null(),
        ];
        let path_env =
            CString::new("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
                .unwrap();
        let env_ptrs = [path_env.as_ptr(), std::ptr::null()];

        let monitor = unsafe { libc::fork() };
        assert!(monitor >= 0);
        if monitor == 0 {
            unsafe {
                let _ = libc::close(err_r.as_raw_fd());
                if libc::unshare(libc::CLONE_NEWPID) != 0 {
                    libc::_exit(98);
                }
                let pfd = linux_runtime::open_self_pidfd_for_child(err_w.as_raw_fd());
                let pid1 = libc::fork();
                if pid1 < 0 {
                    libc::_exit(97);
                }
                if pid1 == 0 {
                    let _ = libc::dup2(stdout_w.as_raw_fd(), 1);
                    let _ = libc::dup2(stderr_w.as_raw_fd(), 2);
                    let _ = libc::close(stdout_w.as_raw_fd());
                    let _ = libc::close(stderr_w.as_raw_fd());
                    linux_runtime::apply_workload_privileges(policy, Some(pfd), err_w.as_raw_fd());
                    linux_runtime::run_container_pid1_init(
                        err_w.as_raw_fd(),
                        Some(pfd),
                        &exec_cands,
                        &argv_ptrs,
                        &env_ptrs,
                    );
                }
                let _ = libc::close(pfd);
                let _ = libc::close(stdout_w.as_raw_fd());
                let _ = libc::close(stderr_w.as_raw_fd());
                let _ = libc::close(err_w.as_raw_fd());
                linux_runtime::wait_for_workload(pid1);
            }
        }
        drop(stdout_w);
        drop(stderr_w);
        drop(err_w);

        assert!(matches!(
            unix_helpers::read_fd_until_eof_outcome(err_r.as_raw_fd(), 8, Duration::from_secs(5)),
            unix_helpers::PipeReadOutcome::Eof(ref b) if b.is_empty()
        ));
        let mut status = 0;
        loop {
            let rc = unsafe { libc::waitpid(monitor, &mut status, 0) };
            if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            assert_eq!(rc, monitor);
            break;
        }
        assert_eq!(linux_runtime::decode_wait_status(status), 0);

        drainer.flush(Duration::from_secs(2));
        let snap = buffers.lock().unwrap().snapshot(0, 4096);
        let stdout_s = String::from_utf8_lossy(&snap.stdout);
        let stderr_s = String::from_utf8_lossy(&snap.stderr);
        assert!(stdout_s.contains("uid=7070:7070"), "stdout={stdout_s:?}");
        assert!(stdout_s.contains("127.0.0.1 db"), "stdout={stdout_s:?}");
        assert!(stdout_s.contains("127.0.0.1 cache"), "stdout={stdout_s:?}");
        assert!(stderr_s.contains("err-line"), "stderr={stderr_s:?}");

        drainer.shutdown();
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_workload_enters_only_a_directory_that_its_own_user_can_reach() {
        use std::ffi::CString;
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt, chown, symlink};
        use std::time::Duration;

        // Changing the user needs root. The installed VM tests cover the whole launch.
        if unsafe { libc::geteuid() } != 0 {
            return;
        }
        let base = std::env::temp_dir().join(format!("hack-workdir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let policy = WorkloadPrivilegePolicy::default_unprivileged();
        let mkdir = |name: &str, mode: u32, owner: u32| {
            let path = base.join(name);
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            chown(&path, Some(owner), Some(owner)).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        };
        mkdir("", 0o755, 0);
        mkdir("shared", 0o755, 0);
        mkdir("own", 0o700, policy.uid);
        mkdir("private", 0o700, 0);
        // Open to everyone, but only below a directory that is not.
        mkdir("private/open", 0o755, 0);
        symlink("own", base.join("to-own")).unwrap();
        symlink("private/open", base.join("to-private")).unwrap();

        let sh = CString::new("/bin/sh").unwrap();
        let dash_c = CString::new("-c").unwrap();
        let script = CString::new("test \"$(id -u) $(pwd -P)\" = \"65534 $0\"").unwrap();
        let path = CString::new("PATH=/usr/bin:/bin").unwrap();
        let env = [path.as_ptr(), std::ptr::null()];
        for (name, refused) in [
            ("shared", None),
            ("own", None),
            ("to-own", None),
            ("private", Some(libc::EACCES)),
            ("private/open", Some(libc::EACCES)),
            ("to-private", Some(libc::EACCES)),
            ("missing", Some(libc::ENOENT)),
        ] {
            let workdir = CString::new(base.join(name).to_str().unwrap()).unwrap();
            let real = base.join(name).canonicalize().unwrap_or_default();
            let real = CString::new(real.to_str().unwrap()).unwrap();
            let argv = [
                sh.as_ptr(),
                dash_c.as_ptr(),
                script.as_ptr(),
                real.as_ptr(),
                std::ptr::null(),
            ];
            let (err_r, err_w) = linux_runtime::create_cloexec_pipe().unwrap();
            let child = unsafe { libc::fork() };
            assert!(child >= 0);
            if child == 0 {
                unsafe {
                    linux_runtime::enter_workload(policy, None, &workdir, err_w.as_raw_fd());
                    linux_runtime::exec_container_candidates(
                        std::slice::from_ref(&sh),
                        &argv,
                        &env,
                        err_w.as_raw_fd(),
                    );
                }
            }
            drop(err_w);
            let report = match unix_helpers::read_fd_until_eof_outcome(
                err_r.as_raw_fd(),
                8,
                Duration::from_secs(5),
            ) {
                unix_helpers::PipeReadOutcome::Eof(bytes) => bytes,
                other => panic!("{name}: {other:?}"),
            };
            let mut status = 0;
            assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
            let exit_code = linux_runtime::decode_wait_status(status);
            match refused {
                None => assert_eq!((report.as_slice(), exit_code), (&[][..], 0), "{name}"),
                Some(errno) => {
                    let stage = [linux_runtime::STAGE_WORKDIR];
                    assert_eq!(
                        report,
                        [&stage[..], &errno.to_be_bytes()].concat(),
                        "{name}"
                    );
                    assert_eq!(exit_code, 125, "{name}");
                }
            }
        }
        fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn collect_child_distinguishes_timeout_exit124_and_cancels_on_peer_disconnect() {
        use std::ffi::CString;
        use std::net::Shutdown;
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;
        use std::thread;
        use std::time::{Duration, Instant};

        let spawn_sh = |script: &str| {
            let (stdout_r, stdout_w) = linux_runtime::create_cloexec_pipe().unwrap();
            let (stderr_r, stderr_w) = linux_runtime::create_cloexec_pipe().unwrap();
            let (err_r, err_w) = linux_runtime::create_cloexec_pipe().unwrap();
            let sh = CString::new("/bin/sh").unwrap();
            let dash_c = CString::new("-c").unwrap();
            let cmd = CString::new(script).unwrap();
            let argv = [sh.as_ptr(), dash_c.as_ptr(), cmd.as_ptr(), std::ptr::null()];
            // SAFETY: single-threaded post-fork child executes only async-signal-safe syscalls.
            let pid = unsafe { libc::fork() };
            assert!(pid >= 0);
            if pid == 0 {
                unsafe {
                    let _ = libc::setpgid(0, 0);
                    let _ = libc::dup2(stdout_w.as_raw_fd(), 1);
                    let _ = libc::dup2(stderr_w.as_raw_fd(), 2);
                    let _ = libc::close(stdout_r.as_raw_fd());
                    let _ = libc::close(stderr_r.as_raw_fd());
                    let _ = libc::close(err_r.as_raw_fd());
                    let _ = libc::close(stdout_w.as_raw_fd());
                    let _ = libc::close(stderr_w.as_raw_fd());
                    let _ = libc::close(err_w.as_raw_fd());
                    libc::execv(sh.as_ptr(), argv.as_ptr());
                    libc::_exit(127);
                }
            }
            drop(stdout_w);
            drop(stderr_w);
            drop(err_w);
            (
                pid,
                linux_runtime::ChildPipes {
                    stdout_r,
                    stderr_r,
                    err_r,
                },
            )
        };

        // 1. Application exiting explicitly with code 124 reports timed_out=false.
        let (pid1, pipes1) = spawn_sh("exit 124");
        let res1 = linux_runtime::collect_child_io_and_wait(
            pid1,
            pipes1,
            linux_runtime::ChildCollectOptions {
                cgroup_dir: None,
                cancel: None,
                cancel_peer_fd: None,
                exec_start: Instant::now(),
                timeout_ms: 5_000,
                max_output_bytes: 0,
            },
        )
        .unwrap();
        assert_eq!(res1.exit_code, 124);
        assert!(
            !res1.timed_out,
            "explicit app exit 124 must not set timed_out"
        );

        // 2. Child exceeding timeout_ms reports exit_code=124 and timed_out=true.
        let (pid2, pipes2) = spawn_sh("sleep 30");
        let res2 = linux_runtime::collect_child_io_and_wait(
            pid2,
            pipes2,
            linux_runtime::ChildCollectOptions {
                cgroup_dir: None,
                cancel: None,
                cancel_peer_fd: None,
                exec_start: Instant::now(),
                timeout_ms: 80,
                max_output_bytes: 0,
            },
        )
        .unwrap();
        assert_eq!(res2.exit_code, 124);
        assert!(res2.timed_out, "timeout must set timed_out=true");

        // 3. Peer disconnect cancels a 60s probe promptly and kills+reaps the child process group.
        let (host_peer, agent_peer) = UnixStream::pair().unwrap();
        let (pid3, pipes3) = spawn_sh("sleep 60");
        let killer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            let _ = host_peer.shutdown(Shutdown::Both);
        });
        let start = Instant::now();
        let err = linux_runtime::collect_child_io_and_wait(
            pid3,
            pipes3,
            linux_runtime::ChildCollectOptions {
                cgroup_dir: None,
                cancel: None,
                cancel_peer_fd: Some(agent_peer.as_raw_fd()),
                exec_start: start,
                timeout_ms: 60_000,
                max_output_bytes: 0,
            },
        )
        .expect_err("peer disconnect must cancel child");
        assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "peer disconnect must cancel promptly, elapsed={:?}",
            start.elapsed()
        );
        killer.join().unwrap();
        // Verify child was reaped cleanly.
        let kill_rc = unsafe { libc::kill(pid3, 0) };
        assert_eq!(kill_rc, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));

        // 4. Buffered unread bytes on peer socket must not cause disconnect or busy-spin, yet a
        //    subsequent peer shutdown still cancels the probe promptly via POLLRDHUP/POLLHUP.
        use std::io::Write;
        let (mut host_peer4, agent_peer4) = UnixStream::pair().unwrap();
        host_peer4.write_all(b"x").unwrap();
        let (pid4, pipes4) = spawn_sh("sleep 60");
        let killer4 = thread::spawn(move || {
            thread::sleep(Duration::from_millis(120));
            let _ = host_peer4.shutdown(Shutdown::Both);
        });
        let start4 = Instant::now();
        let err4 = linux_runtime::collect_child_io_and_wait(
            pid4,
            pipes4,
            linux_runtime::ChildCollectOptions {
                cgroup_dir: None,
                cancel: None,
                cancel_peer_fd: Some(agent_peer4.as_raw_fd()),
                exec_start: start4,
                timeout_ms: 60_000,
                max_output_bytes: 0,
            },
        )
        .expect_err("peer shutdown after buffered byte must still cancel child");
        assert_eq!(err4.kind(), io::ErrorKind::ConnectionAborted);
        assert!(
            start4.elapsed() >= Duration::from_millis(90),
            "buffered unread byte must not spuriously cancel before shutdown, elapsed={:?}",
            start4.elapsed()
        );
        assert!(
            start4.elapsed() < Duration::from_secs(1),
            "subsequent shutdown must still cancel promptly, elapsed={:?}",
            start4.elapsed()
        );
        killer4.join().unwrap();
        let kill_rc4 = unsafe { libc::kill(pid4, 0) };
        assert_eq!(kill_rc4, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }
}
