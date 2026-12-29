//! Multi-service direct EROFS microVM stack runner (`hack-vmm stack`).
//!
//! Launches a single `libkrun` microVM hosting multiple isolated OCI services on
//! shared virtio-blk EROFS layers (`CAP_CONTAINER`) with deterministic topological
//! startup (`depends_on`), VirtioFS share mounting (`CAP_BOOTSTRAP`), host loopback
//! TCP forwarding over `AF_VSOCK` (`CAP_SOCKETS` + detached TCP↔UDS proxy), optional
//! HTTP readiness probing, and full runtime lifecycle control:
//!
//! - `stack up`: validate manifest, topologically order services, spawn detached VMM
//!   worker + detached TCP-to-vsock port-proxy, mount shares, start services, enable
//!   forwards, verify HTTP readiness probes, and persist `stack-state.json`.
//! - `stack ps`: read-only inspection of live VMM worker, port-proxy, guest container
//!   states/memory, guest memory stats, and host RSS/physical footprint.
//! - `stack exec`: run a command inside a running service container via `ContainerExec`.
//! - `stack freeze` / `stack thaw`: freeze or thaw one service or all stack services
//!   via cgroup v2 (`ContainerFreeze` / `ContainerThaw`).
//! - `stack down`: idempotently stop containers in reverse topological order, stop TCP
//!   forwards, shut down the guest VM, terminate verified worker + proxy processes, and
//!   clean owned sockets and state files.

pub mod attach;
mod http_readiness;
mod private_input;
mod sockets;
pub use http_readiness::StackHttpProbe;
mod startup_rollback;

#[cfg(target_os = "linux")]
use crate::machine::{OwnedFile, probe_socket_lock_held, process_shows_role};
use crate::{
    VmmError,
    config::{
        AgentLaunchSpec, DEFAULT_SHARE_UMASK, DiskSpec, MAX_DISKS, MAX_SHARES, MAX_VSOCK_BRIDGES,
        MIN_MEMORY_MIB, ShareSpec, VmConfig, VsockBridge,
    },
    krun::DiskFormat,
    live_boot::{
        ContainerSummaryReport, DEFAULT_BOOT_TIMEOUT, DEFAULT_CONTAINER_MAX_OUTPUT_BYTES,
        DEFAULT_CONTAINER_WORKDIR, DEFAULT_CONTROL_VSOCK_PORT, DEFAULT_POLL_INTERVAL,
        DEFAULT_SHUTDOWN_TIMEOUT, HostFootprintSample, MemoryStatsSummary,
        build_library_search_path, run_vmm_worker, sample_process_footprint, stage_minimal_rootfs,
    },
    machine::{
        AGENT_VSOCK_PORT, BALLOON_RECLAIM_ENV, DetachedStartupGuard, DirectoryLock,
        FOREIGN_BOOT_TOKEN, MAX_MACHINE_MEMORY_MIB, MAX_MACHINE_VCPUS, MAX_PERSISTED_JSON_BYTES,
        StartupInterruptGuard, VerifiedProcessState, balloon_reclaim_off, connect_ready_agent,
        connect_ready_agent_until, host_boot_id, identify_process, inspect_verified_process_state,
        is_worker_live, library_path_env_var, now_unix_ms, process_start_token,
        read_bounded_json_file, readable_state, remove_owned_stale_socket, settled_process_state,
        spawn_detached_worker, spawn_detached_worker_with_inherited_fds, startup_interrupted,
        validate_absolute_guest_path, validate_absolute_host_path, validate_machine_name,
        validate_unix_socket_path, verify_process_alive, wait_for_unverified_worker_exit,
        wait_or_terminate_verified_process, with_ready_agent_session, write_atomic_json_file,
        write_atomic_json_file_if_changed,
    },
};
use hack_vm_protocol::{
    CAP_BOOTSTRAP, CAP_CONTAINER, CAP_CONTAINER_CONFIG, CAP_CONTAINER_HEALTH_TIMING,
    CAP_CONTAINER_INIT, CAP_CONTAINER_LOGS, CAP_CONTAINER_MOUNTS, CAP_CONTAINER_PERSIST,
    CAP_CONTAINER_STOP_REPORT, CAP_CONTAINER_STOP_SIGNAL, CAP_CONTAINER_WAIT,
    CAP_CONTAINER_WAIT_READY, CAP_MEMORY, CAP_POWER, CAP_SOCKETS, ContainerBindMount,
    ContainerStopSignal, MAX_CONTAINER_HOSTS, MAX_CONTAINER_LOG_TAIL_LINES, MAX_CONTAINER_MOUNTS,
    MAX_CONTAINER_OUTPUT_BYTES,
    client::{
        ContainerExecSpec, ContainerHealthProbeOutcome, ContainerHealthProbeSpec,
        ContainerStartSpec, ContainerWaitOutcome, ContainerWaitReadyOutcome,
        ContainerWaitReadySpec, GuestClient, Session,
    },
    is_valid_container_host, is_valid_container_mount_source, is_valid_container_mount_target,
    is_valid_container_user,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    env,
    ffi::OsStr,
    fs,
    io::{self, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{fs::PermissionsExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicI32, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

/// Inclusive start of deterministic `AF_VSOCK` port range allocated for stack TCP forwards.
pub const STACK_FORWARD_VSOCK_PORT_START: u32 = 6000;
/// Inclusive end of `AF_VSOCK` port range allocated for stack TCP forwards.
pub const STACK_FORWARD_VSOCK_PORT_END: u32 = 65_535;
/// Maximum number of services allowed in a single stack manifest.
pub const MAX_STACK_SERVICES: usize = 32;
/// Maximum EROFS layers per service container.
pub const MAX_SERVICE_EROFS_DEVICES: usize = 16;
/// Maximum argv entries per service or exec command.
pub const MAX_SERVICE_ARGV: usize = 128;
/// Maximum env entries per service or exec command.
pub const MAX_SERVICE_ENV: usize = 128;
/// Maximum forwarded TCP ports across an entire stack manifest.
pub const MAX_STACK_FORWARDS: usize = MAX_VSOCK_BRIDGES - 1;
/// Default stack `up` timeout.
pub const DEFAULT_STACK_UP_TIMEOUT: Duration = DEFAULT_BOOT_TIMEOUT;
/// Default stack `down` timeout.
pub const DEFAULT_STACK_DOWN_TIMEOUT: Duration = DEFAULT_SHUTDOWN_TIMEOUT;
/// Default container stop grace window in milliseconds during `stack down`.
pub const DEFAULT_CONTAINER_STOP_GRACE_MS: u32 = 3_000;
/// Default `stack exec` timeout in milliseconds.
pub const DEFAULT_STACK_EXEC_TIMEOUT_MS: u32 = 30_000;
/// Default trailing line count queried by `stack logs`.
pub const DEFAULT_STACK_LOGS_TAIL_LINES: u32 = 200;
/// Default per-stream byte cap queried by `stack logs`.
pub const DEFAULT_STACK_LOGS_MAX_BYTES: u32 = DEFAULT_CONTAINER_MAX_OUTPUT_BYTES;
/// Default `stack logs` timeout in milliseconds.
pub const DEFAULT_STACK_LOGS_TIMEOUT_MS: u32 = 10_000;
/// Dedicated state-dir filename for the admitted manifest written by `stack up` under `.stack.lock`.
/// Separate from any caller-supplied request manifest path so a refused `up` cannot mutate restart input.
const ADMITTED_MANIFEST_FILE: &str = "stack-admitted-manifest.json";

/// Global termination flag toggled by the async-signal-safe SIGTERM/SIGINT handler in
/// `--internal-vmm-port-proxy`.
static PORT_PROXY_STOP: AtomicBool = AtomicBool::new(false);
/// Nonblocking wakeup pipe write descriptor signaled by `handle_port_proxy_signal` so the
/// blocking `poll(2)` accept loop exits immediately without idle wakeups.
static PORT_PROXY_WAKE_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn handle_port_proxy_signal(_sig: libc::c_int) {
    PORT_PROXY_STOP.store(true, Ordering::SeqCst);
    let fd = PORT_PROXY_WAKE_WRITE_FD.load(Ordering::Acquire);
    if fd >= 0 {
        let byte: u8 = 1;
        // SAFETY: `write(2)` is POSIX async-signal-safe; `fd` is a nonblocking pipe write end
        // whose atomic slot is cleared back to `-1` before close by `SignalWakeGuard`.
        unsafe {
            let _ = libc::write(fd, (&byte as *const u8).cast(), 1);
        }
    }
}

const fn default_stack_cpus() -> u8 {
    2
}

const fn default_stack_memory_mib() -> u32 {
    512
}

const fn default_disk_read_only() -> bool {
    true
}

fn default_service_workdir() -> String {
    DEFAULT_CONTAINER_WORKDIR.to_owned()
}

/// Virtio-blk disk entry in a [`StackManifest`] (e.g. shared EROFS image layers).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackDiskSpec {
    /// Logical disk identifier (1..=32 ASCII `[a-zA-Z0-9._-]`).
    pub id: String,
    /// Absolute host path to the disk image file.
    pub path: PathBuf,
    /// Block device format (`raw` by default for EROFS images).
    #[serde(default)]
    pub format: DiskFormat,
    /// Mount read-only at the hypervisor level (defaults to `true`).
    #[serde(default = "default_disk_read_only")]
    pub read_only: bool,
}

/// VirtioFS host directory mounted into the guest before stack services start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackShareSpec {
    /// VirtioFS mount tag.
    pub tag: String,
    /// Absolute host directory path.
    pub host_path: PathBuf,
    /// Absolute guest mountpoint path.
    pub guest_path: String,
    /// Mount read-only inside the guest when true.
    #[serde(default)]
    pub readonly: bool,
    /// Report host edits under `host_path` to guest file watchers, with skip rules read from
    /// and relative to this directory (`host_path` or one of its ancestors). Omit it for
    /// storage that only the guest writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hot_reload_root: Option<PathBuf>,
}

/// TCP port mapping exposed from a stack service to host `127.0.0.1:<host_port>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackServicePort {
    /// Host loopback TCP port (`0` requests an ephemeral OS-assigned port on `127.0.0.1`).
    #[serde(default)]
    pub host_port: u16,
    /// Target TCP port inside the guest loopback namespace (`1..=65535`).
    pub guest_port: u16,
    /// Optional explicit `AF_VSOCK` port (`6000..=65535`); allocated deterministically if omitted.
    #[serde(default)]
    pub vsock_port: Option<u32>,
}

/// Per-container directory bind mount from a declared stack share into a service container's
/// rootfs (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_MOUNTS`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackServiceMount {
    /// Canonical absolute guest directory path inside a declared stack share
    /// (e.g. `"/mnt/shares/app"` or `"/mnt/shares/data/pg"`).
    pub source: String,
    /// Canonical absolute destination directory path inside the container rootfs
    /// (e.g. `"/app"` or `"/var/lib/postgresql/data"`). Must not be `"/"`, `"/proc"`, `"/dev"`,
    /// `"/sys"`, or beneath those virtual system roots.
    pub target: String,
    /// When `true`, remount the bind mount read-only inside the container.
    #[serde(default, alias = "read_only")]
    pub readonly: bool,
}

/// Default per-probe Compose healthcheck timeout when `health_timing` is present (`30 s`).
pub const DEFAULT_HEALTH_TIMEOUT_MS: u64 = 30_000;
/// Default Compose healthcheck interval when `health_timing` is present (`30 s`).
pub const DEFAULT_HEALTH_INTERVAL_MS: u64 = 30_000;
/// Default Compose healthcheck start-period probe interval when `start_period_ms > 0` and
/// `start_interval_ms` is omitted (`5 s`, matching Docker Engine `defaultStartInterval`).
pub const DEFAULT_HEALTH_START_INTERVAL_MS: u64 = 5_000;
/// Default consecutive non-start-period failure count before marking unhealthy (`3`).
pub const DEFAULT_HEALTH_RETRIES: u32 = 3;
/// Minimum allowed per-probe healthcheck timeout (`50 ms`).
pub const MIN_HEALTH_TIMEOUT_MS: u64 = 50;
/// Minimum allowed healthcheck interval / start-interval (`10 ms`).
pub const MIN_HEALTH_INTERVAL_MS: u64 = 10;
/// Maximum allowed healthcheck duration (`600 s`, matching the stack timeout ceiling).
pub const MAX_HEALTH_DURATION_MS: u64 = 600_000;
/// Minimum allowed healthcheck retry threshold (`1`).
pub const MIN_HEALTH_RETRIES: u32 = 1;
/// Maximum allowed healthcheck retry threshold (`100`).
pub const MAX_HEALTH_RETRIES: u32 = 100;

/// Optional Compose-compatible healthcheck timing applied to `health_exec_argv` or
/// `health_http_path`.
///
/// When omitted (`None` on [`StackServiceSpec`]), legacy fast-polling defaults apply
/// (`ContainerWaitReady` 20 ms interval / 2 s per-probe cap for exec; 50 ms / 500 ms for HTTP;
/// retries bounded only by the outer `stack up`/`restart` timeout). When present (`Some`),
/// omitted inner fields default to Docker/Compose defaults (`timeout_ms = 30_000`,
/// `interval_ms = 30_000`, `retries = 3`, `start_period_ms = 0`, and `start_interval_ms = 5_000`
/// whenever `start_period_ms > 0`), and the first probe waits one initial interval (`start_interval`
/// during `start_period_ms > 0`, otherwise `interval_ms`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackHealthTiming {
    /// Per-probe execution timeout in milliseconds (`50..=600_000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Delay before the first probe (when `start_period_ms == 0`) and between consecutive probes
    /// in milliseconds (`10..=600_000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_ms: Option<u64>,
    /// Consecutive post-`start_period_ms` failures before marking unhealthy (`1..=100`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retries: Option<u32>,
    /// Initial grace period in milliseconds (`0..=600_000`) during which failed probes do not
    /// count toward `retries` (a passing probe still marks healthy immediately).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_period_ms: Option<u64>,
    /// Optional probe interval in milliseconds (`10..=600_000`) used while inside
    /// `start_period_ms` (requires `start_period_ms > 0`; defaults to `5_000` ms when omitted
    /// with a positive `start_period_ms`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_interval_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResolvedHealthTiming {
    timeout_ms: u64,
    interval_ms: u64,
    retries: u32,
    start_period_ms: u64,
    start_interval_ms: Option<u64>,
}

impl ResolvedHealthTiming {
    const fn effective_start_interval_ms(self) -> u64 {
        match self.start_interval_ms {
            Some(ms) => ms,
            None => DEFAULT_HEALTH_START_INTERVAL_MS,
        }
    }

    fn next_interval(self, container_started_at: Instant, now: Instant) -> Duration {
        let start_period = Duration::from_millis(self.start_period_ms);
        let ms = if now.saturating_duration_since(container_started_at) < start_period {
            self.effective_start_interval_ms()
        } else {
            self.interval_ms
        };
        Duration::from_millis(ms)
    }

    const fn initial_wait_ms(self) -> u64 {
        if self.start_period_ms > 0 {
            self.effective_start_interval_ms()
        } else {
            self.interval_ms
        }
    }
}

/// Framing headroom reserved inside the outer stack deadline for each timed exec health probe RPC.
const HEALTH_EXEC_RPC_HEADROOM: Duration = Duration::from_millis(50);

/// Reject impossible stack timeout vs initial healthcheck interval configurations before any
/// VM, container, or stop side effects occur (for example, an empty `health_timing` defaulting
/// to a 30 s initial interval under the 15 s default stack timeout, or an exec probe whose
/// initial interval plus mandatory 50 ms RPC headroom leaves no probe budget).
fn validate_service_health_timing_budget(
    svc: &StackServiceSpec,
    timeout: Duration,
) -> Result<(), VmmError> {
    let Some(resolved) = svc.resolved_health_timing()? else {
        return Ok(());
    };
    let initial_wait = Duration::from_millis(resolved.initial_wait_ms());
    let min_required = if svc.health_exec_argv.is_some() {
        initial_wait.saturating_add(HEALTH_EXEC_RPC_HEADROOM)
    } else {
        initial_wait
    };
    if min_required >= timeout {
        return Err(VmmError::invalid_input(
            "timeout",
            format!(
                "stack timeout ({}ms) must exceed service '{}' minimum initial healthcheck budget ({}ms); increase --timeout or shorten health_timing interval_ms/start_interval_ms",
                timeout.as_millis(),
                svc.id,
                min_required.as_millis()
            ),
        ));
    }
    Ok(())
}

/// Specification of one isolated OCI service inside a [`StackManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackServiceSpec {
    /// Unique service identifier (`[a-zA-Z0-9_-]{1,64}`).
    pub id: String,
    /// Topmost-first ordered virtio-blk EROFS devices (`/dev/vd[a-z]`).
    pub erofs_devices: Vec<String>,
    /// Container command and arguments (`argv[0]` required).
    pub argv: Vec<String>,
    /// Optional environment variables in `KEY=VALUE` format.
    #[serde(default)]
    pub env: Vec<String>,
    /// Absolute working directory inside the container rootfs (defaults to `"/"`).
    #[serde(default = "default_service_workdir")]
    pub workdir: String,
    /// Optional cgroup v2 `memory.max` limit in MiB (`0` or `None` = unlimited).
    #[serde(default)]
    pub memory_max_mib: Option<u32>,
    /// Service IDs that must start (and pass readiness checks) before this service.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Host loopback TCP ports forwarded to this service over `AF_VSOCK`.
    #[serde(default)]
    pub ports: Vec<StackServicePort>,
    /// Optional HTTP GET path (e.g. `"/healthz"`) probed on the first forwarded host port.
    #[serde(default)]
    pub health_http_path: Option<StackHttpProbe>,
    /// Optional in-container readiness command (e.g. `["pg_isready", "-U", "postgres"]`)
    /// executed via `CAP_CONTAINER` `ContainerExec` until exit code 0.
    #[serde(default)]
    pub health_exec_argv: Option<Vec<String>>,
    /// Optional Compose healthcheck timing applied to `health_exec_argv` or `health_http_path`.
    /// When `None`, legacy fast-polling defaults apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_timing: Option<StackHealthTiming>,
    /// When `true`, wait for this init/migration container to exit with code 0 before
    /// starting dependent waves (`depends_on: service_completed_successfully`).
    #[serde(default)]
    pub wait_for_exit: bool,
    /// Optional OCI graceful stop signal delivered strictly to container PID 1 on restart/down
    /// (`SIGTERM`/`TERM`, `SIGINT`/`INT`, `SIGQUIT`/`QUIT`, `SIGHUP`/`HUP`, `SIGUSR1`/`USR1`,
    /// `SIGUSR2`/`USR2`). Defaults to `SIGTERM` when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_signal: Option<String>,
    /// Milliseconds before escalation. A missing value retains the legacy default,
    /// zero explicitly requests no graceful wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_grace_ms: Option<u32>,
    /// When `true`, run a minimal built-in PID 1 init shim inside the container PID namespace
    /// that forwards graceful stop signals to the workload (PID 2) and reaps orphan zombies
    /// (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_INIT`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub init: bool,
    /// Optional per-container directory bind mounts from declared stack shares into the container
    /// rootfs (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_MOUNTS`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<StackServiceMount>,
    /// Optional non-root user specification (`uid`, `uid:gid`, `name`, or `name:group`) resolved
    /// inside the container rootfs (`CAP_CONTAINER_CONFIG`). Root (`0`) is rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Optional extra loopback `/etc/hosts` aliases (`127.0.0.1 <host>`) synthesized alongside
    /// automatic sibling service names (`CAP_CONTAINER_CONFIG`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<String>,
}

const STOP_RPC_HEADROOM: Duration = Duration::from_secs(2);

fn bounded_stop_grace(requested: u32, remaining: Duration) -> u32 {
    // After grace expires the guest must still kill, reap and reply. Reserve
    // up to two seconds without using more than a third of a short RPC.
    let reserve = STOP_RPC_HEADROOM.min(remaining / 3);
    (remaining - reserve).as_millis().min(u128::from(requested)) as u32
}

impl StackServiceSpec {
    fn stop_grace(&self, remaining: Duration) -> u32 {
        let requested = self
            .stop_grace_ms
            .unwrap_or(DEFAULT_CONTAINER_STOP_GRACE_MS);
        bounded_stop_grace(requested, remaining)
    }

    /// Resolve and strictly validate the configured OCI stop signal (defaulting to `SIGTERM`).
    pub fn resolved_stop_signal(&self) -> Result<ContainerStopSignal, VmmError> {
        if self
            .stop_grace_ms
            .is_some_and(|ms| ms > hack_vm_protocol::MAX_CONTAINER_GRACE_MS)
        {
            return Err(VmmError::invalid_input(
                "services.stop_grace_ms",
                format!("service '{}' exceeds the guest stop grace limit", self.id),
            ));
        }
        let Some(raw) = self.stop_signal.as_deref() else {
            return Ok(ContainerStopSignal::Term);
        };
        ContainerStopSignal::parse_oci_name(raw).ok_or_else(|| {
            VmmError::invalid_input(
                "services.stop_signal",
                format!(
                    "service '{}' specifies unsupported stop_signal '{}' (allowed: SIGTERM, SIGINT, SIGQUIT, SIGHUP, SIGUSR1, SIGUSR2)",
                    self.id, raw
                ),
            )
        })
    }

    /// Validate and resolve optional Compose healthcheck timing before any runtime side effects.
    fn resolved_health_timing(&self) -> Result<Option<ResolvedHealthTiming>, VmmError> {
        let Some(ref timing) = self.health_timing else {
            return Ok(None);
        };
        if self.wait_for_exit {
            return Err(VmmError::invalid_input(
                "services.health_timing",
                format!(
                    "service '{}' cannot combine wait_for_exit with health_timing",
                    self.id
                ),
            ));
        }
        if self.health_exec_argv.is_none() && self.health_http_path.is_none() {
            return Err(VmmError::invalid_input(
                "services.health_timing",
                format!(
                    "service '{}' specifies health_timing without health_exec_argv or health_http_path",
                    self.id
                ),
            ));
        }
        if let Some(timeout_ms) = timing.timeout_ms
            && !(MIN_HEALTH_TIMEOUT_MS..=MAX_HEALTH_DURATION_MS).contains(&timeout_ms)
        {
            return Err(VmmError::invalid_input(
                "services.health_timing.timeout_ms",
                format!(
                    "service '{}' health_timing.timeout_ms ({timeout_ms}) must be in {MIN_HEALTH_TIMEOUT_MS}..={MAX_HEALTH_DURATION_MS}",
                    self.id
                ),
            ));
        }
        if let Some(interval_ms) = timing.interval_ms
            && !(MIN_HEALTH_INTERVAL_MS..=MAX_HEALTH_DURATION_MS).contains(&interval_ms)
        {
            return Err(VmmError::invalid_input(
                "services.health_timing.interval_ms",
                format!(
                    "service '{}' health_timing.interval_ms ({interval_ms}) must be in {MIN_HEALTH_INTERVAL_MS}..={MAX_HEALTH_DURATION_MS}",
                    self.id
                ),
            ));
        }
        if let Some(retries) = timing.retries
            && !(MIN_HEALTH_RETRIES..=MAX_HEALTH_RETRIES).contains(&retries)
        {
            return Err(VmmError::invalid_input(
                "services.health_timing.retries",
                format!(
                    "service '{}' health_timing.retries ({retries}) must be in {MIN_HEALTH_RETRIES}..={MAX_HEALTH_RETRIES}",
                    self.id
                ),
            ));
        }
        if let Some(start_period_ms) = timing.start_period_ms
            && start_period_ms > MAX_HEALTH_DURATION_MS
        {
            return Err(VmmError::invalid_input(
                "services.health_timing.start_period_ms",
                format!(
                    "service '{}' health_timing.start_period_ms ({start_period_ms}) must be in 0..={MAX_HEALTH_DURATION_MS}",
                    self.id
                ),
            ));
        }
        if let Some(start_interval_ms) = timing.start_interval_ms {
            if !(MIN_HEALTH_INTERVAL_MS..=MAX_HEALTH_DURATION_MS).contains(&start_interval_ms) {
                return Err(VmmError::invalid_input(
                    "services.health_timing.start_interval_ms",
                    format!(
                        "service '{}' health_timing.start_interval_ms ({start_interval_ms}) must be in {MIN_HEALTH_INTERVAL_MS}..={MAX_HEALTH_DURATION_MS}",
                        self.id
                    ),
                ));
            }
            if timing.start_period_ms.unwrap_or(0) == 0 {
                return Err(VmmError::invalid_input(
                    "services.health_timing.start_interval_ms",
                    format!(
                        "service '{}' health_timing.start_interval_ms requires a positive start_period_ms",
                        self.id
                    ),
                ));
            }
        }
        Ok(Some(ResolvedHealthTiming {
            timeout_ms: timing.timeout_ms.unwrap_or(DEFAULT_HEALTH_TIMEOUT_MS),
            interval_ms: timing.interval_ms.unwrap_or(DEFAULT_HEALTH_INTERVAL_MS),
            retries: timing.retries.unwrap_or(DEFAULT_HEALTH_RETRIES),
            start_period_ms: timing.start_period_ms.unwrap_or(0),
            start_interval_ms: timing.start_interval_ms,
        }))
    }
}

/// Multi-service direct EROFS microVM stack manifest loaded by `hack-vmm stack up`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackManifest {
    /// Stack name (`[a-zA-Z0-9._-]+`, length 1..=64).
    pub name: String,
    /// Match an ordinary outbound project network. Legacy manifests stay
    /// isolated. No outbound network mode permits host loopback or metadata.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub internet: bool,
    /// vCPU count (`1..=64`, defaults to 2).
    #[serde(default = "default_stack_cpus")]
    pub cpus: u8,
    /// Memory allocation in MiB (`64..=262144`, defaults to 512).
    #[serde(default = "default_stack_memory_mib")]
    pub memory_mib: u32,
    /// Optional pre-staged guest rootfs directory.
    #[serde(default)]
    pub rootfs: Option<PathBuf>,
    /// Optional static Linux `hack-vm-agent` binary staged into `<state_dir>/rootfs` when needed.
    #[serde(default)]
    pub agent: Option<PathBuf>,
    /// Optional owner verification token staged into the guest rootfs.
    #[serde(default)]
    pub owner_token: Option<String>,
    /// Attached virtio-blk disks (e.g. EROFS image layers).
    #[serde(default)]
    pub disks: Vec<StackDiskSpec>,
    /// Attached VirtioFS host shares mounted before starting services.
    #[serde(default)]
    pub shares: Vec<StackShareSpec>,
    /// Services to launch inside the stack VM.
    pub services: Vec<StackServiceSpec>,
}

/// Resolved deterministic TCP-to-vsock forward entry before proxy binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedForward {
    pub service_id: String,
    pub requested_host_port: u16,
    pub guest_port: u16,
    pub vsock_port: u32,
    pub host_socket_path: PathBuf,
}

/// Input specification written to `<state_dir>/proxy-spec.json` for `--internal-vmm-port-proxy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxySpec {
    pub bindings: Vec<ProxyBindingSpec>,
}

/// Single TCP listener -> Unix domain socket mapping for the detached port-proxy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyBindingSpec {
    pub service_id: String,
    pub host_port: u16,
    pub guest_port: u16,
    pub vsock_port: u32,
    pub host_socket_path: PathBuf,
}

/// Bound host TCP port confirmed by `--internal-vmm-port-proxy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundForward {
    pub service_id: String,
    pub host_port: u16,
    pub guest_port: u16,
    pub vsock_port: u32,
    pub host_socket_path: PathBuf,
}

/// Readiness report atomically published to `<state_dir>/proxy-ready.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyReadyReport {
    pub pid: u32,
    pub start_token: u64,
    pub bindings: Vec<BoundForward>,
}

/// Persisted service launch metadata inside `stack-state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackServiceState {
    pub id: String,
    pub pid: u32,
    pub erofs_mount_us: u64,
    pub overlay_mount_us: u64,
    pub start_us: u64,
    pub health_checked: bool,
    /// True for `wait_for_exit` init/migration services that exited with code 0
    /// during bootstrap or restart and have no live process to freeze or thaw.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub completed_init: bool,
    /// Canonical OCI graceful stop signal persisted for `stack down` (`"SIGINT"`, `"SIGQUIT"`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_signal: Option<String>,
}

/// Persisted runtime state stored atomically at `<state_dir>/stack-state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackState {
    pub schema_version: u32,
    pub name: String,
    pub worker_pid: u32,
    pub worker_start_token: u64,
    pub proxy_pid: Option<u32>,
    pub proxy_start_token: Option<u64>,
    pub boot_uuid: String,
    pub incarnation_uuid: String,
    pub started_unix_ms: u64,
    pub agent_sock: PathBuf,
    pub control_sock: PathBuf,
    pub libkrun_path: PathBuf,
    /// Topological startup order of service IDs (reversed during `stack down`).
    pub service_order: Vec<String>,
    pub services: Vec<StackServiceState>,
    pub forwards: Vec<BoundForward>,
    /// True while `stack up` is still in flight (before final readiness and
    /// state persistence). Abandoned provisional workers are recovered under
    /// `.stack.lock` by subsequent `stack up` calls rather than blocking with
    /// `stack_running`.
    #[serde(default)]
    pub provisional: bool,
    /// SHA-256 of the admission record, written under `.stack.lock`. The
    /// `stdin-v1:` prefix denotes a stop-only record that cannot be replayed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admitted_manifest_sha256: Option<String>,
    /// The host boot that the start tokens belong to, where they depend on it.
    /// Records from before this field keep their tokens' original meaning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_boot_id: Option<String>,
}

impl StackState {
    /// Processes from another boot are gone, even if a PID and start time recur.
    fn disown_foreign_boot(&mut self, current: Option<&str>) {
        if self.host_boot_id.is_some() && self.host_boot_id.as_deref() != current {
            self.worker_start_token = FOREIGN_BOOT_TOKEN;
            if self.proxy_pid.is_some() {
                self.proxy_start_token = Some(FOREIGN_BOOT_TOKEN);
            }
        }
    }

    /// A Linux record without a host boot can predate a reboot. Its PID and start
    /// time may then describe an unrelated process, so they prove nothing alone,
    /// and a missing start time proves even less. Settle every recorded process
    /// before any of them is touched. A process that is gone needs no proof. One
    /// that remains must show that it serves this stack, or the record stays.
    #[cfg(target_os = "linux")]
    fn adopt_unbound_processes(&mut self, state_dir: &Path) -> Result<(), VmmError> {
        use std::ffi::OsStr;
        if self.host_boot_id.is_some() {
            return Ok(());
        }
        let lock = self.agent_sock.with_file_name(".agent.sock.lock");
        let log = state_dir.join("proxy.log");
        let spec = state_dir.join("proxy-spec.json");
        let (mut worker, worker_token) = settle_unbound(
            self.worker_pid,
            self.worker_start_token,
            &[
                OsStr::new("--internal-vmm-stack-worker"),
                OsStr::new("--state-dir"),
                state_dir.as_os_str(),
            ],
            &OwnedFile::Locked(&lock),
        );
        let proxy = self.proxy_pid.map(|pid| {
            settle_unbound(
                pid,
                self.proxy_start_token.unwrap_or(0),
                &[
                    OsStr::new("--internal-vmm-port-proxy"),
                    OsStr::new("--spec"),
                    spec.as_os_str(),
                ],
                &OwnedFile::Output(&log),
            )
        });
        // Unless the recorded worker is proven, whoever holds the socket lock is
        // unidentified. A guest that is not the recorded one is no better. Neither
        // may be asked to stop on this record's word.
        let gone = worker == Unbound::Gone;
        let held = worker != Unbound::Proven && probe_socket_lock_held(&self.agent_sock)?;
        if held || (worker == Unbound::Proven && !self.guest_matches()) {
            worker = Unbound::Uncertain;
        }
        let states = [Some(worker), proxy.as_ref().map(|(state, _)| *state)];
        if states.contains(&Some(Unbound::Uncertain)) {
            // Name every process that remains. Moving the record aside is safe
            // only after all of them have been checked.
            let mut remaining = Vec::new();
            if !gone {
                remaining.push(format!("worker={}", self.worker_pid));
            }
            if held {
                // The recorded PID does not tell who holds the lock.
                remaining.push("lock=held".to_owned());
            }
            if let (Some(pid), Some((state, _))) = (self.proxy_pid, &proxy)
                && *state != Unbound::Gone
            {
                remaining.push(format!("proxy={pid}"));
            }
            return Err(uncertain_owner(&remaining.join(",")));
        }
        self.worker_start_token = worker_token;
        if let Some((_, token)) = proxy {
            self.proxy_start_token = Some(token);
        }
        Ok(())
    }

    /// Refuse early when a different guest answers. One that does not answer now
    /// is checked again by whichever session is used.
    #[cfg(target_os = "linux")]
    fn guest_matches(&self) -> bool {
        const LIMIT: Duration = Duration::from_secs(2);
        connect_ready_agent(&self.agent_sock, LIMIT)
            .ok()
            .and_then(|stream| Session::ready_owned(stream, LIMIT).ok())
            .is_none_or(|session| self.check_guest(&session).is_ok())
    }

    #[cfg(not(target_os = "linux"))]
    fn adopt_unbound_processes(&mut self, _state_dir: &Path) -> Result<(), VmmError> {
        Ok(())
    }

    /// Whether the recorded worker and proxy run. An unreadable process is neither
    /// running nor gone, so nothing may be started or stopped on its account.
    fn live_processes(&self) -> Result<(bool, bool), VmmError> {
        let alive = |process: &str, pid, token| {
            let inspect = || inspect_verified_process_state(pid, token);
            match readable_state(Duration::from_secs(1), inspect) {
                VerifiedProcessState::Alive => Ok(true),
                VerifiedProcessState::ExitedOrReplaced => Ok(false),
                VerifiedProcessState::Unknown => Err(VmmError::supervisor(
                    "stack_state",
                    format!(
                        "stack '{}' {process} (pid={pid}) identity could not be read; nothing was changed. Retry in a moment",
                        self.name
                    ),
                )),
            }
        };
        let worker = match self.worker_start_token {
            // A record without a start time can only be judged by its socket.
            0 => is_worker_live(self.worker_pid, 0, &self.agent_sock),
            token => alive("worker", self.worker_pid, token)?,
        };
        let proxy = match (self.proxy_pid, self.proxy_start_token) {
            (Some(pid), Some(token)) if token != 0 => alive("port-proxy", pid, token)?,
            _ => false,
        };
        Ok((worker, proxy))
    }

    /// What a status report says about both processes. macOS hides other users'
    /// processes, and one of them can have an old PID, so a host that hides them
    /// reports an unreadable process as stopped. Linux hides none and refuses.
    fn reported_processes(&self, host_hides_users: bool) -> Result<(bool, bool), VmmError> {
        match self.live_processes() {
            Err(_) if host_hides_users => Ok((
                is_worker_live(self.worker_pid, self.worker_start_token, &self.agent_sock),
                self.proxy_pid
                    .zip(self.proxy_start_token)
                    .is_some_and(|(pid, token)| verify_process_alive(pid, token)),
            )),
            known => known,
        }
    }

    /// Settle a proxy whose start time is missing before anything is stopped. Its
    /// identity cannot be proven, so only the PID's absence lets a stop go on.
    fn settle_untimed_proxy(&mut self) -> Result<(), VmmError> {
        let Some(pid) = self.proxy_pid else {
            return Ok(());
        };
        if self.proxy_start_token.unwrap_or(0) != 0 {
            return Ok(());
        }
        match readable_state(Duration::from_secs(1), || identify_process(pid).0) {
            VerifiedProcessState::ExitedOrReplaced => {
                self.proxy_start_token = Some(FOREIGN_BOOT_TOKEN);
                Ok(())
            }
            VerifiedProcessState::Alive | VerifiedProcessState::Unknown => {
                Err(VmmError::supervisor(
                    "stack_down",
                    format!(
                        "stack '{}' port-proxy (pid={pid}) has no recorded start time and may still run; nothing was stopped, preserving ownership state",
                        self.name
                    ),
                ))
            }
        }
    }

    /// Whether this record still lacks a host boot. Every current Linux record
    /// has one. A restart adds it after the guest has shown its identity.
    fn is_unbound(&self) -> bool {
        cfg!(target_os = "linux") && self.host_boot_id.is_none()
    }

    /// Check the guest of a session that is about to be used. An earlier check
    /// can have found no answer, so it proves nothing about this session. An
    /// interrupted startup may not have learned its guest, and then the worker's
    /// own proof is all there is.
    fn check_guest(&self, session: &Session<'_>) -> Result<(), VmmError> {
        if self.is_unbound()
            && !self.boot_uuid.is_empty()
            && (session.boot != self.boot_uuid || session.incarnation != self.incarnation_uuid)
        {
            // Name the proxy too unless it is known to be gone. Whoever settles the
            // worker alone could otherwise give up the only record of the proxy.
            let mut remaining = format!("worker={}", self.worker_pid);
            if let Some(pid) = self.proxy_pid
                && inspect_verified_process_state(pid, self.proxy_start_token.unwrap_or(0))
                    != VerifiedProcessState::ExitedOrReplaced
            {
                remaining.push_str(&format!(",proxy={pid}"));
            }
            return Err(uncertain_owner(&remaining));
        }
        Ok(())
    }

    pub(crate) fn is_provisional(&self) -> bool {
        self.provisional || self.boot_uuid.is_empty()
    }
}

/// What a record without a host boot says about one of its processes.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unbound {
    Gone,
    Proven,
    Uncertain,
}

#[cfg(any(target_os = "linux", test))]
fn classify_unbound(state: VerifiedProcessState, proves: impl FnOnce() -> bool) -> Unbound {
    match state {
        VerifiedProcessState::ExitedOrReplaced => Unbound::Gone,
        VerifiedProcessState::Alive if proves() => Unbound::Proven,
        VerifiedProcessState::Alive | VerifiedProcessState::Unknown => Unbound::Uncertain,
    }
}

/// Settle one process and return the token that later checks must use. Without a
/// recorded start time, only the PID's absence shows that the process is gone.
/// Proof then supplies the token that the record lacks.
#[cfg(target_os = "linux")]
fn settle_unbound(
    pid: u32,
    recorded: u64,
    role: &[&std::ffi::OsStr],
    owned: &OwnedFile,
) -> (Unbound, u64) {
    settle_unbound_with(
        Duration::from_secs(1),
        || match recorded {
            0 => identify_process(pid),
            token => (inspect_verified_process_state(pid, token), token),
        },
        // Read the evidence between two identity checks.
        |token| process_shows_role(pid, role, owned) && verify_process_alive(pid, token),
    )
}

/// An unreadable identity can still settle, so allow it a bounded time. It is
/// never evidence that the process is gone.
#[cfg(any(target_os = "linux", test))]
fn settle_unbound_with(
    limit: Duration,
    mut observe: impl FnMut() -> (VerifiedProcessState, u64),
    proves: impl FnOnce(u64) -> bool,
) -> (Unbound, u64) {
    let mut token = 0;
    let state = readable_state(limit, || {
        let seen = observe();
        token = seen.1;
        seen.0
    });
    match classify_unbound(state, || proves(token)) {
        Unbound::Gone => (Unbound::Gone, FOREIGN_BOOT_TOKEN),
        settled => (settled, token),
    }
}

/// Callers recognize this context and add their own recovery steps. The reason
/// starts with what to check, as `worker=PID`, `lock=held` and `proxy=PID`.
pub const UNCERTAIN_OWNER: &str = "stack_owner_uncertain";

fn uncertain_owner(remaining: &str) -> VmmError {
    VmmError::supervisor(
        UNCERTAIN_OWNER,
        format!(
            "{remaining}; an older development build recorded this stack without the host boot, and what runs now does not show that it belongs to it. Nothing was signalled or deleted"
        ),
    )
}

/// The context of a service start that the guest did not confirm in a new boot.
/// Callers recognize this step. It does not say why the service did not start.
pub const SERVICE_START: &str = "starting stack service container";

/// Options for [`stack_up`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackUpOptions {
    pub manifest_path: PathBuf,
    pub state_dir: PathBuf,
    pub libkrun_path: PathBuf,
    pub timeout: Duration,
}

/// Options for [`stack_exec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackExecOptions {
    pub state_dir: PathBuf,
    pub service: String,
    pub argv: Vec<String>,
    pub env: Vec<String>,
    pub workdir: String,
    pub timeout_ms: u32,
    pub max_output_bytes: u32,
}

/// Options for [`stack_freeze`] and [`stack_thaw`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackServiceToggleOptions {
    pub state_dir: PathBuf,
    pub service: Option<String>,
}

/// Options for [`stack_restart`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackRestartOptions {
    pub state_dir: PathBuf,
    pub service: Option<String>,
    pub timeout: Duration,
}

/// Options for [`stack_down`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackDownOptions {
    pub state_dir: PathBuf,
    pub timeout: Duration,
}

/// Options for [`stack_logs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackLogsOptions {
    pub state_dir: PathBuf,
    /// Optional single service ID; when `None`, queries all stack services in topological order.
    pub service: Option<String>,
    /// Trailing lines per stream (`0` = all retained lines, max `10_000`).
    pub tail_lines: u32,
    /// Maximum combined `stdout + stderr` bytes returned (`1..=65_536`).
    pub max_bytes: u32,
    /// RPC timeout in milliseconds (`1..=600_000`).
    pub timeout_ms: u32,
}

/// Structured output returned by `hack-vmm stack up --json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StackUpReport {
    pub name: String,
    pub state_dir: PathBuf,
    pub worker_pid: u32,
    pub proxy_pid: Option<u32>,
    pub boot_uuid: String,
    pub incarnation_uuid: String,
    pub started_unix_ms: u64,
    pub agent_sock: PathBuf,
    pub control_sock: PathBuf,
    pub shares_mounted: usize,
    pub services: Vec<StackServiceState>,
    pub forwards: Vec<BoundForward>,
    pub memory: Option<MemoryStatsSummary>,
}

/// Structured output returned by `hack-vmm stack ps --json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StackPsReport {
    pub name: Option<String>,
    pub state_dir: PathBuf,
    pub running: bool,
    pub worker_pid: Option<u32>,
    pub proxy_running: bool,
    pub proxy_pid: Option<u32>,
    pub agent_ready: bool,
    pub boot_uuid: Option<String>,
    pub containers: Vec<ContainerSummaryReport>,
    pub forwards: Vec<BoundForward>,
    pub memory: Option<MemoryStatsSummary>,
    pub host_footprint: Option<HostFootprintSample>,
}

/// Structured output returned by `hack-vmm stack exec --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackExecReport {
    pub service: String,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub exec_us: u64,
}

/// Per-service result in [`StackToggleReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackServiceToggleResult {
    pub id: String,
    pub frozen: bool,
    pub elapsed_us: u64,
}

/// Structured output returned by `hack-vmm stack freeze --json` and `thaw --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackToggleReport {
    pub action: String,
    pub services: Vec<StackServiceToggleResult>,
}

/// Structured output returned by `hack-vmm stack restart --json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StackRestartReport {
    pub name: String,
    pub state_dir: PathBuf,
    pub services: Vec<StackServiceState>,
    pub elapsed_ms: f64,
}

/// Guest-observed escalation during this stop. The service comes from the
/// admitted stop target, never from guest diagnostics or a previous run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackKillTimeout {
    pub service: String,
    pub wait_ms: u64,
}

/// Structured output returned by `hack-vmm stack down --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackDownReport {
    pub name: Option<String>,
    pub stopped: bool,
    pub was_running: bool,
    pub graceful: bool,
    pub containers_stopped: Vec<String>,
    #[serde(
        default,
        rename = "killTimeouts",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub kill_timeouts: Vec<StackKillTimeout>,
    pub forwards_stopped: Vec<u32>,
    pub worker_pid: Option<u32>,
    pub proxy_pid: Option<u32>,
}

/// Bounded log snapshot for one service in [`StackLogsReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackServiceLogs {
    pub service: String,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub stdout_dropped_bytes: u64,
    pub stderr_dropped_bytes: u64,
}

/// Structured output returned by `hack-vmm stack logs --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackLogsReport {
    pub name: String,
    pub state_dir: PathBuf,
    pub services: Vec<StackServiceLogs>,
}

// ============================================================================
// Validation, Topological Sorting, and Deterministic VmConfig Construction
// ============================================================================

/// Validate a stack service identifier (`[a-zA-Z0-9_-]{1,64}`).
pub fn validate_service_id(id: &str) -> Result<(), VmmError> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(VmmError::invalid_input(
            "services.id",
            format!("invalid service id '{id}'; expected [a-zA-Z0-9_-]{{1,64}}"),
        ));
    }
    Ok(())
}

/// Validate a guest virtio-blk EROFS device path (`/dev/vd[a-z]`).
pub fn validate_erofs_device(dev: &str) -> Result<(), VmmError> {
    let bytes = dev.as_bytes();
    if bytes.len() != 8 || &bytes[..7] != b"/dev/vd" || !bytes[7].is_ascii_lowercase() {
        return Err(VmmError::invalid_input(
            "services.erofs_devices",
            format!("invalid EROFS device '{dev}'; expected /dev/vd[a-z]"),
        ));
    }
    Ok(())
}

/// Validate an environment entry (`KEY=VALUE` with non-empty NUL-free key).
pub fn validate_env_entry(entry: &str) -> Result<(), VmmError> {
    let Some((key, _val)) = entry.split_once('=') else {
        return Err(VmmError::invalid_input(
            "env",
            format!("invalid env entry '{entry}'; expected KEY=VALUE"),
        ));
    };
    if key.is_empty()
        || key.contains('\0')
        || entry.contains('\0')
        || key.bytes().any(|b| b.is_ascii_control())
    {
        return Err(VmmError::invalid_input(
            "env",
            format!("invalid env key in '{entry}'"),
        ));
    }
    Ok(())
}

fn validate_health_http_path(path: &str) -> Result<(), VmmError> {
    if !path.starts_with('/')
        || path.len() > 512
        || path
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(VmmError::invalid_input(
            "services.health_http_path",
            format!("invalid health_http_path '{path}'; must start with '/' without whitespace"),
        ));
    }
    Ok(())
}

/// Compute deterministic topological startup waves of indices into `services`.
///
/// Every service in wave `k` depends only on services in waves `0..k`, so all
/// services within a single wave can start in parallel before awaiting readiness.
/// Within each wave, original manifest order is preserved.
pub fn topological_service_waves(
    services: &[StackServiceSpec],
) -> Result<Vec<Vec<usize>>, VmmError> {
    let mut id_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, svc) in services.iter().enumerate() {
        if id_to_idx.insert(svc.id.as_str(), idx).is_some() {
            return Err(VmmError::invalid_input(
                "services.id",
                format!("duplicate service id '{}'", svc.id),
            ));
        }
    }

    let n = services.len();
    let mut indegree = vec![0usize; n];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];

    for (idx, svc) in services.iter().enumerate() {
        let mut seen_deps = BTreeSet::new();
        for dep in &svc.depends_on {
            if dep == &svc.id {
                return Err(VmmError::invalid_input(
                    "services.depends_on",
                    format!("service '{}' cannot depend on itself", svc.id),
                ));
            }
            let Some(&dep_idx) = id_to_idx.get(dep.as_str()) else {
                return Err(VmmError::invalid_input(
                    "services.depends_on",
                    format!("service '{}' depends on unknown service '{dep}'", svc.id),
                ));
            };
            if seen_deps.insert(dep_idx) {
                dependents[dep_idx].push(idx);
                indegree[idx] += 1;
            }
        }
    }

    let mut current: BTreeSet<usize> = BTreeSet::new();
    for (idx, &deg) in indegree.iter().enumerate() {
        if deg == 0 {
            current.insert(idx);
        }
    }

    let mut waves = Vec::new();
    let mut placed = 0usize;
    while !current.is_empty() {
        let wave: Vec<usize> = current.iter().copied().collect();
        placed += wave.len();
        let mut next: BTreeSet<usize> = BTreeSet::new();
        for &idx in &wave {
            for &child in &dependents[idx] {
                indegree[child] -= 1;
                if indegree[child] == 0 {
                    next.insert(child);
                }
            }
        }
        waves.push(wave);
        current = next;
    }

    if placed != n {
        let stuck: Vec<&str> = services
            .iter()
            .enumerate()
            .filter(|(idx, _)| indegree[*idx] > 0)
            .map(|(_, s)| s.id.as_str())
            .collect();
        return Err(VmmError::invalid_input(
            "services.depends_on",
            format!(
                "dependency cycle detected among services: {}",
                stuck.join(", ")
            ),
        ));
    }

    Ok(waves)
}

/// Compute a deterministic topological startup order of indices into `services`.
///
/// Rejects unknown dependency names, self-dependencies, and dependency cycles.
/// Among services whose dependencies are satisfied, preserves original manifest order.
pub fn topological_service_order(services: &[StackServiceSpec]) -> Result<Vec<usize>, VmmError> {
    let mut id_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, svc) in services.iter().enumerate() {
        if id_to_idx.insert(svc.id.as_str(), idx).is_some() {
            return Err(VmmError::invalid_input(
                "services.id",
                format!("duplicate service id '{}'", svc.id),
            ));
        }
    }

    let n = services.len();
    let mut indegree = vec![0usize; n];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];

    for (idx, svc) in services.iter().enumerate() {
        let mut seen_deps = BTreeSet::new();
        for dep in &svc.depends_on {
            if dep == &svc.id {
                return Err(VmmError::invalid_input(
                    "services.depends_on",
                    format!("service '{}' cannot depend on itself", svc.id),
                ));
            }
            let Some(&dep_idx) = id_to_idx.get(dep.as_str()) else {
                return Err(VmmError::invalid_input(
                    "services.depends_on",
                    format!("service '{}' depends on unknown service '{dep}'", svc.id),
                ));
            };
            if seen_deps.insert(dep_idx) {
                dependents[dep_idx].push(idx);
                indegree[idx] += 1;
            }
        }
    }

    let mut ready: BTreeSet<usize> = BTreeSet::new();
    for (idx, &deg) in indegree.iter().enumerate() {
        if deg == 0 {
            ready.insert(idx);
        }
    }

    let mut order = Vec::with_capacity(n);
    while let Some(next_idx) = ready.pop_first() {
        order.push(next_idx);
        for &child in &dependents[next_idx] {
            indegree[child] -= 1;
            if indegree[child] == 0 {
                ready.insert(child);
            }
        }
    }

    if order.len() != n {
        let stuck: Vec<&str> = services
            .iter()
            .enumerate()
            .filter(|(idx, _)| indegree[*idx] > 0)
            .map(|(_, s)| s.id.as_str())
            .collect();
        return Err(VmmError::invalid_input(
            "services.depends_on",
            format!(
                "dependency cycle detected among services: {}",
                stuck.join(", ")
            ),
        ));
    }

    Ok(order)
}

impl StackManifest {
    /// Load and validate a stack manifest JSON file from disk.
    pub fn load(path: &Path, state_dir: &Path) -> Result<Self, VmmError> {
        let manifest: Self = read_bounded_json_file(
            path,
            MAX_PERSISTED_JSON_BYTES,
            "reading stack manifest JSON",
        )?;
        manifest.validate(state_dir)?;
        Ok(manifest)
    }

    /// Validate all structural, dependency, disk, share, port, and socket-length invariants.
    pub fn validate(&self, state_dir: &Path) -> Result<(), VmmError> {
        validate_machine_name(&self.name)?;
        let _ = validate_absolute_host_path("state_dir", state_dir)?;
        if self.cpus == 0 || self.cpus > MAX_MACHINE_VCPUS {
            return Err(VmmError::invalid_input(
                "cpus",
                format!("cpus must be in 1..={MAX_MACHINE_VCPUS}"),
            ));
        }
        if self.memory_mib < MIN_MEMORY_MIB || self.memory_mib > MAX_MACHINE_MEMORY_MIB {
            return Err(VmmError::invalid_input(
                "memory_mib",
                format!("memory_mib must be in {MIN_MEMORY_MIB}..={MAX_MACHINE_MEMORY_MIB}"),
            ));
        }
        if let Some(ref rootfs) = self.rootfs {
            let _ = validate_absolute_host_path("rootfs", rootfs)?;
        }
        if let Some(ref agent) = self.agent {
            let _ = validate_absolute_host_path("agent", agent)?;
        }
        if self.rootfs.is_none() && self.agent.is_none() {
            return Err(VmmError::invalid_input(
                "rootfs",
                "stack manifest must specify either 'rootfs' or 'agent'",
            ));
        }

        if self.disks.len() > MAX_DISKS {
            return Err(VmmError::invalid_input(
                "disks",
                format!("disks count exceeds maximum of {MAX_DISKS}"),
            ));
        }
        let mut disk_ids = BTreeSet::new();
        for disk in &self.disks {
            if disk.id.is_empty() || !disk_ids.insert(disk.id.as_str()) {
                return Err(VmmError::invalid_input(
                    "disks.id",
                    format!("invalid or duplicate disk id '{}'", disk.id),
                ));
            }
            let _ = validate_absolute_host_path("disks.path", &disk.path)?;
        }

        if self.shares.len() > MAX_SHARES {
            return Err(VmmError::invalid_input(
                "shares",
                format!("shares count exceeds maximum of {MAX_SHARES}"),
            ));
        }
        let mut share_tags = BTreeSet::new();
        let mut share_guests = BTreeSet::new();
        for share in &self.shares {
            if share.tag.is_empty() || !share_tags.insert(share.tag.as_str()) {
                return Err(VmmError::invalid_input(
                    "shares.tag",
                    format!("invalid or duplicate share tag '{}'", share.tag),
                ));
            }
            let _ = validate_absolute_host_path("shares.host_path", &share.host_path)?;
            if let Some(root) = &share.hot_reload_root {
                let _ = validate_absolute_host_path("shares.hot_reload_root", root)?;
                if !share.host_path.starts_with(root) {
                    return Err(VmmError::invalid_input(
                        "shares.hot_reload_root",
                        format!("share '{}' is outside its hot-reload root", share.tag),
                    ));
                }
            }
            validate_absolute_guest_path("shares.guest_path", &share.guest_path, false)?;
            if !share_guests.insert(share.guest_path.as_str()) {
                return Err(VmmError::invalid_input(
                    "shares.guest_path",
                    format!("duplicate share guest_path '{}'", share.guest_path),
                ));
            }
        }

        if self.services.is_empty() || self.services.len() > MAX_STACK_SERVICES {
            return Err(VmmError::invalid_input(
                "services",
                format!("services count must be in 1..={MAX_STACK_SERVICES}"),
            ));
        }

        for svc in &self.services {
            validate_service_id(&svc.id)?;
            if svc.erofs_devices.is_empty() || svc.erofs_devices.len() > MAX_SERVICE_EROFS_DEVICES {
                return Err(VmmError::invalid_input(
                    "services.erofs_devices",
                    format!(
                        "service '{}' must specify 1..={MAX_SERVICE_EROFS_DEVICES} EROFS devices",
                        svc.id
                    ),
                ));
            }
            for dev in &svc.erofs_devices {
                validate_erofs_device(dev)?;
            }
            if svc.argv.is_empty() || svc.argv.len() > MAX_SERVICE_ARGV {
                return Err(VmmError::invalid_input(
                    "services.argv",
                    format!(
                        "service '{}' argv must contain 1..={MAX_SERVICE_ARGV} entries",
                        svc.id
                    ),
                ));
            }
            if svc.argv[0].is_empty() || svc.argv.iter().any(|a| a.contains('\0')) {
                return Err(VmmError::invalid_input(
                    "services.argv",
                    format!("service '{}' has empty argv[0] or interior NUL", svc.id),
                ));
            }
            if svc.env.len() > MAX_SERVICE_ENV {
                return Err(VmmError::invalid_input(
                    "services.env",
                    format!("service '{}' env exceeds {MAX_SERVICE_ENV}", svc.id),
                ));
            }
            for entry in &svc.env {
                validate_env_entry(entry)?;
            }
            validate_absolute_guest_path("services.workdir", &svc.workdir, true)?;
            if let Some(ref health) = svc.health_http_path {
                validate_health_http_path(health.path())?;
                if matches!(health, StackHttpProbe::Route(_))
                    && (health.path() != "/"
                        || svc.health_timing.is_some()
                        || svc.health_exec_argv.is_some())
                {
                    return Err(VmmError::invalid_input(
                        "services.health_http_path",
                        "inferred route requires GET / without an explicit health check",
                    ));
                }
                if svc.ports.is_empty() {
                    return Err(VmmError::invalid_input(
                        "services.health_http_path",
                        format!(
                            "service '{}' specifies health_http_path '{}' but declares no ports",
                            svc.id,
                            health.path()
                        ),
                    ));
                }
            }
            if let Some(ref exec_argv) = svc.health_exec_argv {
                if exec_argv.is_empty() || exec_argv.len() > MAX_SERVICE_ARGV {
                    return Err(VmmError::invalid_input(
                        "services.health_exec_argv",
                        format!(
                            "service '{}' health_exec_argv must contain 1..={MAX_SERVICE_ARGV} entries",
                            svc.id
                        ),
                    ));
                }
                if exec_argv[0].is_empty() || exec_argv.iter().any(|a| a.contains('\0')) {
                    return Err(VmmError::invalid_input(
                        "services.health_exec_argv",
                        format!(
                            "service '{}' health_exec_argv has empty argv[0] or interior NUL",
                            svc.id
                        ),
                    ));
                }
            }
            if svc.wait_for_exit
                && (svc.health_http_path.is_some() || svc.health_exec_argv.is_some())
            {
                return Err(VmmError::invalid_input(
                    "services.wait_for_exit",
                    format!(
                        "service '{}' cannot combine wait_for_exit with health_http_path or health_exec_argv",
                        svc.id
                    ),
                ));
            }
            let _ = svc.resolved_stop_signal()?;
            let _ = svc.resolved_health_timing()?;
            validate_service_mounts(svc, &self.shares)?;
            validate_service_user_and_hosts(svc, self)?;
        }

        // Validate dependency graph acyclicity & existence.
        let _ = topological_service_order(&self.services)?;

        // Admission precedes directory creation. Only port allocation is
        // independent of the final filesystem identity. Validate the actual
        // socket paths in build_stack_vm_config before spawning any worker.
        let _ = self.allocate_forwards(state_dir)?;

        Ok(())
    }

    /// Resolve all service TCP port forwards deterministically, validating uniqueness and
    /// host Unix socket path length bounds.
    pub fn resolve_forwards(&self, state_dir: &Path) -> Result<Vec<ResolvedForward>, VmmError> {
        let forwards = self.allocate_forwards(&sockets::directory(state_dir)?)?;
        for forward in &forwards {
            validate_unix_socket_path("forward_socket", &forward.host_socket_path)?;
        }
        Ok(forwards)
    }

    fn allocate_forwards(&self, socket_dir: &Path) -> Result<Vec<ResolvedForward>, VmmError> {
        let mut explicit_vsock_ports = BTreeSet::new();
        let mut used_guest_ports = BTreeSet::new();
        let mut used_host_ports = BTreeSet::new();
        let mut total_forwards = 0usize;

        for svc in &self.services {
            for port in &svc.ports {
                total_forwards += 1;
                if total_forwards > MAX_STACK_FORWARDS {
                    return Err(VmmError::invalid_input(
                        "services.ports",
                        format!("total forwarded ports exceed maximum of {MAX_STACK_FORWARDS}"),
                    ));
                }
                if port.guest_port == 0 {
                    return Err(VmmError::invalid_input(
                        "services.ports.guest_port",
                        format!("service '{}' guest_port must be in 1..=65535", svc.id),
                    ));
                }
                if !used_guest_ports.insert(port.guest_port) {
                    return Err(VmmError::invalid_input(
                        "services.ports.guest_port",
                        format!("duplicate guest_port {} across stack", port.guest_port),
                    ));
                }
                if port.host_port != 0 && !used_host_ports.insert(port.host_port) {
                    return Err(VmmError::invalid_input(
                        "services.ports.host_port",
                        format!("duplicate host_port {} across stack", port.host_port),
                    ));
                }
                if let Some(vp) = port.vsock_port {
                    if !(STACK_FORWARD_VSOCK_PORT_START..=STACK_FORWARD_VSOCK_PORT_END)
                        .contains(&vp)
                        || vp == AGENT_VSOCK_PORT
                    {
                        return Err(VmmError::invalid_input(
                            "services.ports.vsock_port",
                            format!(
                                "vsock_port {vp} must be in {STACK_FORWARD_VSOCK_PORT_START}..={STACK_FORWARD_VSOCK_PORT_END}"
                            ),
                        ));
                    }
                    if !explicit_vsock_ports.insert(vp) {
                        return Err(VmmError::invalid_input(
                            "services.ports.vsock_port",
                            format!("duplicate explicit vsock_port {vp}"),
                        ));
                    }
                }
            }
        }

        let mut allocated_ports = explicit_vsock_ports;
        let mut next_port = STACK_FORWARD_VSOCK_PORT_START;
        let mut resolved = Vec::with_capacity(total_forwards);

        for svc in &self.services {
            for port in &svc.ports {
                let vsock_port = match port.vsock_port {
                    Some(vp) => vp,
                    None => {
                        while allocated_ports.contains(&next_port) {
                            next_port = next_port.checked_add(1).ok_or_else(|| {
                                VmmError::invalid_input(
                                    "services.ports.vsock_port",
                                    "exhausted stack vsock port range",
                                )
                            })?;
                            if next_port > STACK_FORWARD_VSOCK_PORT_END {
                                return Err(VmmError::invalid_input(
                                    "services.ports.vsock_port",
                                    "exhausted stack vsock port range",
                                ));
                            }
                        }
                        let chosen = next_port;
                        allocated_ports.insert(chosen);
                        next_port = next_port.saturating_add(1);
                        chosen
                    }
                };
                let host_socket_path = socket_dir.join(format!("f{vsock_port}.sock"));
                resolved.push(ResolvedForward {
                    service_id: svc.id.clone(),
                    requested_host_port: port.host_port,
                    guest_port: port.guest_port,
                    vsock_port,
                    host_socket_path,
                });
            }
        }

        Ok(resolved)
    }
}

/// Generate a validated [`VmConfig`] for a multi-service EROFS stack.
pub fn build_stack_vm_config(
    manifest: &StackManifest,
    state_dir: &Path,
    effective_rootfs_dir: &Path,
) -> Result<(VmConfig, Vec<ResolvedForward>), VmmError> {
    manifest.validate(state_dir)?;
    let _ = validate_absolute_host_path("rootfs", effective_rootfs_dir)?;
    let forwards = manifest.resolve_forwards(state_dir)?;

    let disks: Vec<DiskSpec> = manifest
        .disks
        .iter()
        .map(|d| DiskSpec {
            id: d.id.clone(),
            path: d.path.clone(),
            format: d.format,
            read_only: d.read_only,
        })
        .collect();

    let shares: Vec<ShareSpec> = manifest
        .shares
        .iter()
        .map(|s| ShareSpec {
            tag: s.tag.clone(),
            host_path: s.host_path.clone(),
            hot_reload_root: s.hot_reload_root.clone(),
        })
        .collect();

    let socket_dir = sockets::directory(state_dir)?;
    let agent_sock = socket_dir.join("agent.sock");
    let control_sock = socket_dir.join("control.sock");
    validate_unix_socket_path("agent_sock", &agent_sock)?;
    validate_unix_socket_path("control_sock", &control_sock)?;
    let console_log = state_dir.join("console.log");

    let mut vsock_bridges = Vec::with_capacity(1 + forwards.len());
    vsock_bridges.push(VsockBridge {
        port: AGENT_VSOCK_PORT,
        host_socket_path: agent_sock,
        listen: true,
    });
    for fwd in &forwards {
        vsock_bridges.push(VsockBridge {
            port: fwd.vsock_port,
            host_socket_path: fwd.host_socket_path.clone(),
            listen: true,
        });
    }

    let cfg = VmConfig {
        initial_vcpus: manifest.cpus,
        max_vcpus: manifest.cpus,
        initial_memory_mib: manifest.memory_mib,
        max_memory_mib: manifest.memory_mib,
        root_dir: Some(effective_rootfs_dir.to_path_buf()),
        disks,
        shares,
        read_only_share_tags: manifest
            .shares
            .iter()
            .filter(|s| s.readonly)
            .map(|s| s.tag.clone())
            .collect(),
        tsi_features: if manifest.internet {
            crate::krun::KRUN_TSI_HIJACK_INET
        } else {
            0
        },
        share_umask: DEFAULT_SHARE_UMASK,
        vsock_bridges,
        agent_launch: AgentLaunchSpec {
            exec_path: "/init".to_owned(),
            argv: vec![
                "--init".to_owned(),
                "--vsock-port".to_owned(),
                DEFAULT_CONTROL_VSOCK_PORT.to_string(),
            ],
            env: Vec::new(),
            workdir: "/".to_owned(),
            rlimits: Vec::new(),
        },
        control_socket: Some(control_sock),
        disable_implicit_init: true,
        console_log: Some(console_log),
        ..VmConfig::default()
    };
    cfg.validate()?;
    Ok((cfg, forwards))
}

// ============================================================================
// Detached TCP-to-Vsock Port Proxy (`--internal-vmm-port-proxy`)
// ============================================================================

/// Maximum simultaneous TCP<->UDS connections multiplexed inside `--internal-vmm-port-proxy`.
const MAX_PROXY_CONNS: usize = 128;
/// One read per direction per poll, even for a continuously readable peer.
const PROXY_RELAY_BUF_SIZE: usize = 64 * 1024;
/// Preserve 16 KiB per direction in aggregate while reserving enough space for every
/// direction to make progress even if every other peer stops reading.
const PROXY_MIN_READ: usize = 4 * 1024;
const PROXY_PENDING_LIMIT: usize = MAX_PROXY_CONNS * 2 * 16 * 1024;
const PROXY_SPARE_BYTES: usize = PROXY_PENDING_LIMIT - MAX_PROXY_CONNS * 2 * PROXY_MIN_READ;
/// Once the response is complete, give a rejected upload at most this long to reach EOF.
const PROXY_UPLOAD_DRAIN: Duration = Duration::from_secs(1);
/// Bound accept attempts per listener per reactor iteration (including failed connects/configs)
/// so a flood of connections to an unavailable backend cannot starve established relays or shutdown.
const MAX_ACCEPTS_PER_LISTENER_TICK: usize = 16;
/// Bounded listener backoff when the OS refuses `accept(2)` or `socket(2)` with `EMFILE`/`ENFILE`.
const PROXY_ACCEPT_EMFILE_BACKOFF: Duration = Duration::from_millis(50);
/// Reserve descriptors for wakeup pipe, stdio, and headroom above the listeners before sizing
/// the effective per-process connection cap.
const PROXY_RESERVED_FDS: usize = 16;

fn is_fd_exhaustion(err: &io::Error) -> bool {
    matches!(err.raw_os_error(), Some(libc::EMFILE | libc::ENFILE))
}

fn effective_proxy_max_conns_for_nofile(nofile_soft: u64, listener_count: usize) -> usize {
    let soft = usize::try_from(nofile_soft).unwrap_or(usize::MAX);
    let reserved = listener_count.saturating_add(PROXY_RESERVED_FDS);
    let usable = soft.saturating_sub(reserved);
    (usable / 2).clamp(1, MAX_PROXY_CONNS)
}

fn effective_proxy_max_conns(listener_count: usize) -> usize {
    let mut rlim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `rlim` is valid writable storage for `getrlimit(RLIMIT_NOFILE)`.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rlim) } != 0
        || rlim.rlim_cur == libc::RLIM_INFINITY
    {
        return MAX_PROXY_CONNS;
    }
    #[allow(clippy::unnecessary_cast)]
    effective_proxy_max_conns_for_nofile(rlim.rlim_cur as u64, listener_count)
}

fn configure_nonblocking_cloexec_nosigpipe(fd: RawFd) -> io::Result<()> {
    // SAFETY: `fd` is a live socket descriptor owned by the caller.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
        || unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    #[cfg(target_os = "macos")]
    {
        let on: libc::c_int = 1;
        // SAFETY: `fd` is a live socket descriptor and `on` is a valid `c_int`.
        let _ = unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&on as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
    }
    Ok(())
}

/// Initiate a nonblocking `AF_UNIX` stream connection to `path`.
/// Returns `(fd, connecting)` where `connecting == true` means the caller must wait for
/// `POLLOUT` and verify `SO_ERROR == 0` before relaying bytes.
fn connect_unix_nonblocking(path: &Path) -> io::Result<(OwnedFd, bool)> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: `sockaddr_un` is a C POD struct valid when zero-initialized.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes.contains(&0) || bytes.len() >= addr.sun_path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid unix socket path",
        ));
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (dst, &src) in addr.sun_path.iter_mut().zip(bytes.iter()) {
        *dst = src as libc::c_char;
    }

    // SAFETY: Creating a fresh `AF_UNIX` `SOCK_STREAM` socket.
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a newly created valid fd owned exclusively here.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    configure_nonblocking_cloexec_nosigpipe(fd.as_raw_fd())?;

    // SAFETY: `fd` is live and `addr` is NUL-terminated with full `sockaddr_un` size.
    let rc = unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&addr as *const libc::sockaddr_un).cast(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if rc == 0 {
        return Ok((fd, false));
    }
    let err = io::Error::last_os_error();
    // A full AF_UNIX accept queue returns EAGAIN on Linux. There is no
    // connection in flight in that case, even if SO_ERROR happens to be zero.
    if err.raw_os_error() == Some(libc::EINPROGRESS)
        || (cfg!(not(target_os = "linux")) && err.kind() == io::ErrorKind::WouldBlock)
    {
        return Ok((fd, true));
    }
    Err(err)
}

fn check_socket_connect_error(fd: RawFd) -> bool {
    let mut so_err: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `fd` is a live socket descriptor and `so_err` has matching `len`.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_ERROR,
            (&mut so_err as *mut libc::c_int).cast(),
            &mut len,
        )
    };
    rc == 0 && so_err == 0
}

fn proxy_send_nonblocking(fd: RawFd, data: &[u8]) -> Option<usize> {
    #[cfg(target_os = "linux")]
    let flags = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
    #[cfg(not(target_os = "linux"))]
    let flags = libc::MSG_DONTWAIT;
    // SAFETY: `data` is valid readable memory and `fd` is a live nonblocking socket.
    let n = unsafe { libc::send(fd, data.as_ptr().cast(), data.len(), flags) };
    if n > 0 {
        Some(n as usize)
    } else if n < 0 && proxy_retryable() {
        Some(0)
    } else {
        None
    }
}

fn proxy_retryable() -> bool {
    matches!(
        io::Error::last_os_error().kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

struct ProxyScratch {
    bytes: Box<[u8]>,
    spare: usize,
}

impl ProxyScratch {
    fn new() -> Self {
        Self {
            bytes: vec![0; PROXY_RELAY_BUF_SIZE].into_boxed_slice(),
            spare: PROXY_SPARE_BYTES,
        }
    }

    fn read_limit(&self) -> usize {
        self.bytes.len().min(PROXY_MIN_READ + self.spare)
    }

    fn recv(&mut self, src: RawFd) -> isize {
        // SAFETY: the reactor owns src and the scratch buffer. The read
        // limit never exceeds the buffer size.
        unsafe {
            libc::recv(
                src,
                self.bytes.as_mut_ptr().cast(),
                self.read_limit(),
                libc::MSG_DONTWAIT,
            )
        }
    }

    fn account(&mut self, pending: usize) {
        self.spare -= pending.saturating_sub(PROXY_MIN_READ);
    }

    fn save_tail(&mut self, sent: usize, received: usize) -> Box<[u8]> {
        self.account(received - sent);
        Box::from(&self.bytes[sent..received])
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProxyEnd {
    SourceClosed,
    WriteFailed,
}

#[derive(Default)]
struct ProxyHalf {
    // The reactor owns one scratch buffer. A slow writer owns only the unsent
    // part of one read. Do not read ahead again until this has drained.
    pending: Box<[u8]>,
    sent: usize,
    end: Option<ProxyEnd>,
}

impl ProxyHalf {
    fn has_data(&self) -> bool {
        !self.pending.is_empty()
    }

    fn wants_read(&self) -> bool {
        self.end.is_none() && !self.has_data()
    }

    fn close_direction(&mut self, dst: RawFd, end: ProxyEnd) {
        self.pending = Box::default();
        self.sent = 0;
        if self.end.is_none() {
            // SAFETY: `dst` remains owned by the reactor. Shutting down only `dst`'s write
            // half (never `SHUT_RD` on `src`, which can provoke a TCP RST) allows the reverse
            // direction to finish draining queued or in-flight data (for example an early
            // HTTP 413 response while an upload hits EPIPE).
            unsafe {
                let _ = libc::shutdown(dst, libc::SHUT_WR);
            }
            self.end = Some(end);
        }
    }

    /// Advance one relay direction. Returns `false` when this direction closed due to a
    /// fatal I/O error (leaving the reverse direction free to finish draining).
    fn step(&mut self, src: RawFd, dst: RawFd, scratch: &mut ProxyScratch) -> bool {
        if self.end.is_some() {
            return true;
        }
        if self.has_data() {
            let Some(n) = proxy_send_nonblocking(dst, &self.pending[self.sent..]) else {
                self.close_direction(dst, ProxyEnd::WriteFailed);
                return false;
            };
            self.sent += n;
            if self.sent == self.pending.len() {
                self.pending = Box::default();
                self.sent = 0;
            }
            return true;
        }

        let n = scratch.recv(src);
        if n <= 0 {
            if n < 0 && proxy_retryable() {
                return true;
            }
            self.close_direction(dst, ProxyEnd::SourceClosed);
            return n == 0;
        }
        let received = n as usize;
        let Some(sent) = proxy_send_nonblocking(dst, &scratch.bytes[..received]) else {
            self.close_direction(dst, ProxyEnd::WriteFailed);
            return false;
        };
        if sent < received {
            self.pending = scratch.save_tail(sent, received);
        }
        true
    }
}

struct ProxyConn {
    tcp_fd: OwnedFd,
    unix_fd: OwnedFd,
    unix_connecting: bool,
    tcp_to_unix: ProxyHalf,
    unix_to_tcp: ProxyHalf,
    drain_until: Option<Instant>,
}

impl ProxyConn {
    /// Dropping a TCP socket with unread input can reset the client even after
    /// SHUT_WR. Do not start the grace period until the response has drained.
    fn keep_after_relay(&mut self) -> bool {
        match (self.tcp_to_unix.end, self.unix_to_tcp.end) {
            (None, _) | (_, None) => true,
            (Some(ProxyEnd::WriteFailed), Some(ProxyEnd::SourceClosed)) => {
                self.drain_until = Some(Instant::now() + PROXY_UPLOAD_DRAIN);
                true
            }
            _ => false,
        }
    }

    /// Discard at most one read per turn. Only the TCP client remains
    /// interesting and the slot still counts against the connection cap.
    fn drain_upload(
        &self,
        until: Instant,
        revents: libc::c_short,
        scratch: &mut ProxyScratch,
    ) -> bool {
        if Instant::now() >= until || revents & libc::POLLNVAL != 0 {
            return false;
        }
        if revents == 0 {
            return true;
        }
        match scratch.recv(self.tcp_fd.as_raw_fd()) {
            n if n >= 0 => n > 0,
            _ => match io::Error::last_os_error().kind() {
                io::ErrorKind::Interrupted => true,
                io::ErrorKind::WouldBlock => revents & (libc::POLLHUP | libc::POLLERR) == 0,
                _ => false,
            },
        }
    }
}

fn create_wakeup_pipe() -> Result<(OwnedFd, OwnedFd), VmmError> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` is valid writable storage for `pipe(2)`.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(VmmError::Io {
            context: "creating port-proxy shutdown wakeup pipe",
            source: io::Error::last_os_error(),
        });
    }
    // SAFETY: `pipe(2)` succeeded and returned two freshly owned descriptors.
    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    // SAFETY: `pipe(2)` succeeded and returned two freshly owned descriptors.
    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    for fd in [read_fd.as_raw_fd(), write_fd.as_raw_fd()] {
        // SAFETY: `fd` is a live pipe descriptor owned by this function.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0
            || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
            || unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0
        {
            return Err(VmmError::Io {
                context: "configuring port-proxy shutdown wakeup pipe",
                source: io::Error::last_os_error(),
            });
        }
    }
    Ok((read_fd, write_fd))
}

struct SignalWakeGuard {
    registered: bool,
    _write_fd: OwnedFd,
}

impl SignalWakeGuard {
    fn new(write_fd: OwnedFd, register_signal_wake: bool) -> Self {
        if register_signal_wake {
            PORT_PROXY_WAKE_WRITE_FD.store(write_fd.as_raw_fd(), Ordering::Release);
        }
        Self {
            registered: register_signal_wake,
            _write_fd: write_fd,
        }
    }
}

impl Drop for SignalWakeGuard {
    fn drop(&mut self) {
        if self.registered {
            // Clear the global descriptor BEFORE `_write_fd` closes so the signal handler
            // never writes to a closed or reused descriptor.
            PORT_PROXY_WAKE_WRITE_FD.store(-1, Ordering::Release);
        }
    }
}

/// Destination for publishing [`ProxyReadyReport`] once all host TCP listeners are bound.
enum ProxyReadySink<'a> {
    File(&'a Path),
    Fd(OwnedFd),
}

fn ensure_fd_at_least_3(fd: OwnedFd) -> Result<OwnedFd, VmmError> {
    if fd.as_raw_fd() >= 3 {
        return Ok(fd);
    }
    // SAFETY: `F_DUPFD_CLOEXEC` duplicates `fd` onto the lowest available descriptor `>= 3`
    // with `FD_CLOEXEC` set atomically, preventing stdio redirection (0/1/2) from clobbering it.
    let duped = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
    if duped < 0 {
        return Err(VmmError::Io {
            context: "duplicating port-proxy readiness pipe above stdio descriptors",
            source: io::Error::last_os_error(),
        });
    }
    // SAFETY: `duped` is a newly allocated valid descriptor >= 3 owned exclusively here.
    Ok(unsafe { OwnedFd::from_raw_fd(duped) })
}

fn create_cloexec_pipe() -> Result<(OwnedFd, OwnedFd), VmmError> {
    let mut fds = [0 as libc::c_int; 2];
    #[cfg(target_os = "linux")]
    // SAFETY: `fds` is a valid two-element writable array for `pipe2(2)`.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(VmmError::Io {
            context: "creating port-proxy readiness pipe",
            source: io::Error::last_os_error(),
        });
    }
    #[cfg(not(target_os = "linux"))]
    {
        // SAFETY: `fds` is a valid two-element writable array for `pipe(2)`.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(VmmError::Io {
                context: "creating port-proxy readiness pipe",
                source: io::Error::last_os_error(),
            });
        }
        for &fd in &fds {
            // SAFETY: `fd` is a newly created valid pipe descriptor.
            let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                // SAFETY: Close both descriptors before returning on error.
                unsafe {
                    let _ = libc::close(fds[0]);
                    let _ = libc::close(fds[1]);
                }
                return Err(VmmError::Io {
                    context: "setting FD_CLOEXEC on port-proxy readiness pipe",
                    source: err,
                });
            }
        }
    }
    // SAFETY: Both descriptors are newly created valid fds owned exclusively by this scope.
    let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    Ok((ensure_fd_at_least_3(r)?, ensure_fd_at_least_3(w)?))
}

fn write_all_fd(fd: libc::c_int, bytes: &[u8]) -> io::Result<()> {
    let mut written = 0usize;
    while written < bytes.len() {
        // SAFETY: `fd` is an open writable descriptor and `bytes[written..]` is valid memory.
        let n = unsafe { libc::write(fd, bytes[written..].as_ptr().cast(), bytes.len() - written) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "zero-byte write to port-proxy readiness pipe",
            ));
        }
        written += n as usize;
    }
    Ok(())
}

/// Bind all configured `127.0.0.1:<host_port>` listeners, publish `ready_path` atomically,
/// and proxy accepted TCP streams to each corresponding `libkrun` vsock Unix socket until
/// `stop_flag` becomes true.
pub fn run_port_proxy_loop(
    spec: &ProxySpec,
    ready_path: &Path,
    stop_flag: &Arc<AtomicBool>,
) -> Result<(), VmmError> {
    // External callers toggle `stop_flag` directly without signaling the wakeup pipe,
    // so bound `poll(2)` wait to 50ms while keeping accept latency event-driven (0ms).
    run_port_proxy_loop_inner(spec, ProxyReadySink::File(ready_path), stop_flag, 50, false)
}

/// Bind all configured `127.0.0.1:<host_port>` listeners, write the bounded JSON
/// [`ProxyReadyReport`] to `ready_fd` and close it immediately, then proxy accepted TCP streams
/// until `stop_flag` becomes true.
pub fn run_port_proxy_loop_to_fd(
    spec: &ProxySpec,
    ready_fd: OwnedFd,
    stop_flag: &Arc<AtomicBool>,
) -> Result<(), VmmError> {
    run_port_proxy_loop_inner(spec, ProxyReadySink::Fd(ready_fd), stop_flag, 50, false)
}

fn run_port_proxy_loop_inner(
    spec: &ProxySpec,
    ready_sink: ProxyReadySink<'_>,
    stop_flag: &Arc<AtomicBool>,
    poll_timeout_ms: libc::c_int,
    register_signal_wake: bool,
) -> Result<(), VmmError> {
    let mut listeners: Vec<(TcpListener, PathBuf)> = Vec::with_capacity(spec.bindings.len());
    let mut bound: Vec<BoundForward> = Vec::with_capacity(spec.bindings.len());

    for entry in &spec.bindings {
        let addr = SocketAddr::from(([127, 0, 0, 1], entry.host_port));
        let listener = TcpListener::bind(addr).map_err(|source| VmmError::Io {
            context: "binding stack host loopback TCP forward listener",
            source,
        })?;
        let actual_port = listener
            .local_addr()
            .map_err(|source| VmmError::Io {
                context: "reading bound TCP forward port",
                source,
            })?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|source| VmmError::Io {
                context: "setting TCP forward listener nonblocking",
                source,
            })?;
        bound.push(BoundForward {
            service_id: entry.service_id.clone(),
            host_port: actual_port,
            guest_port: entry.guest_port,
            vsock_port: entry.vsock_port,
            host_socket_path: entry.host_socket_path.clone(),
        });
        listeners.push((listener, entry.host_socket_path.clone()));
    }

    let (wake_read, wake_write) = create_wakeup_pipe()?;
    let _wake_guard = SignalWakeGuard::new(wake_write, register_signal_wake);

    let pid = std::process::id();
    let Some(start_token) = process_start_token(pid).filter(|&tok| tok != 0) else {
        return Err(VmmError::supervisor(
            "stack_port_proxy",
            format!("unable to resolve non-zero kernel start token for port-proxy pid {pid}"),
        ));
    };
    let report = ProxyReadyReport {
        pid,
        start_token,
        bindings: bound,
    };
    match ready_sink {
        ProxyReadySink::File(ready_path) => {
            write_atomic_json_file(ready_path, &report, 0o600)?;
        }
        ProxyReadySink::Fd(ready_fd) => {
            let bytes = serde_json::to_vec(&report).map_err(|source| VmmError::Json {
                context: "serializing port-proxy readiness report",
                reason: source.to_string(),
            })?;
            if bytes.len() as u64 > MAX_PERSISTED_JSON_BYTES {
                return Err(VmmError::invalid_input(
                    "proxy_ready",
                    "serialized port-proxy readiness report exceeds size limit",
                ));
            }
            write_all_fd(ready_fd.as_raw_fd(), &bytes).map_err(|source| VmmError::Io {
                context: "writing port-proxy readiness report to inherited pipe",
                source,
            })?;
            // Close the write end immediately so the parent sees EOF without delay and this
            // long-lived proxy process never retains the readiness pipe descriptor.
            drop(ready_fd);
        }
    }

    let listener_count = listeners.len();
    let max_conns = effective_proxy_max_conns(listener_count);
    let wake_index = listener_count;
    let mut conns: Vec<ProxyConn> = Vec::new();
    let mut scratch = ProxyScratch::new();
    let mut pfds: Vec<libc::pollfd> = Vec::with_capacity(listener_count + 1 + 16);
    let mut accept_backoff_until: Option<Instant> = None;

    while !stop_flag.load(Ordering::SeqCst) && !PORT_PROXY_STOP.load(Ordering::SeqCst) {
        if accept_backoff_until.is_some_and(|until| Instant::now() >= until) {
            accept_backoff_until = None;
        }
        pfds.clear();
        let can_accept = conns.len() < max_conns && accept_backoff_until.is_none();
        for (listener, _) in &listeners {
            pfds.push(libc::pollfd {
                fd: if can_accept { listener.as_raw_fd() } else { -1 },
                events: libc::POLLIN,
                revents: 0,
            });
        }
        pfds.push(libc::pollfd {
            fd: wake_read.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        // Recount allocated tails while building the poll list. New tails
        // are charged immediately, freed space is reused on the next poll.
        scratch.spare = PROXY_SPARE_BYTES;
        let mut poll_until = accept_backoff_until;
        for conn in &conns {
            scratch.account(conn.tcp_to_unix.pending.len());
            scratch.account(conn.unix_to_tcp.pending.len());
            if conn.unix_connecting {
                pfds.push(libc::pollfd {
                    fd: -1,
                    events: 0,
                    revents: 0,
                });
                pfds.push(libc::pollfd {
                    fd: conn.unix_fd.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                });
            } else {
                if let Some(until) = conn.drain_until {
                    poll_until = Some(poll_until.map_or(until, |previous| previous.min(until)));
                }
                let tcp_events = (if conn.drain_until.is_some() || conn.tcp_to_unix.wants_read() {
                    libc::POLLIN
                } else {
                    0
                }) | (if conn.unix_to_tcp.has_data() {
                    libc::POLLOUT
                } else {
                    0
                });
                let unix_events = (if conn.unix_to_tcp.wants_read() {
                    libc::POLLIN
                } else {
                    0
                }) | (if conn.tcp_to_unix.has_data() {
                    libc::POLLOUT
                } else {
                    0
                });
                pfds.push(libc::pollfd {
                    fd: if tcp_events == 0 {
                        -1
                    } else {
                        conn.tcp_fd.as_raw_fd()
                    },
                    events: tcp_events,
                    revents: 0,
                });
                pfds.push(libc::pollfd {
                    fd: if unix_events == 0 {
                        -1
                    } else {
                        conn.unix_fd.as_raw_fd()
                    },
                    events: unix_events,
                    revents: 0,
                });
            }
        }

        let effective_timeout_ms = if let Some(until) = poll_until {
            let remaining_ms = until
                .saturating_duration_since(Instant::now())
                .as_millis()
                .clamp(1, i32::MAX as u128) as libc::c_int;
            if poll_timeout_ms < 0 {
                remaining_ms
            } else {
                poll_timeout_ms.min(remaining_ms)
            }
        } else {
            poll_timeout_ms
        };

        // SAFETY: All listener, wakeup, and active connection fds remain owned across `poll(2)`.
        let ready = unsafe {
            libc::poll(
                pfds.as_mut_ptr(),
                pfds.len() as libc::nfds_t,
                effective_timeout_ms,
            )
        };
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(VmmError::Io {
                context: "polling stack port-proxy listeners",
                source: err,
            });
        }
        if ready == 0 && poll_until.is_none() {
            continue;
        }
        if (pfds[wake_index].revents & libc::POLLIN) != 0 {
            let mut drain = [0u8; 64];
            // SAFETY: `wake_read` is a live nonblocking pipe descriptor.
            while unsafe {
                libc::read(
                    wake_read.as_raw_fd(),
                    drain.as_mut_ptr().cast(),
                    drain.len(),
                )
            } > 0
            {}
            if stop_flag.load(Ordering::SeqCst) || PORT_PROXY_STOP.load(Ordering::SeqCst) {
                break;
            }
            continue;
        }

        // Step existing connections first so finished slots free up before accepting new peers.
        // Each pair of poll results belongs to the connection at its original index.
        // Walk backwards so swap_remove only moves peers we already processed.
        for idx in (0..conns.len()).rev() {
            let pfd_base = wake_index + 1 + 2 * idx;
            let tcp_revents = pfds[pfd_base].revents;
            let unix_revents = pfds[pfd_base + 1].revents;

            let keep = if let Some(until) = conns[idx].drain_until {
                conns[idx].drain_upload(until, tcp_revents, &mut scratch)
            } else if tcp_revents == 0 && unix_revents == 0 {
                true
            } else if ((tcp_revents | unix_revents) & libc::POLLNVAL) != 0 {
                false
            } else if conns[idx].unix_connecting {
                if (unix_revents & (libc::POLLOUT | libc::POLLERR | libc::POLLHUP)) != 0 {
                    if check_socket_connect_error(conns[idx].unix_fd.as_raw_fd()) {
                        conns[idx].unix_connecting = false;
                        true
                    } else {
                        false
                    }
                } else {
                    true
                }
            } else {
                let conn = &mut conns[idx];
                let t2u_ready = (conn.tcp_to_unix.wants_read()
                    && (tcp_revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0)
                    || (conn.tcp_to_unix.has_data()
                        && (unix_revents & (libc::POLLOUT | libc::POLLERR | libc::POLLHUP)) != 0);
                let u2t_ready = (conn.unix_to_tcp.wants_read()
                    && (unix_revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0)
                    || (conn.unix_to_tcp.has_data()
                        && (tcp_revents & (libc::POLLOUT | libc::POLLERR | libc::POLLHUP)) != 0);

                if t2u_ready {
                    conn.tcp_to_unix.step(
                        conn.tcp_fd.as_raw_fd(),
                        conn.unix_fd.as_raw_fd(),
                        &mut scratch,
                    );
                }
                if u2t_ready {
                    conn.unix_to_tcp.step(
                        conn.unix_fd.as_raw_fd(),
                        conn.tcp_fd.as_raw_fd(),
                        &mut scratch,
                    );
                }
                conn.keep_after_relay()
            };

            if !keep {
                conns.swap_remove(idx);
                accept_backoff_until = None;
            }
        }

        // Accept new TCP connections up to `max_conns` with bounded attempts per listener tick
        // so sustained refused-backend traffic cannot starve active relays or shutdown.
        for (lidx, (listener, uds_path)) in listeners.iter().enumerate() {
            if stop_flag.load(Ordering::SeqCst) || PORT_PROXY_STOP.load(Ordering::SeqCst) {
                break;
            }
            if accept_backoff_until.is_some()
                || (pfds[lidx].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) == 0
            {
                continue;
            }
            let mut attempts = 0usize;
            while conns.len() < max_conns && attempts < MAX_ACCEPTS_PER_LISTENER_TICK {
                if stop_flag.load(Ordering::SeqCst) || PORT_PROXY_STOP.load(Ordering::SeqCst) {
                    break;
                }
                attempts += 1;
                match listener.accept() {
                    Ok((tcp, _peer)) => {
                        let _ = tcp.set_nodelay(true);
                        let tcp_fd = OwnedFd::from(tcp);
                        if configure_nonblocking_cloexec_nosigpipe(tcp_fd.as_raw_fd()).is_err() {
                            continue;
                        }
                        let (unix_fd, unix_connecting) = match connect_unix_nonblocking(uds_path) {
                            Ok(pair) => pair,
                            Err(err) if is_fd_exhaustion(&err) => {
                                accept_backoff_until =
                                    Some(Instant::now() + PROXY_ACCEPT_EMFILE_BACKOFF);
                                break;
                            }
                            Err(_) => continue,
                        };
                        conns.push(ProxyConn {
                            tcp_fd,
                            unix_fd,
                            unix_connecting,
                            tcp_to_unix: ProxyHalf::default(),
                            unix_to_tcp: ProxyHalf::default(),
                            drain_until: None,
                        });
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) if is_fd_exhaustion(&err) => {
                        accept_backoff_until = Some(Instant::now() + PROXY_ACCEPT_EMFILE_BACKOFF);
                        break;
                    }
                    Err(_) => break,
                }
            }
        }
    }

    Ok(())
}

/// Entrypoint for `--internal-vmm-port-proxy --spec <path> --ready <path>`.
pub fn run_port_proxy(spec_path: &Path, ready_path: &Path) -> Result<(), VmmError> {
    let _ = validate_absolute_host_path("spec", spec_path)?;
    let _ = validate_absolute_host_path("ready", ready_path)?;
    PORT_PROXY_STOP.store(false, Ordering::SeqCst);

    // SAFETY: `handle_port_proxy_signal` only touches atomics and calls async-signal-safe
    // `write(2)` on a nonblocking pipe write fd; ignoring `SIGPIPE` ensures peer resets
    // surface as `EPIPE` rather than terminating the detached proxy.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        libc::signal(
            libc::SIGTERM,
            handle_port_proxy_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGINT,
            handle_port_proxy_signal as *const () as libc::sighandler_t,
        );
    }

    let spec: ProxySpec = read_bounded_json_file(
        spec_path,
        MAX_PERSISTED_JSON_BYTES,
        "reading stack port-proxy spec",
    )?;
    let stop_flag = Arc::new(AtomicBool::new(false));
    // Production proxy blocks indefinitely in `poll(2)` with zero idle wakeups;
    // SIGTERM/SIGINT wakes `poll(2)` immediately through the shutdown pipe.
    run_port_proxy_loop_inner(
        &spec,
        ProxyReadySink::File(ready_path),
        &stop_flag,
        -1,
        true,
    )
}

/// Single-byte authorization token written by `stack_up` on `--release-fd` strictly after
/// provisional `stack-state.json` ownership publication succeeds.
const PROXY_OWNERSHIP_RELEASE_BYTE: u8 = b'G';

/// Block on the launcher-owned release pipe until `stack_up` publishes provisional ownership
/// (`PROXY_OWNERSHIP_RELEASE_BYTE`). If the launcher dies (e.g. `SIGKILL`) or fails before
/// publication, the pipe closes with EOF and this returns an error so the proxy exits immediately
/// without binding host ports or becoming an orphan.
pub fn await_proxy_ownership_release(release_fd: OwnedFd) -> Result<(), VmmError> {
    let mut byte = [0u8; 1];
    loop {
        // SAFETY: `release_fd` is a valid owned readable pipe descriptor and `byte` is writable.
        let n = unsafe { libc::read(release_fd.as_raw_fd(), byte.as_mut_ptr().cast(), 1) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(VmmError::Io {
                context: "waiting for port-proxy ownership publication release",
                source: err,
            });
        }
        drop(release_fd);
        if n == 0 {
            return Err(VmmError::supervisor(
                "stack_port_proxy",
                "launcher exited before publishing port-proxy ownership",
            ));
        }
        if byte[0] != PROXY_OWNERSHIP_RELEASE_BYTE {
            return Err(VmmError::supervisor(
                "stack_port_proxy",
                format!(
                    "unexpected port-proxy ownership release byte 0x{:02x}",
                    byte[0]
                ),
            ));
        }
        return Ok(());
    }
}

/// Safe entrypoint for `--internal-vmm-port-proxy --spec <path> --ready-fd <fd>` (and optional
/// `--release-fd <fd>`), taking exclusively owned pipe descriptors.
pub fn run_port_proxy_with_ready_fd(
    spec_path: &Path,
    ready_fd: OwnedFd,
    release_fd: Option<OwnedFd>,
) -> Result<(), VmmError> {
    let _ = validate_absolute_host_path("spec", spec_path)?;
    if let Some(rel) = release_fd {
        await_proxy_ownership_release(rel)?;
    }

    PORT_PROXY_STOP.store(false, Ordering::SeqCst);
    // SAFETY: `handle_port_proxy_signal` only touches atomics and calls async-signal-safe
    // `write(2)` on a nonblocking pipe write fd; ignoring `SIGPIPE` ensures peer resets
    // surface as `EPIPE` rather than terminating the detached proxy.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        libc::signal(
            libc::SIGTERM,
            handle_port_proxy_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGINT,
            handle_port_proxy_signal as *const () as libc::sighandler_t,
        );
    }

    let spec: ProxySpec = read_bounded_json_file(
        spec_path,
        MAX_PERSISTED_JSON_BYTES,
        "reading stack port-proxy spec",
    )?;
    let stop_flag = Arc::new(AtomicBool::new(false));
    run_port_proxy_loop_inner(&spec, ProxyReadySink::Fd(ready_fd), &stop_flag, -1, true)
}

/// Entrypoint for `--internal-vmm-stack-worker --state-dir <dir> --libkrun <path>`.
pub fn run_stack_worker(state_dir: &Path, libkrun_path: &Path) -> Result<(), VmmError> {
    let _ = validate_absolute_host_path("state_dir", state_dir)?;
    let vm_config_path = state_dir.join("vm-config.json");
    run_vmm_worker(&vm_config_path, libkrun_path, None)
}

// ============================================================================
// HTTP Health Probing & Session Orchestration
// ============================================================================

/// Probe `http://127.0.0.1:<host_port><path>` with a bounded HTTP/1.0 GET request until a
/// `2xx` or `3xx` status code is returned or `timeout` elapses.
pub fn wait_for_http_health(
    host_port: u16,
    path: &str,
    timeout: Duration,
) -> Result<u16, VmmError> {
    wait_for_http_health_while(
        host_port,
        &StackHttpProbe::Legacy(path.to_owned()),
        timeout,
        None,
        Instant::now(),
        None,
        || Ok(()),
    )
}

fn wait_for_http_health_while(
    host_port: u16,
    probe: &StackHttpProbe,
    timeout: Duration,
    timing: Option<ResolvedHealthTiming>,
    container_started_at: Instant,
    interrupted: Option<&AtomicBool>,
    mut on_poll: impl FnMut() -> Result<(), VmmError>,
) -> Result<u16, VmmError> {
    let path = probe.path();
    validate_health_http_path(path)?;
    let addr = SocketAddr::from(([127, 0, 0, 1], host_port));
    let deadline = Instant::now() + timeout;
    let request =
        format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1:{host_port}\r\nConnection: close\r\n\r\n");
    let mut last_err = String::from("no response received");
    let mut delay = DEFAULT_POLL_INTERVAL;
    let mut consecutive_failures: u32 = 0;

    loop {
        if let Some(resolved) = timing {
            // Compose healthcheck semantics wait one interval (`start_interval` inside
            // `start_period`, else `interval_ms`) before Probe 1 and between consecutive probes.
            let interval = resolved.next_interval(container_started_at, Instant::now());
            let sleep_until = Instant::now() + interval;
            loop {
                if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                    return Err(VmmError::supervisor(
                        "stack_health_probe",
                        "interrupted while waiting for stack HTTP health readiness",
                    ));
                }
                let Some(outer_rem) = deadline
                    .checked_duration_since(Instant::now())
                    .filter(|d| !d.is_zero())
                else {
                    return Err(VmmError::supervisor(
                        "stack_health_probe",
                        format!(
                            "HTTP health probe http://127.0.0.1:{host_port} timed out after {}ms: {last_err}",
                            timeout.as_millis()
                        ),
                    ));
                };
                let Some(wait_rem) = sleep_until
                    .checked_duration_since(Instant::now())
                    .filter(|d| !d.is_zero())
                else {
                    break;
                };
                on_poll()?;
                thread::sleep(wait_rem.min(outer_rem).min(Duration::from_millis(100)));
            }
        }
        if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return Err(VmmError::supervisor(
                "stack_health_probe",
                "interrupted while waiting for stack HTTP health readiness",
            ));
        }
        let Some(remaining) = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
        else {
            return Err(VmmError::supervisor(
                "stack_health_probe",
                format!(
                    "HTTP health probe http://127.0.0.1:{host_port} timed out after {}ms: {last_err}",
                    timeout.as_millis()
                ),
            ));
        };

        on_poll()?;
        let probe_started_at = Instant::now();
        let configured_timeout = timing
            .map(|t| Duration::from_millis(t.timeout_ms))
            .unwrap_or_else(|| Duration::from_millis(500));
        let attempt_timeout = remaining.min(configured_timeout);
        let attempt_deadline = probe_started_at + attempt_timeout;
        match TcpStream::connect_timeout(&addr, attempt_timeout) {
            Ok(mut stream) => {
                let Some(write_rem) = attempt_deadline
                    .checked_duration_since(Instant::now())
                    .filter(|d| !d.is_zero())
                else {
                    last_err = "HTTP health probe timed out after connect".to_owned();
                    let truncated_by_outer = attempt_timeout < configured_timeout;
                    if timing.is_some() && truncated_by_outer {
                        return Err(VmmError::supervisor(
                            "stack_health_probe",
                            format!(
                                "HTTP health probe http://127.0.0.1:{host_port} timed out after {}ms: {last_err}",
                                timeout.as_millis()
                            ),
                        ));
                    }
                    if let Some(resolved) = timing {
                        let start_period = Duration::from_millis(resolved.start_period_ms);
                        if probe_started_at.saturating_duration_since(container_started_at)
                            >= start_period
                        {
                            consecutive_failures = consecutive_failures.saturating_add(1);
                            if consecutive_failures >= resolved.retries {
                                return Err(VmmError::supervisor(
                                    "stack_health_probe",
                                    format!(
                                        "HTTP health probe http://127.0.0.1:{host_port} failed {consecutive_failures}/{} consecutive times: {last_err}",
                                        resolved.retries
                                    ),
                                ));
                            }
                        }
                    }
                    continue;
                };
                let _ = stream.set_write_timeout(Some(write_rem));
                if let Err(err) = stream.write_all(request.as_bytes()) {
                    last_err = format!("write failed: {err}");
                } else {
                    let mut response = http_readiness::Response::default();
                    let mut status = None;
                    let mut timed_out_reading = false;
                    // Read complete Native headers in bounded chunks. Do not wait for
                    // a streaming body or starve the bootstrap session's keepalive.
                    loop {
                        if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                            return Err(VmmError::supervisor(
                                "stack_health_probe",
                                "interrupted while waiting for stack HTTP health readiness",
                            ));
                        }
                        on_poll()?;
                        let Some(read_rem) = attempt_deadline
                            .checked_duration_since(Instant::now())
                            .filter(|d| !d.is_zero())
                        else {
                            timed_out_reading = true;
                            break;
                        };
                        let slice = read_rem.min(Duration::from_millis(500));
                        let _ = stream.set_read_timeout(Some(slice));
                        let mut chunk = [0; 1024];
                        match stream.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(n) => match response.feed(probe, &chunk[..n]) {
                                http_readiness::Progress::More => continue,
                                http_readiness::Progress::Invalid => break,
                                http_readiness::Progress::Status(code) => {
                                    status = Some(code);
                                    break;
                                }
                            },
                            Err(err)
                                if matches!(
                                    err.kind(),
                                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                                ) =>
                            {
                                continue;
                            }
                            Err(_) => break,
                        }
                    }
                    if let Some(status) = status {
                        if probe.accepts(status) {
                            if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                                return Err(VmmError::supervisor(
                                    "stack_health_probe",
                                    "interrupted while waiting for stack HTTP health readiness",
                                ));
                            }
                            let now = Instant::now();
                            if deadline.checked_duration_since(now).is_none() {
                                return Err(VmmError::supervisor(
                                    "stack_health_probe",
                                    format!(
                                        "HTTP health probe http://127.0.0.1:{host_port} timed out after {}ms: {last_err}",
                                        timeout.as_millis()
                                    ),
                                ));
                            }
                            if attempt_deadline.checked_duration_since(now).is_some() {
                                return Ok(status);
                            }
                            last_err =
                                "HTTP health probe exceeded configured attempt timeout".to_owned();
                        } else {
                            last_err = format!("unhealthy HTTP status {status}");
                        }
                    } else if timed_out_reading {
                        last_err =
                            "HTTP health probe timed out waiting for response headers".to_owned();
                    } else {
                        last_err = "malformed or empty HTTP response".to_owned();
                    }
                }
            }
            Err(err) => {
                last_err = err.to_string();
            }
        }
        if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return Err(VmmError::supervisor(
                "stack_health_probe",
                "interrupted while waiting for stack HTTP health readiness",
            ));
        }
        if let Some(resolved) = timing {
            if deadline.checked_duration_since(Instant::now()).is_none() {
                return Err(VmmError::supervisor(
                    "stack_health_probe",
                    format!(
                        "HTTP health probe http://127.0.0.1:{host_port} timed out after {}ms: {last_err}",
                        timeout.as_millis()
                    ),
                ));
            }
            let start_period = Duration::from_millis(resolved.start_period_ms);
            if probe_started_at.saturating_duration_since(container_started_at) >= start_period {
                consecutive_failures = consecutive_failures.saturating_add(1);
                if consecutive_failures >= resolved.retries {
                    return Err(VmmError::supervisor(
                        "stack_health_probe",
                        format!(
                            "HTTP health probe http://127.0.0.1:{host_port} failed {consecutive_failures}/{} consecutive times: {last_err}",
                            resolved.retries
                        ),
                    ));
                }
            }
        } else {
            // A responding application may do real work on every probe (including
            // opening a DB pool). Keep the quick first retry and bound steady load.
            thread::sleep(delay.min(deadline.saturating_duration_since(Instant::now())));
            delay = (delay * 2).min(Duration::from_millis(250));
        }
    }
}

fn parse_http_status_code(response: &[u8]) -> Option<u16> {
    let first_line_end = response
        .iter()
        .position(|&b| b == b'\r' || b == b'\n')
        .unwrap_or(response.len());
    let line = std::str::from_utf8(&response[..first_line_end]).ok()?;
    let mut parts = line.split_ascii_whitespace();
    let version = parts.next()?;
    if !version.starts_with("HTTP/") {
        return None;
    }
    parts.next()?.parse::<u16>().ok()
}

/// Execute a single generation-bound `ContainerHealthProbe` RPC that unblocks promptly (within
/// `<= 25 ms`) if `interrupted` is raised — without shortening the configured probe timeout when
/// running uninterrupted. Shutting down the duplicated stream also triggers EOF on the guest
/// agent's peer descriptor so the in-guest probe process group is killed and reaped immediately.
fn run_cancellable_health_probe(
    session: &mut Session<'_>,
    service_id: &str,
    spec: ContainerHealthProbeSpec,
    interrupted: Option<&AtomicBool>,
) -> Result<ContainerHealthProbeOutcome, VmmError> {
    let Some(flag) = interrupted else {
        return session
            .container_health_probe(spec)
            .map_err(|source| VmmError::Protocol {
                context: "running stack service exec health probe",
                source,
            });
    };
    if flag.load(Ordering::SeqCst) {
        return Err(VmmError::supervisor(
            "stack_health_exec",
            format!("interrupted while waiting for exec health of service '{service_id}'"),
        ));
    }
    let cancel_stream = session.try_clone_stream().map_err(|source| VmmError::Io {
        context: "cloning agent session socket for cancellable health probe",
        source,
    })?;
    let state = (Mutex::new(false), Condvar::new());
    let cancelled = AtomicBool::new(false);
    let outcome = std::thread::scope(|scope| {
        let watcher = thread::Builder::new()
            .name("health-cancel".to_owned())
            .spawn_scoped(scope, || {
                let (lock, cvar) = &state;
                let mut finished = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                while !*finished {
                    if flag.load(Ordering::SeqCst) {
                        cancelled.store(true, Ordering::Release);
                        let _ = cancel_stream.shutdown(Shutdown::Both);
                        break;
                    }
                    let (next, _) = cvar
                        .wait_timeout(finished, Duration::from_millis(25))
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    finished = next;
                }
            })
            .map_err(|source| VmmError::Io {
                context: "spawning health probe cancellation watcher thread",
                source,
            })?;
        let res = session.container_health_probe(spec);
        {
            let (lock, cvar) = &state;
            let mut finished = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            *finished = true;
            cvar.notify_all();
        }
        let _ = watcher.join();
        Ok::<_, VmmError>(res)
    })?;
    if cancelled.load(Ordering::Acquire) || flag.load(Ordering::SeqCst) {
        return Err(VmmError::supervisor(
            "stack_health_exec",
            format!("interrupted while waiting for exec health of service '{service_id}'"),
        ));
    }
    outcome.map_err(|source| VmmError::Protocol {
        context: "running stack service exec health probe",
        source,
    })
}

/// Wait for `interval` before the first exec health probe or between consecutive probes while
/// keeping the guest control session alive, checking `interrupted` promptly (`<= 250 ms`), and
/// failing fast if the container exits or conflicts during the wait.
fn wait_health_interval_while(
    session: &mut Session<'_>,
    service_id: &str,
    generation: u64,
    interval: Duration,
    deadline: Instant,
    interrupted: Option<&AtomicBool>,
    last_detail: &str,
) -> Result<(), VmmError> {
    const FULL_BACKOFF_MS: &[u64] = &[10, 25, 50, 100];
    const WAIT_CHUNK: Duration = Duration::from_millis(250);
    let sleep_until = Instant::now() + interval;
    let mut full_attempt = 0usize;

    loop {
        if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return Err(VmmError::supervisor(
                "stack_health_exec",
                format!("interrupted while waiting for exec health of service '{service_id}'"),
            ));
        }
        let Some(outer_rem) = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
        else {
            return Err(VmmError::supervisor(
                "stack_health_exec",
                format!("exec health probe for service '{service_id}' timed out: {last_detail}"),
            ));
        };
        let Some(wait_rem) = sleep_until
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
        else {
            return Ok(());
        };
        let chunk = wait_rem.min(outer_rem).min(WAIT_CHUNK);
        let chunk_ms = u32::try_from(chunk.as_millis().clamp(1, 250)).unwrap_or(250);
        session.set_timeout(outer_rem);
        match session
            .container_wait(service_id.to_owned(), generation, chunk_ms)
            .map_err(|source| VmmError::Protocol {
                context: "waiting between stack service exec health probes",
                source,
            })? {
            ContainerWaitOutcome::TimedOut { .. } => {
                full_attempt = 0;
            }
            ContainerWaitOutcome::Exited { exit_code, .. } => {
                return Err(VmmError::supervisor(
                    "stack_health_exec",
                    format!(
                        "service '{service_id}' exited with code {exit_code} before passing exec health probe"
                    ),
                ));
            }
            ContainerWaitOutcome::Absent => {
                return Err(VmmError::supervisor(
                    "stack_health_exec",
                    format!("service '{service_id}' disappeared before passing exec health probe"),
                ));
            }
            ContainerWaitOutcome::Conflict => {
                return Err(VmmError::supervisor(
                    "stack_health_exec",
                    format!(
                        "service '{service_id}' generation {generation} changed or conflicted before passing exec health probe"
                    ),
                ));
            }
            ContainerWaitOutcome::Unknown => {
                return Err(VmmError::supervisor(
                    "stack_health_exec",
                    format!(
                        "service '{service_id}' generation {generation} readiness state became unknown"
                    ),
                ));
            }
            ContainerWaitOutcome::Full => {
                let sleep_ms = FULL_BACKOFF_MS[full_attempt.min(FULL_BACKOFF_MS.len() - 1)];
                full_attempt = full_attempt.saturating_add(1);
                thread::sleep(Duration::from_millis(sleep_ms).min(chunk));
            }
        }
    }
}

/// Wait for `service_id`'s exec health probe to exit `0` before the shared deadline expires.
///
/// When `timing` is `Some(resolved)`, honors Compose healthcheck semantics (`timeout_ms`,
/// `interval_ms`, `retries`, `start_period_ms`, `start_interval_ms`, waiting one initial interval
/// before Probe 1) via generation-bound, cancellable `ContainerHealthProbe`
/// (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING`), which checks generation
/// and PID-1 liveness before forking, distinguishes explicit probe timeouts from app exit code
/// `124`, and omits stdout/stderr on the wire.
///
/// When `timing` is `None`, preserves legacy fast-polling behavior: delegates to guest-side
/// generation-bound `ContainerWaitReady` in bounded 2 s slices when negotiated, or falls back to
/// host-side `ContainerExec` + `ContainerPs` polling on older agents.
#[allow(clippy::too_many_arguments)]
fn wait_for_exec_health_while(
    session: &mut Session<'_>,
    service_id: &str,
    generation: Option<u64>,
    argv: &[String],
    env: &[String],
    workdir: &str,
    timing: Option<ResolvedHealthTiming>,
    container_started_at: Instant,
    deadline: Instant,
    interrupted: Option<&AtomicBool>,
) -> Result<(), VmmError> {
    if let Some(resolved) = timing {
        const FULL_BACKOFF_MS: &[u64] = &[10, 25, 50, 100];
        let required_caps = CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING;
        if !session.has_capability(required_caps) {
            return Err(VmmError::MissingCapability {
                required: required_caps,
                negotiated: session.capabilities,
            });
        }
        let Some(generation) = generation else {
            return Err(VmmError::supervisor(
                "stack_health_exec",
                format!(
                    "service '{service_id}' missing container generation for timed exec health probe"
                ),
            ));
        };
        let start_period = Duration::from_millis(resolved.start_period_ms);
        let configured_probe_timeout = Duration::from_millis(resolved.timeout_ms);
        let mut consecutive_failures: u32 = 0;
        let mut full_attempt: usize = 0;
        let mut last_detail = String::from("health exec not yet attempted");

        loop {
            // Compose healthcheck semantics wait one interval (`start_interval` inside
            // `start_period`, else `interval_ms`) before Probe 1 and between failed probes.
            let interval = resolved.next_interval(container_started_at, Instant::now());
            wait_health_interval_while(
                session,
                service_id,
                generation,
                interval,
                deadline,
                interrupted,
                &last_detail,
            )?;

            loop {
                if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                    return Err(VmmError::supervisor(
                        "stack_health_exec",
                        format!(
                            "interrupted while waiting for exec health of service '{service_id}'"
                        ),
                    ));
                }
                let Some(remaining) = deadline
                    .checked_duration_since(Instant::now())
                    .filter(|d| !d.is_zero())
                else {
                    return Err(VmmError::supervisor(
                        "stack_health_exec",
                        format!(
                            "exec health probe for service '{service_id}' timed out: {last_detail}"
                        ),
                    ));
                };

                let max_probe = remaining
                    .saturating_sub(HEALTH_EXEC_RPC_HEADROOM)
                    .min(configured_probe_timeout);
                if max_probe.is_zero() {
                    return Err(VmmError::supervisor(
                        "stack_health_exec",
                        format!(
                            "exec health probe for service '{service_id}' timed out: {last_detail}"
                        ),
                    ));
                }
                let truncated_by_outer = max_probe < configured_probe_timeout;
                let exec_timeout_ms =
                    u32::try_from(max_probe.as_millis().clamp(1, 600_000)).unwrap_or(600_000);

                let probe_started_at = Instant::now();
                session.set_timeout(remaining);
                match run_cancellable_health_probe(
                    session,
                    service_id,
                    ContainerHealthProbeSpec {
                        id: service_id.to_owned(),
                        generation,
                        argv: argv.to_vec(),
                        env: env.to_vec(),
                        workdir: workdir.to_owned(),
                        timeout_ms: exec_timeout_ms,
                    },
                    interrupted,
                )? {
                    ContainerHealthProbeOutcome::Completed {
                        exit_code: 0,
                        timed_out: false,
                        ..
                    } => {
                        if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                            return Err(VmmError::supervisor(
                                "stack_health_exec",
                                format!(
                                    "interrupted while waiting for exec health of service '{service_id}'"
                                ),
                            ));
                        }
                        let Some(post_remaining) = deadline
                            .checked_duration_since(Instant::now())
                            .filter(|d| !d.is_zero())
                        else {
                            return Err(VmmError::supervisor(
                                "stack_health_exec",
                                format!(
                                    "exec health probe for service '{service_id}' timed out: {last_detail}"
                                ),
                            ));
                        };
                        session.set_timeout(post_remaining);
                        return Ok(());
                    }
                    ContainerHealthProbeOutcome::Completed {
                        exit_code,
                        timed_out,
                        ..
                    } => {
                        full_attempt = 0;
                        last_detail = if timed_out {
                            format!("probe timed out after {exec_timeout_ms}ms")
                        } else {
                            format!("exit code {exit_code}")
                        };
                        if (timed_out && truncated_by_outer)
                            || deadline.checked_duration_since(Instant::now()).is_none()
                        {
                            return Err(VmmError::supervisor(
                                "stack_health_exec",
                                format!(
                                    "exec health probe for service '{service_id}' timed out: {last_detail}"
                                ),
                            ));
                        }
                        let in_start_period = probe_started_at
                            .saturating_duration_since(container_started_at)
                            < start_period;
                        if !in_start_period {
                            consecutive_failures = consecutive_failures.saturating_add(1);
                            if consecutive_failures >= resolved.retries {
                                return Err(VmmError::supervisor(
                                    "stack_health_exec",
                                    format!(
                                        "service '{service_id}' failed exec health probe {consecutive_failures}/{} consecutive times: {last_detail}",
                                        resolved.retries
                                    ),
                                ));
                            }
                        }
                        break;
                    }
                    ContainerHealthProbeOutcome::ContainerExited { exit_code, .. } => {
                        return Err(VmmError::supervisor(
                            "stack_health_exec",
                            format!(
                                "service '{service_id}' exited with code {exit_code} before passing exec health probe"
                            ),
                        ));
                    }
                    ContainerHealthProbeOutcome::Absent => {
                        return Err(VmmError::supervisor(
                            "stack_health_exec",
                            format!(
                                "service '{service_id}' disappeared before passing exec health probe"
                            ),
                        ));
                    }
                    ContainerHealthProbeOutcome::Conflict => {
                        return Err(VmmError::supervisor(
                            "stack_health_exec",
                            format!(
                                "service '{service_id}' generation {generation} changed or conflicted before passing exec health probe"
                            ),
                        ));
                    }
                    ContainerHealthProbeOutcome::Unknown => {
                        return Err(VmmError::supervisor(
                            "stack_health_exec",
                            format!(
                                "service '{service_id}' generation {generation} readiness state became unknown"
                            ),
                        ));
                    }
                    ContainerHealthProbeOutcome::Full => {
                        let Some(rem) = deadline
                            .checked_duration_since(Instant::now())
                            .filter(|d| !d.is_zero())
                        else {
                            return Err(VmmError::supervisor(
                                "stack_health_exec",
                                format!(
                                    "exec health probe for service '{service_id}' timed out while guest probes were full"
                                ),
                            ));
                        };
                        let sleep_ms = FULL_BACKOFF_MS[full_attempt.min(FULL_BACKOFF_MS.len() - 1)];
                        full_attempt = full_attempt.saturating_add(1);
                        thread::sleep(Duration::from_millis(sleep_ms).min(rem));
                    }
                }
            }
        }
    }

    if let Some(generation) = generation
        && session.has_capability(CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_WAIT_READY)
    {
        const FULL_BACKOFF_MS: &[u64] = &[10, 25, 50, 100];
        const WAIT_RPC_HEADROOM: Duration = Duration::from_millis(50);
        const GUEST_HEALTH_INTERVAL_MS: u32 = 20;
        let mut full_attempt = 0usize;
        let mut last_detail = String::from("health exec not yet attempted");

        loop {
            if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                return Err(VmmError::supervisor(
                    "stack_health_exec",
                    format!("interrupted while waiting for exec health of service '{service_id}'"),
                ));
            }
            let Some(remaining) = deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
            else {
                return Err(VmmError::supervisor(
                    "stack_health_exec",
                    format!(
                        "exec health probe for service '{service_id}' timed out: {last_detail}"
                    ),
                ));
            };

            // Preserve the legacy 2,000 ms per-probe budget whenever aggregate budget permits
            // while reserving framing headroom inside `remaining`.
            let slice_ms = remaining
                .saturating_sub(WAIT_RPC_HEADROOM)
                .min(Duration::from_secs(2))
                .as_millis()
                .clamp(1, 2_000) as u32;
            let probe_timeout_ms = slice_ms.clamp(50, 2_000);
            session.set_timeout(remaining);
            match session
                .container_wait_ready(ContainerWaitReadySpec {
                    id: service_id.to_owned(),
                    generation,
                    argv: argv.to_vec(),
                    env: env.to_vec(),
                    workdir: workdir.to_owned(),
                    timeout_ms: slice_ms,
                    interval_ms: GUEST_HEALTH_INTERVAL_MS,
                    probe_timeout_ms,
                })
                .map_err(|source| VmmError::Protocol {
                    context: "waiting for stack service exec health readiness",
                    source,
                })? {
                ContainerWaitReadyOutcome::Ready { .. } => {
                    if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                        return Err(VmmError::supervisor(
                            "stack_health_exec",
                            format!(
                                "interrupted while waiting for exec health of service '{service_id}'"
                            ),
                        ));
                    }
                    let Some(post_remaining) = deadline
                        .checked_duration_since(Instant::now())
                        .filter(|d| !d.is_zero())
                    else {
                        return Err(VmmError::supervisor(
                            "stack_health_exec",
                            format!(
                                "exec health probe for service '{service_id}' timed out: {last_detail}"
                            ),
                        ));
                    };
                    session.set_timeout(post_remaining);
                    return Ok(());
                }
                ContainerWaitReadyOutcome::ContainerExited { exit_code, .. } => {
                    return Err(VmmError::supervisor(
                        "stack_health_exec",
                        format!(
                            "service '{service_id}' exited with code {exit_code} before passing exec health probe"
                        ),
                    ));
                }
                ContainerWaitReadyOutcome::TimedOut {
                    last_exit_code,
                    attempts,
                    ..
                } => {
                    full_attempt = 0;
                    if attempts > 0 {
                        last_detail = format!("exit code {last_exit_code}");
                    }
                }
                ContainerWaitReadyOutcome::Absent => {
                    return Err(VmmError::supervisor(
                        "stack_health_exec",
                        format!(
                            "service '{service_id}' disappeared before passing exec health probe"
                        ),
                    ));
                }
                ContainerWaitReadyOutcome::Conflict => {
                    return Err(VmmError::supervisor(
                        "stack_health_exec",
                        format!(
                            "service '{service_id}' generation {generation} changed or conflicted before passing exec health probe"
                        ),
                    ));
                }
                ContainerWaitReadyOutcome::Unknown => {
                    return Err(VmmError::supervisor(
                        "stack_health_exec",
                        format!(
                            "service '{service_id}' generation {generation} readiness state became unknown"
                        ),
                    ));
                }
                ContainerWaitReadyOutcome::Full => {
                    // Preserve generation protection: never downgrade to generation-less
                    // ContainerExec/ContainerPs polling once a generation was captured.
                    let Some(rem) = deadline
                        .checked_duration_since(Instant::now())
                        .filter(|d| !d.is_zero())
                    else {
                        return Err(VmmError::supervisor(
                            "stack_health_exec",
                            format!(
                                "exec health probe for service '{service_id}' timed out while guest waiters were full"
                            ),
                        ));
                    };
                    let sleep_ms = FULL_BACKOFF_MS[full_attempt.min(FULL_BACKOFF_MS.len() - 1)];
                    full_attempt = full_attempt.saturating_add(1);
                    thread::sleep(Duration::from_millis(sleep_ms).min(rem));
                }
            }
        }
    }

    const BACKOFF_MS: &[u64] = &[20, 50, 100];
    let mut attempt = 0usize;
    let mut last_detail = String::from("health exec not yet attempted");

    loop {
        if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return Err(VmmError::supervisor(
                "stack_health_exec",
                format!("interrupted while waiting for exec health of service '{service_id}'"),
            ));
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(VmmError::supervisor(
                "stack_health_exec",
                format!("exec health probe for service '{service_id}' timed out: {last_detail}"),
            ));
        };

        let exec_timeout_ms = u32::try_from(remaining.as_millis().clamp(1, 2_000)).unwrap_or(2_000);
        session.set_timeout(remaining);
        match session.container_exec(ContainerExecSpec {
            id: service_id.to_owned(),
            argv: argv.to_vec(),
            env: env.to_vec(),
            workdir: workdir.to_owned(),
            timeout_ms: exec_timeout_ms,
            max_output_bytes: 0,
        }) {
            Ok(res) if res.exit_code == 0 => return Ok(()),
            Ok(res) => {
                last_detail = format!("exit code {}", res.exit_code);
            }
            Err(hack_vm_protocol::Error::Invalid) => {
                last_detail = "container unavailable for exec".to_owned();
            }
            Err(source) => {
                return Err(VmmError::Protocol {
                    context: "running stack service exec health probe",
                    source,
                });
            }
        }

        // Fail fast if the service container has already exited instead of waiting out the deadline.
        let Some(ps_remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(VmmError::supervisor(
                "stack_health_exec",
                format!("exec health probe for service '{service_id}' timed out: {last_detail}"),
            ));
        };
        session.set_timeout(ps_remaining);
        let containers = session
            .container_ps()
            .map_err(|source| VmmError::Protocol {
                context: "checking stack service state after exec health failure",
                source,
            })?;
        match containers.into_iter().find(|c| c.id == service_id) {
            Some(info) if info.state == "exited" => {
                return Err(VmmError::supervisor(
                    "stack_health_exec",
                    format!(
                        "service '{service_id}' exited with code {} before passing exec health probe",
                        info.exit_code
                    ),
                ));
            }
            None => {
                return Err(VmmError::supervisor(
                    "stack_health_exec",
                    format!("service '{service_id}' disappeared before passing exec health probe"),
                ));
            }
            Some(_) => {}
        }

        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(VmmError::supervisor(
                "stack_health_exec",
                format!("exec health probe for service '{service_id}' timed out: {last_detail}"),
            ));
        };
        let sleep_ms = BACKOFF_MS[attempt.min(BACKOFF_MS.len() - 1)];
        attempt = attempt.saturating_add(1);
        thread::sleep(Duration::from_millis(sleep_ms).min(remaining));
    }
}

/// Wait for an init/migration service to exit cleanly (`exit_code == 0`).
///
/// When `CAP_CONTAINER_WAIT` is negotiated and a monotonic `generation` was captured at start,
/// blocks inside the guest via generation-bound `ContainerWait` (event-driven `pidfd` in bounded
/// 1s slices for interruptibility and keepalive), eliminating `ContainerPs` polling on the
/// negotiated path. Once a generation has been captured, every subsequent observation retains that
/// generation (including bounded retries on `Full`). Falls back to `ContainerPs` backoff polling
/// only for older guest agents that did not negotiate `CAP_CONTAINER_WAIT`.
/// Fails fast on non-zero exit code, generation conflict, missing container, or expired deadline.
fn wait_for_container_exit_while(
    session: &mut Session<'_>,
    service_id: &str,
    generation: Option<u64>,
    deadline: Instant,
    interrupted: Option<&AtomicBool>,
) -> Result<(), VmmError> {
    if let Some(generation) = generation
        && session.has_capability(CAP_CONTAINER | CAP_CONTAINER_WAIT)
    {
        const FULL_BACKOFF_MS: &[u64] = &[10, 25, 50, 100];
        const WAIT_RPC_HEADROOM: Duration = Duration::from_millis(50);
        let mut full_attempt = 0usize;

        loop {
            if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                return Err(VmmError::supervisor(
                    "stack_init_exit",
                    format!("interrupted while waiting for init service '{service_id}' to exit"),
                ));
            }
            let Some(remaining) = deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
            else {
                return Err(VmmError::supervisor(
                    "stack_init_exit",
                    format!("timed out waiting for init service '{service_id}' to complete"),
                ));
            };
            // Keep the transport timeout strictly within the remaining aggregate budget and
            // reserve framing headroom inside that budget when selecting the guest wait slice.
            let slice_ms = remaining
                .saturating_sub(WAIT_RPC_HEADROOM)
                .min(Duration::from_secs(1))
                .as_millis()
                .clamp(1, 1_000) as u32;
            session.set_timeout(remaining);
            match session
                .container_wait(service_id, generation, slice_ms)
                .map_err(|source| VmmError::Protocol {
                    context: "waiting for stack init service completion",
                    source,
                })? {
                ContainerWaitOutcome::Exited { exit_code: 0, .. } => {
                    if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                        return Err(VmmError::supervisor(
                            "stack_init_exit",
                            format!(
                                "interrupted while waiting for init service '{service_id}' to exit"
                            ),
                        ));
                    }
                    let Some(post_remaining) = deadline
                        .checked_duration_since(Instant::now())
                        .filter(|d| !d.is_zero())
                    else {
                        return Err(VmmError::supervisor(
                            "stack_init_exit",
                            format!(
                                "timed out waiting for init service '{service_id}' to complete"
                            ),
                        ));
                    };
                    session.set_timeout(post_remaining);
                    return Ok(());
                }
                ContainerWaitOutcome::Exited { exit_code, .. } => {
                    return Err(VmmError::supervisor(
                        "stack_init_exit",
                        format!(
                            "init service '{service_id}' exited with non-zero code {exit_code}"
                        ),
                    ));
                }
                ContainerWaitOutcome::TimedOut { .. } => {
                    full_attempt = 0;
                    continue;
                }
                ContainerWaitOutcome::Conflict => {
                    return Err(VmmError::supervisor(
                        "stack_init_exit",
                        format!(
                            "init service '{service_id}' generation {generation} changed or conflicted while waiting"
                        ),
                    ));
                }
                ContainerWaitOutcome::Absent => {
                    return Err(VmmError::supervisor(
                        "stack_init_exit",
                        format!("init service '{service_id}' not found in guest container list"),
                    ));
                }
                ContainerWaitOutcome::Full => {
                    // Guest waiter cap reached: retain strict generation binding by retrying
                    // ContainerWait with bounded backoff against the aggregate deadline rather
                    // than falling back to generation-less ContainerPs.
                    let Some(rem) = deadline
                        .checked_duration_since(Instant::now())
                        .filter(|d| !d.is_zero())
                    else {
                        return Err(VmmError::supervisor(
                            "stack_init_exit",
                            format!(
                                "timed out waiting for init service '{service_id}' to complete (guest wait slots full)"
                            ),
                        ));
                    };
                    let sleep_ms = FULL_BACKOFF_MS[full_attempt.min(FULL_BACKOFF_MS.len() - 1)];
                    full_attempt = full_attempt.saturating_add(1);
                    thread::sleep(Duration::from_millis(sleep_ms).min(rem));
                }
                ContainerWaitOutcome::Unknown => {
                    return Err(VmmError::supervisor(
                        "stack_init_exit",
                        format!(
                            "guest agent reported unknown wait outcome for init service '{service_id}'"
                        ),
                    ));
                }
            }
        }
    }

    const BACKOFF_MS: &[u64] = &[10, 25, 50, 100];
    let mut attempt = 0usize;

    loop {
        if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return Err(VmmError::supervisor(
                "stack_init_exit",
                format!("interrupted while waiting for init service '{service_id}' to exit"),
            ));
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(VmmError::supervisor(
                "stack_init_exit",
                format!("timed out waiting for init service '{service_id}' to complete"),
            ));
        };

        session.set_timeout(remaining);
        let containers = session
            .container_ps()
            .map_err(|source| VmmError::Protocol {
                context: "polling stack init service completion",
                source,
            })?;
        match containers.into_iter().find(|c| c.id == service_id) {
            Some(info) if info.state == "exited" && info.exit_code == 0 => return Ok(()),
            Some(info) if info.state == "exited" => {
                return Err(VmmError::supervisor(
                    "stack_init_exit",
                    format!(
                        "init service '{service_id}' exited with non-zero code {}",
                        info.exit_code
                    ),
                ));
            }
            Some(_) => {}
            None => {
                return Err(VmmError::supervisor(
                    "stack_init_exit",
                    format!("init service '{service_id}' not found in guest container list"),
                ));
            }
        }

        let sleep_ms = BACKOFF_MS[attempt.min(BACKOFF_MS.len() - 1)];
        attempt = attempt.saturating_add(1);
        thread::sleep(Duration::from_millis(sleep_ms).min(remaining));
    }
}

fn validate_service_mounts(
    svc: &StackServiceSpec,
    shares: &[StackShareSpec],
) -> Result<(), VmmError> {
    if svc.mounts.len() > MAX_CONTAINER_MOUNTS {
        return Err(VmmError::invalid_input(
            "services.mounts",
            format!(
                "service '{}' declares {} mounts exceeding maximum of {MAX_CONTAINER_MOUNTS}",
                svc.id,
                svc.mounts.len()
            ),
        ));
    }
    let mut seen_targets = BTreeSet::new();
    for mount in &svc.mounts {
        if !is_valid_container_mount_source(&mount.source) {
            return Err(VmmError::invalid_input(
                "services.mounts.source",
                format!(
                    "service '{}' mount source '{}' must be a canonical non-root absolute path",
                    svc.id, mount.source
                ),
            ));
        }
        if !is_valid_container_mount_target(&mount.target) {
            return Err(VmmError::invalid_input(
                "services.mounts.target",
                format!(
                    "service '{}' mount target '{}' must be a canonical non-root container path outside /proc, /dev, and /sys",
                    svc.id, mount.target
                ),
            ));
        }
        if !seen_targets.insert(mount.target.as_str()) {
            return Err(VmmError::invalid_input(
                "services.mounts.target",
                format!(
                    "service '{}' declares duplicate mount target '{}'",
                    svc.id, mount.target
                ),
            ));
        }
        let matched_share = shares
            .iter()
            .filter_map(|share| {
                let root = share.guest_path.trim_end_matches('/');
                if !is_valid_container_mount_source(root) {
                    return None;
                }
                let under = mount.source == root
                    || mount
                        .source
                        .strip_prefix(root)
                        .is_some_and(|rest| rest.starts_with('/'));
                under.then_some((root.len(), share))
            })
            .max_by_key(|(len, _)| *len)
            .map(|(_, share)| share);
        let Some(share) = matched_share else {
            return Err(VmmError::invalid_input(
                "services.mounts.source",
                format!(
                    "service '{}' mount source '{}' is not under any declared stack share",
                    svc.id, mount.source
                ),
            ));
        };
        if share.readonly && !mount.readonly {
            return Err(VmmError::invalid_input(
                "services.mounts.readonly",
                format!(
                    "service '{}' read-write mount '{}' cannot target read-only share '{}' ('{}')",
                    svc.id, mount.source, share.tag, share.guest_path
                ),
            ));
        }
    }
    Ok(())
}

fn is_explicit_root_user_spec(spec: &str) -> bool {
    let is_root_part = |part: &str| {
        part.eq_ignore_ascii_case("root")
            || (part.bytes().all(|b| b.is_ascii_digit()) && part.parse::<u32>() == Ok(0))
    };
    match spec.split_once(':') {
        Some((u, g)) => is_root_part(u) || is_root_part(g),
        None => is_root_part(spec),
    }
}

/// Compute the deduplicated list of loopback `/etc/hosts` aliases for `svc`: all stack sibling
/// service IDs (when valid hostnames) followed by explicit `svc.hosts`.
pub(crate) fn effective_service_hosts(
    manifest: &StackManifest,
    svc: &StackServiceSpec,
) -> Vec<String> {
    let mut hosts = Vec::new();
    let mut push_unique = |candidate: &str| {
        if is_valid_container_host(candidate)
            && !hosts
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(candidate))
        {
            hosts.push(candidate.to_owned());
        }
    };
    for sibling in &manifest.services {
        push_unique(&sibling.id);
    }
    for extra in &svc.hosts {
        push_unique(extra);
    }
    hosts
}

fn service_has_etc_hosts_mount_conflict(svc: &StackServiceSpec) -> bool {
    svc.mounts
        .iter()
        .any(|m| m.target == "/etc" || m.target == "/etc/hosts")
}

fn validate_service_hosts_mount_conflict(
    svc: &StackServiceSpec,
    hosts: &[String],
) -> Result<(), VmmError> {
    if !hosts.is_empty() && service_has_etc_hosts_mount_conflict(svc) {
        return Err(VmmError::invalid_input(
            "services.mounts.target",
            format!(
                "service '{}' bind mount targeting '/etc' conflicts with synthesized /etc/hosts aliases",
                svc.id
            ),
        ));
    }
    Ok(())
}

fn validate_service_user_and_hosts(
    svc: &StackServiceSpec,
    manifest: &StackManifest,
) -> Result<(), VmmError> {
    if let Some(ref user) = svc.user {
        if user.is_empty() || !is_valid_container_user(user) {
            return Err(VmmError::invalid_input(
                "services.user",
                format!(
                    "service '{}' specifies invalid user '{}' (expected non-root uid[:gid] or name[:group])",
                    svc.id, user
                ),
            ));
        }
        if is_explicit_root_user_spec(user) {
            return Err(VmmError::invalid_input(
                "services.user",
                format!(
                    "service '{}' specifies root user '{}' which is forbidden for direct containers",
                    svc.id, user
                ),
            ));
        }
    }
    for (idx, host) in svc.hosts.iter().enumerate() {
        if !is_valid_container_host(host) {
            return Err(VmmError::invalid_input(
                "services.hosts",
                format!(
                    "service '{}' specifies invalid host alias '{}'",
                    svc.id, host
                ),
            ));
        }
        if svc.hosts[..idx]
            .iter()
            .any(|prev| prev.eq_ignore_ascii_case(host))
        {
            return Err(VmmError::invalid_input(
                "services.hosts",
                format!(
                    "service '{}' specifies duplicate host alias '{}'",
                    svc.id, host
                ),
            ));
        }
    }
    let effective = effective_service_hosts(manifest, svc);
    if effective.len() > MAX_CONTAINER_HOSTS {
        return Err(VmmError::invalid_input(
            "services.hosts",
            format!(
                "service '{}' effective host aliases ({}) exceed maximum of {MAX_CONTAINER_HOSTS}",
                svc.id,
                effective.len()
            ),
        ));
    }
    // Reject explicit `/etc` or `/etc/hosts` mount conflicts up front; automatic sibling-host
    // conflicts are checked after negotiating `CAP_CONTAINER_CONFIG` so manifests without
    // explicit aliases stay compatible with legacy agents that never synthesize `/etc/hosts`.
    validate_service_hosts_mount_conflict(svc, &svc.hosts)?;
    Ok(())
}

fn start_stack_container(
    session: &mut Session<'_>,
    manifest: &StackManifest,
    svc: &StackServiceSpec,
    context: &'static str,
) -> Result<(StackServiceState, Option<u64>), VmmError> {
    let spec = ContainerStartSpec {
        id: svc.id.clone(),
        erofs_devices: svc.erofs_devices.clone(),
        argv: svc.argv.clone(),
        env: svc.env.clone(),
        workdir: svc.workdir.clone(),
        memory_max_mib: svc.memory_max_mib.unwrap_or(0),
    };
    let persisted_stop_signal = svc
        .stop_signal
        .as_deref()
        .map(|_| {
            svc.resolved_stop_signal()
                .map(|sig| sig.as_oci_name().to_owned())
        })
        .transpose()?;
    let has_explicit_config = svc.user.is_some() || !svc.hosts.is_empty();
    let config_caps = CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_CONFIG;
    if has_explicit_config || session.has_capability(config_caps) {
        let mut required = config_caps;
        if svc.init {
            required |= CAP_CONTAINER_INIT;
        }
        if !svc.mounts.is_empty() {
            required |= CAP_CONTAINER_MOUNTS;
        }
        if !session.has_capability(required) {
            return Err(VmmError::MissingCapability {
                required,
                negotiated: session.capabilities,
            });
        }
        let wire_mounts: Vec<ContainerBindMount> = svc
            .mounts
            .iter()
            .map(|m| ContainerBindMount {
                source: m.source.clone(),
                target: m.target.clone(),
                readonly: m.readonly,
            })
            .collect();
        let hosts = effective_service_hosts(manifest, svc);
        validate_service_hosts_mount_conflict(svc, &hosts)?;
        let started = session
            .container_start_v2(spec, svc.init, wire_mounts, svc.user.clone(), hosts)
            .map_err(|source| VmmError::Protocol { context, source })?;
        return Ok((
            StackServiceState {
                id: started.id,
                pid: started.pid,
                erofs_mount_us: started.erofs_mount_us,
                overlay_mount_us: started.overlay_mount_us,
                start_us: started.start_us,
                health_checked: false,
                completed_init: false,
                stop_signal: persisted_stop_signal,
            },
            Some(started.generation),
        ));
    }
    if !svc.mounts.is_empty() {
        let mut required = CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_MOUNTS;
        if svc.init {
            required |= CAP_CONTAINER_INIT;
        }
        if !session.has_capability(required) {
            return Err(VmmError::MissingCapability {
                required,
                negotiated: session.capabilities,
            });
        }
        let wire_mounts: Vec<ContainerBindMount> = svc
            .mounts
            .iter()
            .map(|m| ContainerBindMount {
                source: m.source.clone(),
                target: m.target.clone(),
                readonly: m.readonly,
            })
            .collect();
        let started = session
            .container_start_with_mounts(spec, svc.init, wire_mounts)
            .map_err(|source| VmmError::Protocol { context, source })?;
        return Ok((
            StackServiceState {
                id: started.id,
                pid: started.pid,
                erofs_mount_us: started.erofs_mount_us,
                overlay_mount_us: started.overlay_mount_us,
                start_us: started.start_us,
                health_checked: false,
                completed_init: false,
                stop_signal: persisted_stop_signal,
            },
            Some(started.generation),
        ));
    }
    if svc.init {
        let required_init = CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_INIT;
        if !session.has_capability(required_init) {
            return Err(VmmError::MissingCapability {
                required: required_init,
                negotiated: session.capabilities,
            });
        }
        let started = session
            .container_start_init(spec, true)
            .map_err(|source| VmmError::Protocol { context, source })?;
        return Ok((
            StackServiceState {
                id: started.id,
                pid: started.pid,
                erofs_mount_us: started.erofs_mount_us,
                overlay_mount_us: started.overlay_mount_us,
                start_us: started.start_us,
                health_checked: false,
                completed_init: false,
                stop_signal: persisted_stop_signal,
            },
            Some(started.generation),
        ));
    }
    let needs_generation = (svc.wait_for_exit
        && session.has_capability(CAP_CONTAINER | CAP_CONTAINER_WAIT))
        || (svc.health_exec_argv.is_some()
            && (session
                .has_capability(CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_WAIT_READY)
                || (svc.health_timing.is_some()
                    && session.has_capability(
                        CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING,
                    ))));
    if needs_generation {
        let started = session
            .container_start_gen(spec)
            .map_err(|source| VmmError::Protocol { context, source })?;
        Ok((
            StackServiceState {
                id: started.id,
                pid: started.pid,
                erofs_mount_us: started.erofs_mount_us,
                overlay_mount_us: started.overlay_mount_us,
                start_us: started.start_us,
                health_checked: false,
                completed_init: false,
                stop_signal: persisted_stop_signal,
            },
            Some(started.generation),
        ))
    } else {
        let started = session
            .container_start(spec)
            .map_err(|source| VmmError::Protocol { context, source })?;
        Ok((
            StackServiceState {
                id: started.id,
                pid: started.pid,
                erofs_mount_us: started.erofs_mount_us,
                overlay_mount_us: started.overlay_mount_us,
                start_us: started.start_us,
                health_checked: false,
                completed_init: false,
                stop_signal: persisted_stop_signal,
            },
            None,
        ))
    }
}

/// Run configured readiness verification for a started stack service against a shared deadline.
/// Returns `Ok(true)` when at least one readiness check executed and passed.
fn verify_service_readiness(
    session: &mut Session<'_>,
    svc: &StackServiceSpec,
    generation: Option<u64>,
    container_started_at: Instant,
    forwards: &[BoundForward],
    deadline: Instant,
    interrupted: Option<&AtomicBool>,
) -> Result<bool, VmmError> {
    let mut checked = false;
    if svc.wait_for_exit {
        wait_for_container_exit_while(session, &svc.id, generation, deadline, interrupted)?;
        return Ok(true);
    }
    let resolved_timing = svc.resolved_health_timing()?;
    if let Some(ref exec_argv) = svc.health_exec_argv {
        wait_for_exec_health_while(
            session,
            &svc.id,
            generation,
            exec_argv,
            &svc.env,
            &svc.workdir,
            resolved_timing,
            container_started_at,
            deadline,
            interrupted,
        )?;
        checked = true;
    }
    if let Some(health_path) = &svc.health_http_path {
        let bound = forwards
            .iter()
            .find(|f| f.service_id == svc.id)
            .ok_or_else(|| {
                VmmError::invalid_input(
                    "services.health_http_path",
                    format!(
                        "service '{}' has no bound host port for its health probe",
                        svc.id
                    ),
                )
            })?;
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| {
                VmmError::supervisor(
                    "stack_health_probe",
                    format!(
                        "HTTP health probe http://127.0.0.1:{} timed out before start",
                        bound.host_port
                    ),
                )
            })?;
        // The agent closes idle control connections after ten seconds. Keep
        // this session usable when a service's readiness takes longer.
        let mut last_keepalive = Instant::now();
        wait_for_http_health_while(
            bound.host_port,
            health_path,
            remaining,
            resolved_timing,
            container_started_at,
            interrupted,
            || {
                if last_keepalive.elapsed() >= Duration::from_secs(1)
                    && let Some(ka_rem) = deadline
                        .checked_duration_since(Instant::now())
                        .filter(|&d| d >= MIN_KEEPALIVE_BUDGET)
                {
                    session.set_timeout(ka_rem.min(Duration::from_secs(2)));
                    session
                        .execute(&hack_vm_protocol::Request::Facts {})
                        .map_err(|source| VmmError::Protocol {
                            context: "keeping stack bootstrap session alive",
                            source,
                        })?;
                    last_keepalive = Instant::now();
                }
                Ok(())
            },
        )?;
        checked = true;
    }
    Ok(checked)
}

/// Maximum concurrent per-service agent sessions opened by the event-driven DAG
/// scheduler (`hack-vm-agent` caps total simultaneous peers at `MAX_PEERS = 16`, so
/// capping DAG fan-out at 8 preserves >= 7 slots for the primary session and `ps`/`logs`).
const MAX_DAG_CONCURRENCY: usize = 8;

#[cfg(test)]
std::thread_local! {
    static TEST_DAG_SPAWN_FAIL_AT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    static TEST_DAG_SPAWN_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn spawn_dag_worker<'scope, 'env, F>(
    scope: &'scope thread::Scope<'scope, 'env>,
    name: String,
    f: F,
) -> io::Result<thread::ScopedJoinHandle<'scope, ()>>
where
    F: FnOnce() + Send + 'scope,
{
    #[cfg(test)]
    {
        let idx = TEST_DAG_SPAWN_COUNT.with(|c| {
            let n = c.get();
            c.set(n.saturating_add(1));
            n
        });
        if TEST_DAG_SPAWN_FAIL_AT.with(|f| f.get()) == Some(idx) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("injected OS thread spawn refusal at worker {idx}"),
            ));
        }
    }
    thread::Builder::new().name(name).spawn_scoped(scope, f)
}

// The agent waits ten seconds for the next frame. Start this shorter window
// at checkout, so time spent in host-side readiness probes counts as well.
const DAG_REUSE_WINDOW: Duration = Duration::from_secs(4);
/// Minimum remaining budget required before issuing a primary-session keepalive `Facts` RPC,
/// preventing an arbitrarily short timeout from retiring the primary session right near expiry.
const MIN_KEEPALIVE_BUDGET: Duration = Duration::from_millis(250);

/// Verified connections belong to one bootstrap or restart, including both
/// restart phases. Each active worker owns its session exclusively. The limit
/// on in-flight workers bounds the number of open peers, including idle ones:
/// a new connection is made only after the last idle one has been taken.
struct DagPeers<'a> {
    sock: &'a Path,
    idle: std::sync::Mutex<Vec<(Instant, Session<'static>)>>,
}

impl<'a> DagPeers<'a> {
    fn new(sock: &'a Path) -> Self {
        Self {
            sock,
            idle: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn take(&self) -> Option<Session<'static>> {
        loop {
            // Never hold the lock across socket operations or a worker callback.
            let (expires, peer) = self.idle.lock().ok()?.pop()?;
            if Instant::now() < expires && peer.is_idle() {
                return Some(peer);
            }
        }
    }

    // Only a completed operation may return its peer. A lost reply or a
    // panic drops the connection and propagates through the worker as usual.
    fn recycle(&self, expires: Instant, peer: Session<'static>) {
        if let Ok(mut idle) = self.idle.lock() {
            idle.push((expires, peer));
        }
    }
}

/// Verify that a parallel peer agent session belongs to the exact same guest VM boot
/// and agent incarnation as the primary session before issuing container mutations.
fn verify_peer_session_identity(
    peer: &Session<'_>,
    expected_boot: &str,
    expected_incarnation: &str,
    stage: &'static str,
    svc_id: &str,
) -> Result<(), VmmError> {
    if peer.boot != expected_boot || peer.incarnation != expected_incarnation {
        return Err(VmmError::supervisor(
            stage,
            format!(
                "guest agent identity changed while handling service '{svc_id}' (expected boot={expected_boot} incarnation={expected_incarnation}, observed boot={} incarnation={})",
                peer.boot, peer.incarnation
            ),
        ));
    }
    Ok(())
}

/// RAII completion guard ensuring every spawned DAG worker sends an explicit outcome
/// even if the worker panics/unwinds before reaching its normal send path.
struct DagWorkerGuard<T, F: FnOnce() -> T> {
    pos: usize,
    tx: Option<mpsc::Sender<(usize, T)>>,
    on_unwind: Option<F>,
}

impl<T, F: FnOnce() -> T> DagWorkerGuard<T, F> {
    fn new(pos: usize, tx: mpsc::Sender<(usize, T)>, on_unwind: F) -> Self {
        Self {
            pos,
            tx: Some(tx),
            on_unwind: Some(on_unwind),
        }
    }

    fn send(mut self, value: T) {
        self.on_unwind = None;
        if let Some(tx) = self.tx.take() {
            let _ = tx.send((self.pos, value));
        }
    }
}

impl<T, F: FnOnce() -> T> Drop for DagWorkerGuard<T, F> {
    fn drop(&mut self) {
        if let (Some(tx), Some(make_err)) = (self.tx.take(), self.on_unwind.take()) {
            let _ = tx.send((self.pos, make_err()));
        }
    }
}

/// Structured outcome summary from service teardown in `stack_down_locked`.
#[derive(Debug, Default)]
struct DownOutcome {
    containers_stopped: Vec<String>,
    kill_timeouts: Vec<StackKillTimeout>,
    spawn_fallbacks: usize,
    identity_mismatch: bool,
    timed_out: bool,
}

#[derive(Clone, Copy)]
struct StopReceipt {
    kill_timeout_ms: Option<u64>,
}

impl StopReceipt {
    fn reported(wait: Option<u64>, grace_ms: u32, budget: Duration) -> Self {
        // An invalid advisory does not invalidate a confirmed stop.
        let kill_timeout_ms = wait.filter(|&wait_ms| {
            grace_ms != 0
                && wait_ms >= u64::from(grace_ms)
                && Duration::from_millis(wait_ms) <= budget
        });
        Self { kill_timeout_ms }
    }
}

impl DownOutcome {
    fn record(&mut self, id: &str, receipt: StopReceipt) {
        self.containers_stopped.push(id.to_owned());
        if let Some(wait_ms) = receipt.kill_timeout_ms
            && validate_service_id(id).is_ok()
        {
            self.kill_timeouts.push(StackKillTimeout {
                service: id.to_owned(),
                wait_ms,
            });
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DownPurpose {
    Project,
    Recovery,
}

/// Start one service container, activate its declared TCP forwards when requested, and
/// verify its configured readiness probes against `deadline`.
#[allow(clippy::too_many_arguments)]
fn start_and_verify_one_service(
    session: &mut Session<'_>,
    manifest: &StackManifest,
    svc: &StackServiceSpec,
    forwards: &[BoundForward],
    start_forwards: bool,
    stage: &'static str,
    start_context: &'static str,
    deadline: Instant,
    cancel_flag: Option<&AtomicBool>,
    cancel_readiness: Option<&AtomicBool>,
) -> Result<StackServiceState, VmmError> {
    if cancel_flag.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        return Err(VmmError::supervisor(
            stage,
            format!("cancelled before starting service '{}'", svc.id),
        ));
    }
    let remaining = remaining_budget(
        deadline,
        stage,
        &format!("{stage} timed out before starting service '{}'", svc.id),
    )?;
    session.set_timeout(remaining);
    let (mut service_state, generation) =
        start_stack_container(session, manifest, svc, start_context)?;
    let container_started_at = Instant::now();

    if start_forwards {
        for fwd in forwards.iter().filter(|f| f.service_id == svc.id) {
            if cancel_flag.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                // A writer that has already started can finish its in-guest
                // probe without opening another TCP forward during rollback.
                if cancel_readiness.is_some_and(|flag| !flag.load(Ordering::SeqCst)) {
                    break;
                }
                return Err(VmmError::supervisor(
                    stage,
                    format!(
                        "cancelled before starting TCP forward for service '{}'",
                        svc.id
                    ),
                ));
            }
            let fwd_rem = remaining_budget(
                deadline,
                stage,
                &format!(
                    "{stage} timed out before starting TCP forward for service '{}'",
                    svc.id
                ),
            )?;
            session.set_timeout(fwd_rem);
            let res = session
                .tcp_forward_start(fwd.vsock_port, fwd.guest_port)
                .map_err(|source| VmmError::Protocol {
                    context: "starting stack TCP port forward",
                    source,
                })?;
            if !res.active {
                return Err(VmmError::supervisor(
                    "stack_tcp_forward",
                    format!(
                        "guest reported inactive TCP forward for service '{}' (vsock={}, guest={})",
                        svc.id, fwd.vsock_port, fwd.guest_port
                    ),
                ));
            }
        }
    }

    service_state.health_checked = verify_service_readiness(
        session,
        svc,
        generation,
        container_started_at,
        forwards,
        deadline,
        cancel_readiness,
    )?;
    service_state.completed_init = svc.wait_for_exit;
    Ok(service_state)
}

/// Build per-node forward (`dependents`, `remaining_deps`) and reverse (`dependencies`,
/// `remaining_dependents`) adjacency tables over `target_indices`.
struct ServiceDag {
    remaining_deps: Vec<usize>,
    dependents: Vec<Vec<usize>>,
    remaining_dependents: Vec<usize>,
    dependencies: Vec<Vec<usize>>,
}

impl ServiceDag {
    fn build(manifest: &StackManifest, target_indices: &[usize]) -> Self {
        let n = target_indices.len();
        let id_to_pos: HashMap<&str, usize> = target_indices
            .iter()
            .enumerate()
            .map(|(pos, &idx)| (manifest.services[idx].id.as_str(), pos))
            .collect();
        let mut remaining_deps = vec![0usize; n];
        let mut dependents = vec![Vec::new(); n];
        let mut remaining_dependents = vec![0usize; n];
        let mut dependencies = vec![Vec::new(); n];

        for (pos, &idx) in target_indices.iter().enumerate() {
            let mut seen = BTreeSet::new();
            for dep_id in &manifest.services[idx].depends_on {
                if let Some(&dep_pos) = id_to_pos.get(dep_id.as_str())
                    && seen.insert(dep_pos)
                {
                    remaining_deps[pos] += 1;
                    dependents[dep_pos].push(pos);
                    remaining_dependents[dep_pos] += 1;
                    dependencies[pos].push(dep_pos);
                }
            }
        }

        Self {
            remaining_deps,
            dependents,
            remaining_dependents,
            dependencies,
        }
    }
}

/// Targets are in validated topological order, with any skipped init services removed.
/// Every adjacent pair needs a direct edge to force a single order in both directions.
/// A missing edge leaves those neighbors free to overlap in the selected graph.
fn targets_form_chain(services: &[StackServiceSpec], targets: &[usize]) -> bool {
    targets
        .windows(2)
        .all(|pair| services[pair[1]].depends_on.contains(&services[pair[0]].id))
}

/// Start and verify readiness for `target_indices` using an event-driven DAG scheduler.
///
/// When a peer socket is available and selected services can overlap, each starts
/// on a bounded parallel agent session (`MAX_DAG_CONCURRENCY = 8`) the exact instant its
/// own dependencies pass readiness, eliminating artificial wave barriers between unrelated
/// branches (for example `migrate` starting as soon as `db` is healthy while `build-api`
/// finishes, or `web` starting as soon as `api` is healthy while `worker` starts).
///
/// Dependency chains and callers without a peer socket run directly on
/// `session`. Completed services are always appended to `out` in deterministic topological
/// order, including on partial failure.
#[allow(clippy::too_many_arguments)]
fn run_dag_start(
    session: &mut Session<'_>,
    peers: Option<&DagPeers<'_>>,
    manifest: &StackManifest,
    target_indices: &[usize],
    forwards: &[BoundForward],
    start_forwards: bool,
    stage: &'static str,
    start_context: &'static str,
    deadline: Instant,
    interrupted: Option<&AtomicBool>,
    out: &mut Vec<StackServiceState>,
) -> Result<(), VmmError> {
    if target_indices.is_empty() {
        return Ok(());
    }
    let Some(peers) = peers.filter(|_| target_indices.len() > 1) else {
        // Single-session fallback (mock-socket callers and single-service targets):
        // start all independent services in each wave before waiting on that wave's
        // readiness probes so sibling services initialize concurrently inside the guest.
        let mut dag = ServiceDag::build(manifest, target_indices);
        let mut ready: Vec<usize> = (0..target_indices.len())
            .filter(|&pos| dag.remaining_deps[pos] == 0)
            .collect();
        while !ready.is_empty() {
            let mut started_wave = Vec::with_capacity(ready.len());
            for &pos in &ready {
                if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                    return Err(VmmError::supervisor(
                        stage,
                        format!("interrupted during {stage}"),
                    ));
                }
                let svc = &manifest.services[target_indices[pos]];
                let remaining = remaining_budget(
                    deadline,
                    stage,
                    &format!("{stage} timed out before starting service '{}'", svc.id),
                )?;
                session.set_timeout(remaining);
                let (service_state, generation) =
                    start_stack_container(session, manifest, svc, start_context)?;
                let container_started_at = Instant::now();
                if start_forwards {
                    for fwd in forwards.iter().filter(|f| f.service_id == svc.id) {
                        let fwd_rem = remaining_budget(
                            deadline,
                            stage,
                            &format!(
                                "{stage} timed out before starting TCP forward for service '{}'",
                                svc.id
                            ),
                        )?;
                        session.set_timeout(fwd_rem);
                        let res = session
                            .tcp_forward_start(fwd.vsock_port, fwd.guest_port)
                            .map_err(|source| VmmError::Protocol {
                                context: "starting stack TCP port forward",
                                source,
                            })?;
                        if !res.active {
                            return Err(VmmError::supervisor(
                                "stack_tcp_forward",
                                format!(
                                    "guest reported inactive TCP forward for service '{}' (vsock={}, guest={})",
                                    svc.id, fwd.vsock_port, fwd.guest_port
                                ),
                            ));
                        }
                    }
                }
                started_wave.push((pos, service_state, generation, container_started_at));
            }
            let mut next_ready = Vec::new();
            for (pos, mut st, generation, container_started_at) in started_wave {
                let svc = &manifest.services[target_indices[pos]];
                st.health_checked = verify_service_readiness(
                    session,
                    svc,
                    generation,
                    container_started_at,
                    forwards,
                    deadline,
                    interrupted,
                )?;
                st.completed_init = svc.wait_for_exit;
                out.push(st);
                for &child in &dag.dependents[pos] {
                    dag.remaining_deps[child] -= 1;
                    if dag.remaining_deps[child] == 0 {
                        next_ready.push(child);
                    }
                }
            }
            next_ready.sort_unstable();
            ready = next_ready;
        }
        return Ok(());
    };

    // A chain can only have one ready service. Keep the negotiated session and
    // the same start, forward and readiness checks as the parallel workers.
    if targets_form_chain(&manifest.services, target_indices) {
        for &idx in target_indices {
            out.push(start_and_verify_one_service(
                session,
                manifest,
                &manifest.services[idx],
                forwards,
                start_forwards,
                stage,
                start_context,
                deadline,
                interrupted,
                interrupted,
            )?);
        }
        // The worker loop observes cancellation and expiry after its final reply too.
        if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return Err(VmmError::supervisor(
                stage,
                format!("interrupted during {stage}"),
            ));
        }
        if Instant::now() >= deadline {
            return Err(VmmError::supervisor(
                stage,
                format!("{stage} timed out while starting services"),
            ));
        }
        return Ok(());
    }

    let n = target_indices.len();
    let mut dag = ServiceDag::build(manifest, target_indices);
    let mut ready_queue: VecDeque<usize> =
        (0..n).filter(|&pos| dag.remaining_deps[pos] == 0).collect();
    let mut completed: Vec<Option<StackServiceState>> = vec![None; n];
    let mut completion_seen = vec![false; n];
    let cancel_flag = AtomicBool::new(false);
    let mut rollback = startup_rollback::Drain::default();
    let cancel_probes = AtomicBool::new(false);
    let mut first_err: Option<VmmError> = None;
    let expected_boot = session.boot.clone();
    let expected_incarnation = session.incarnation.clone();

    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel::<(usize, Result<StackServiceState, VmmError>)>();
        let mut active_handles: Vec<(usize, thread::ScopedJoinHandle<'_, ()>)> =
            Vec::with_capacity(n);
        let mut in_flight = 0usize;
        let mut last_keepalive = Instant::now();

        loop {
            let interrupted_now = interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst));
            if interrupted_now && !cancel_flag.swap(true, Ordering::SeqCst) && first_err.is_none() {
                first_err = Some(VmmError::supervisor(
                    stage,
                    format!("interrupted during {stage}"),
                ));
            }
            let now = Instant::now();
            if now >= deadline && !cancel_flag.swap(true, Ordering::SeqCst) && first_err.is_none() {
                first_err = Some(VmmError::supervisor(
                    stage,
                    format!("{stage} timed out while starting services"),
                ));
            }
            let keepalive_until = if cancel_flag.load(Ordering::SeqCst) {
                let until = rollback.limit(now, deadline);
                if interrupted_now
                    || now >= until
                    || !start_forwards
                    || !active_handles.iter().any(|&(pos, _)| {
                        !completion_seen[pos]
                            && startup_rollback::initializing(
                                &manifest.services[target_indices[pos]],
                            )
                    })
                {
                    cancel_probes.store(true, Ordering::SeqCst);
                }
                until
            } else {
                deadline
            };

            while !cancel_flag.load(Ordering::SeqCst)
                && in_flight < MAX_DAG_CONCURRENCY
                && let Some(pos) = ready_queue.pop_front()
            {
                let svc = &manifest.services[target_indices[pos]];
                let tx_worker = tx.clone();
                let cancel_ref = &cancel_flag;
                // Only cold bootstrap owns the VM it will discard on failure.
                // Restart reuses a live guest and retains immediate cancellation.
                let readiness_cancel = if start_forwards && startup_rollback::initializing(svc) {
                    &cancel_probes
                } else {
                    cancel_ref
                };
                let boot_ref = expected_boot.as_str();
                let inc_ref = expected_incarnation.as_str();
                match spawn_dag_worker(scope, format!("dag-start-{}", svc.id), move || {
                    let guard = DagWorkerGuard::new(pos, tx_worker, move || {
                        Err(VmmError::supervisor(
                            stage,
                            format!("DAG start worker panicked for service '{}'", svc.id),
                        ))
                    });
                    let outcome = (|| -> Result<StackServiceState, VmmError> {
                        if cancel_ref.load(Ordering::SeqCst) {
                            return Err(VmmError::supervisor(
                                stage,
                                format!("cancelled before starting service '{}'", svc.id),
                            ));
                        }
                        let reuse_until = Instant::now() + DAG_REUSE_WINDOW;
                        let mut peer_session = if let Some(peer) = peers.take() {
                            peer
                        } else {
                            let _ = remaining_budget(
                                deadline,
                                stage,
                                &format!(
                                    "{stage} timed out before connecting to start service '{}'",
                                    svc.id
                                ),
                            )?;
                            let stream =
                                connect_ready_agent_until(peers.sock, deadline, Some(cancel_ref))?;
                            if cancel_ref.load(Ordering::SeqCst) {
                                return Err(VmmError::supervisor(
                                    stage,
                                    format!("cancelled before starting service '{}'", svc.id),
                                ));
                            }
                            let hs_rem = remaining_budget(
                                deadline,
                                stage,
                                &format!(
                                    "{stage} timed out during agent handshake for service '{}'",
                                    svc.id
                                ),
                            )?;
                            Session::ready_owned(stream, hs_rem).map_err(|source| {
                                VmmError::Protocol {
                                    context: "connecting to stack agent for service start",
                                    source,
                                }
                            })?
                        };
                        verify_peer_session_identity(
                            &peer_session,
                            boot_ref,
                            inc_ref,
                            stage,
                            &svc.id,
                        )?;
                        let state = start_and_verify_one_service(
                            &mut peer_session,
                            manifest,
                            svc,
                            forwards,
                            start_forwards,
                            stage,
                            start_context,
                            deadline,
                            Some(cancel_ref),
                            Some(readiness_cancel),
                        )?;
                        peers.recycle(reuse_until, peer_session);
                        Ok(state)
                    })();
                    guard.send(outcome);
                }) {
                    Ok(handle) => {
                        in_flight += 1;
                        active_handles.push((pos, handle));
                    }
                    Err(source) => {
                        cancel_flag.store(true, Ordering::SeqCst);
                        if first_err.is_none() {
                            first_err = Some(VmmError::Io {
                                context: "spawning DAG service start worker thread",
                                source,
                            });
                        }
                        break;
                    }
                }
            }

            if in_flight == 0 {
                break;
            }

            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok((pos, Ok(st))) => {
                    if !completion_seen[pos] {
                        completion_seen[pos] = true;
                        in_flight = in_flight.saturating_sub(1);
                    }
                    completed[pos] = Some(st);
                    if !cancel_flag.load(Ordering::SeqCst) {
                        for &child in &dag.dependents[pos] {
                            dag.remaining_deps[child] -= 1;
                            if dag.remaining_deps[child] == 0 {
                                ready_queue.push_back(child);
                            }
                        }
                    }
                }
                Ok((pos, Err(err))) => {
                    if !completion_seen[pos] {
                        completion_seen[pos] = true;
                        in_flight = in_flight.saturating_sub(1);
                    }
                    cancel_flag.store(true, Ordering::SeqCst);
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    // Reap any finished workers so a worker that exited without sending
                    // can never leave `in_flight > 0` past timeout.
                    let mut idx = 0;
                    while idx < active_handles.len() {
                        if active_handles[idx].1.is_finished() {
                            let (pos, handle) = active_handles.swap_remove(idx);
                            let panicked = handle.join().is_err();
                            while let Ok((rpos, res)) = rx.try_recv() {
                                if !completion_seen[rpos] {
                                    completion_seen[rpos] = true;
                                    in_flight = in_flight.saturating_sub(1);
                                }
                                match res {
                                    Ok(st) => {
                                        completed[rpos] = Some(st);
                                        if !cancel_flag.load(Ordering::SeqCst) {
                                            for &child in &dag.dependents[rpos] {
                                                dag.remaining_deps[child] -= 1;
                                                if dag.remaining_deps[child] == 0 {
                                                    ready_queue.push_back(child);
                                                }
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        cancel_flag.store(true, Ordering::SeqCst);
                                        if first_err.is_none() {
                                            first_err = Some(err);
                                        }
                                    }
                                }
                            }
                            if !completion_seen[pos] {
                                completion_seen[pos] = true;
                                in_flight = in_flight.saturating_sub(1);
                                cancel_flag.store(true, Ordering::SeqCst);
                                if first_err.is_none() {
                                    let svc_id = &manifest.services[target_indices[pos]].id;
                                    first_err = Some(VmmError::supervisor(
                                        stage,
                                        if panicked {
                                            format!(
                                                "DAG start worker panicked for service '{svc_id}'"
                                            )
                                        } else {
                                            format!(
                                                "DAG start worker exited without completion for service '{svc_id}'"
                                            )
                                        },
                                    ));
                                }
                            }
                        } else {
                            idx += 1;
                        }
                    }

                    if !cancel_probes.load(Ordering::SeqCst)
                        && session.is_idle()
                        && last_keepalive.elapsed() >= Duration::from_secs(1)
                        && let Some(rem) = keepalive_until.checked_duration_since(Instant::now())
                        && rem >= MIN_KEEPALIVE_BUDGET
                    {
                        session.set_timeout(rem.min(Duration::from_secs(2)));
                        let _ = session.execute(&hack_vm_protocol::Request::Facts {});
                        last_keepalive = Instant::now();
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }

        drop(tx);
        for (pos, handle) in active_handles {
            if handle.join().is_err() && first_err.is_none() {
                let svc_id = &manifest.services[target_indices[pos]].id;
                first_err = Some(VmmError::supervisor(
                    stage,
                    format!("DAG start worker panicked for service '{svc_id}'"),
                ));
            }
        }
        while let Ok((rpos, res)) = rx.try_recv() {
            if !completion_seen[rpos] {
                completion_seen[rpos] = true;
            }
            match res {
                Ok(st) => completed[rpos] = Some(st),
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }
    });

    for slot in completed.into_iter().flatten() {
        out.push(slot);
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(())
}

/// Stop `target_indices` in reverse dependency order (keeping writable state for in-place
/// restart) using an event-driven reverse-DAG scheduler.
///
/// Each service begins stopping the instant all of its own dependents have stopped, without
/// waiting for unrelated slow leaf services. Fails closed on the first error while recording
/// every actually stopped service ID into `stopped_ids` so partial state is persisted cleanly.
fn run_dag_stop_keep_state(
    session: &mut Session<'_>,
    peers: Option<&DagPeers<'_>>,
    manifest: &StackManifest,
    target_indices: &[usize],
    deadline: Instant,
    interrupted: Option<&AtomicBool>,
    stopped_ids: &mut Vec<String>,
) -> Result<(), VmmError> {
    if target_indices.is_empty() {
        return Ok(());
    }
    let mut target_signals = Vec::with_capacity(target_indices.len());
    for &idx in target_indices {
        target_signals.push(manifest.services[idx].resolved_stop_signal()?);
    }
    if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        return Err(VmmError::supervisor(
            "stack_restart",
            "interrupted while stopping stack services for restart",
        ));
    }
    let Some(peers) = peers.filter(|_| !targets_form_chain(&manifest.services, target_indices))
    else {
        for (pos, &idx) in target_indices.iter().enumerate().rev() {
            if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                return Err(VmmError::supervisor(
                    "stack_restart",
                    "interrupted while stopping stack services for restart",
                ));
            }
            let service = &manifest.services[idx];
            stop_if_present(session, service, target_signals[pos], deadline)?;
            stopped_ids.push(service.id.clone());
        }
        if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return Err(VmmError::supervisor(
                "stack_restart",
                "interrupted while stopping stack services for restart",
            ));
        }
        return Ok(());
    };

    let n = target_indices.len();
    let mut dag = ServiceDag::build(manifest, target_indices);
    let mut ready_queue: VecDeque<usize> = (0..n)
        .rev()
        .filter(|&pos| dag.remaining_dependents[pos] == 0)
        .collect();
    let mut stopped_flags = vec![false; n];
    let mut completion_seen = vec![false; n];
    let cancel_flag = AtomicBool::new(false);
    let mut first_err: Option<VmmError> = None;
    let expected_boot = session.boot.clone();
    let expected_incarnation = session.incarnation.clone();

    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel::<(usize, Result<(), VmmError>)>();
        let mut active_handles: Vec<(usize, thread::ScopedJoinHandle<'_, ()>)> =
            Vec::with_capacity(n);
        let mut in_flight = 0usize;
        let mut last_keepalive = Instant::now();

        loop {
            if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst))
                && !cancel_flag.swap(true, Ordering::SeqCst)
                && first_err.is_none()
            {
                first_err = Some(VmmError::supervisor(
                    "stack_restart",
                    "interrupted while stopping stack services for restart",
                ));
            }
            if Instant::now() >= deadline
                && !cancel_flag.swap(true, Ordering::SeqCst)
                && first_err.is_none()
            {
                first_err = Some(VmmError::supervisor(
                    "stack_restart",
                    "restart timed out while stopping stack services",
                ));
            }

            while !cancel_flag.load(Ordering::SeqCst)
                && in_flight < MAX_DAG_CONCURRENCY
                && let Some(pos) = ready_queue.pop_front()
            {
                let service = &manifest.services[target_indices[pos]];
                let id = service.id.as_str();
                let stop_signal = target_signals[pos];
                let tx_worker = tx.clone();
                let cancel_ref = &cancel_flag;
                let boot_ref = expected_boot.as_str();
                let inc_ref = expected_incarnation.as_str();
                match spawn_dag_worker(scope, format!("dag-stop-{id}"), move || {
                    let guard = DagWorkerGuard::new(pos, tx_worker, move || {
                        Err(VmmError::supervisor(
                            "stack_restart",
                            format!("DAG stop worker panicked for service '{id}'"),
                        ))
                    });
                    let outcome = (|| -> Result<(), VmmError> {
                        if cancel_ref.load(Ordering::SeqCst) {
                            return Err(VmmError::supervisor(
                                "stack_restart",
                                format!("cancelled before stopping service '{id}'"),
                            ));
                        }
                        let reuse_until = Instant::now() + DAG_REUSE_WINDOW;
                        let mut peer_session = if let Some(peer) = peers.take() {
                            peer
                        } else {
                            let _ = remaining_budget(
                                deadline,
                                "stack_restart",
                                &format!("restart timed out before stopping service '{id}'"),
                            )?;
                            let stream =
                                connect_ready_agent_until(peers.sock, deadline, Some(cancel_ref))?;
                            if cancel_ref.load(Ordering::SeqCst) {
                                return Err(VmmError::supervisor(
                                    "stack_restart",
                                    format!("cancelled before stopping service '{id}'"),
                                ));
                            }
                            let hs_rem = remaining_budget(
                                deadline,
                                "stack_restart",
                                &format!("restart timed out connecting to stop service '{id}'"),
                            )?;
                            Session::ready_owned(stream, hs_rem).map_err(|source| {
                                VmmError::Protocol {
                                    context: "connecting to stack agent to stop service",
                                    source,
                                }
                            })?
                        };
                        verify_peer_session_identity(
                            &peer_session,
                            boot_ref,
                            inc_ref,
                            "stack_restart",
                            id,
                        )?;
                        if cancel_ref.load(Ordering::SeqCst) {
                            return Err(VmmError::supervisor(
                                "stack_restart",
                                format!("cancelled before stopping service '{id}'"),
                            ));
                        }
                        stop_if_present(&mut peer_session, service, stop_signal, deadline)?;
                        peers.recycle(reuse_until, peer_session);
                        Ok(())
                    })();
                    guard.send(outcome);
                }) {
                    Ok(handle) => {
                        in_flight += 1;
                        active_handles.push((pos, handle));
                    }
                    Err(source) => {
                        cancel_flag.store(true, Ordering::SeqCst);
                        if first_err.is_none() {
                            first_err = Some(VmmError::Io {
                                context: "spawning DAG service stop worker thread",
                                source,
                            });
                        }
                        break;
                    }
                }
            }

            if in_flight == 0 {
                break;
            }

            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok((pos, Ok(()))) => {
                    if !completion_seen[pos] {
                        completion_seen[pos] = true;
                        in_flight = in_flight.saturating_sub(1);
                    }
                    stopped_flags[pos] = true;
                    if !cancel_flag.load(Ordering::SeqCst) {
                        for &dep in &dag.dependencies[pos] {
                            dag.remaining_dependents[dep] -= 1;
                            if dag.remaining_dependents[dep] == 0 {
                                ready_queue.push_back(dep);
                            }
                        }
                    }
                }
                Ok((pos, Err(err))) => {
                    if !completion_seen[pos] {
                        completion_seen[pos] = true;
                        in_flight = in_flight.saturating_sub(1);
                    }
                    cancel_flag.store(true, Ordering::SeqCst);
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    let mut idx = 0;
                    while idx < active_handles.len() {
                        if active_handles[idx].1.is_finished() {
                            let (pos, handle) = active_handles.swap_remove(idx);
                            let panicked = handle.join().is_err();
                            while let Ok((rpos, res)) = rx.try_recv() {
                                if !completion_seen[rpos] {
                                    completion_seen[rpos] = true;
                                    in_flight = in_flight.saturating_sub(1);
                                }
                                match res {
                                    Ok(()) => {
                                        stopped_flags[rpos] = true;
                                        if !cancel_flag.load(Ordering::SeqCst) {
                                            for &dep in &dag.dependencies[rpos] {
                                                dag.remaining_dependents[dep] -= 1;
                                                if dag.remaining_dependents[dep] == 0 {
                                                    ready_queue.push_back(dep);
                                                }
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        cancel_flag.store(true, Ordering::SeqCst);
                                        if first_err.is_none() {
                                            first_err = Some(err);
                                        }
                                    }
                                }
                            }
                            if !completion_seen[pos] {
                                completion_seen[pos] = true;
                                in_flight = in_flight.saturating_sub(1);
                                cancel_flag.store(true, Ordering::SeqCst);
                                if first_err.is_none() {
                                    let svc_id = &manifest.services[target_indices[pos]].id;
                                    first_err = Some(VmmError::supervisor(
                                        "stack_restart",
                                        if panicked {
                                            format!(
                                                "DAG stop worker panicked for service '{svc_id}'"
                                            )
                                        } else {
                                            format!(
                                                "DAG stop worker exited without completion for service '{svc_id}'"
                                            )
                                        },
                                    ));
                                }
                            }
                        } else {
                            idx += 1;
                        }
                    }

                    if !cancel_flag.load(Ordering::SeqCst)
                        && session.is_idle()
                        && last_keepalive.elapsed() >= Duration::from_secs(1)
                        && let Some(rem) = deadline.checked_duration_since(Instant::now())
                        && rem >= MIN_KEEPALIVE_BUDGET
                    {
                        session.set_timeout(rem.min(Duration::from_secs(2)));
                        let _ = session.execute(&hack_vm_protocol::Request::Facts {});
                        last_keepalive = Instant::now();
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }

        drop(tx);
        for (pos, handle) in active_handles {
            if handle.join().is_err() && first_err.is_none() {
                let svc_id = &manifest.services[target_indices[pos]].id;
                first_err = Some(VmmError::supervisor(
                    "stack_restart",
                    format!("DAG stop worker panicked for service '{svc_id}'"),
                ));
            }
        }
        while let Ok((rpos, res)) = rx.try_recv() {
            if !completion_seen[rpos] {
                completion_seen[rpos] = true;
            }
            match res {
                Ok(()) => stopped_flags[rpos] = true,
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }
    });

    for pos in (0..n).rev() {
        if stopped_flags[pos] {
            stopped_ids.push(manifest.services[target_indices[pos]].id.clone());
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(())
}

/// Best-effort reverse-DAG graceful container stop for `stack_down_locked`.
///
/// Dependencies are still stopped even if a dependent already exited or errored,
/// preserving `stack_down`'s idempotent teardown guarantee while removing wave barriers.
/// Strict dependency chains run directly on `session` without opening extra peer connections.
/// If OS thread creation fails under pressure, falls back sequentially onto the existing
/// primary `session` after draining already-started workers; if a peer session reports a
/// different guest boot/incarnation, stops dispatching immediately so another VM is never
/// mutated.
#[allow(clippy::too_many_arguments)]
fn run_dag_stop_down(
    session: &mut Session<'_>,
    agent_sock: &Path,
    manifest: &StackManifest,
    target_indices: &[usize],
    stop_signals: &BTreeMap<String, ContainerStopSignal>,
    total_timeout: Duration,
    per_rpc_timeout: Duration,
    purpose: DownPurpose,
) -> DownOutcome {
    run_dag_stop_down_with_keepalive(
        session,
        agent_sock,
        manifest,
        target_indices,
        stop_signals,
        total_timeout,
        per_rpc_timeout,
        Duration::from_secs(1),
        purpose,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_dag_stop_down_with_keepalive(
    session: &mut Session<'_>,
    agent_sock: &Path,
    manifest: &StackManifest,
    target_indices: &[usize],
    stop_signals: &BTreeMap<String, ContainerStopSignal>,
    total_timeout: Duration,
    per_rpc_timeout: Duration,
    keepalive_interval: Duration,
    purpose: DownPurpose,
) -> DownOutcome {
    let n = target_indices.len();
    if n == 0 {
        return DownOutcome::default();
    }
    let resolve_sig = |idx: usize| -> ContainerStopSignal {
        let svc = &manifest.services[idx];
        stop_signals
            .get(svc.id.as_str())
            .copied()
            .or_else(|| svc.resolved_stop_signal().ok())
            .unwrap_or(ContainerStopSignal::Term)
    };
    let deadline = Instant::now() + total_timeout;
    let mut outcome = DownOutcome::default();

    if targets_form_chain(&manifest.services, target_indices) {
        for &idx in target_indices.iter().rev() {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                outcome.timed_out = true;
                break;
            };
            if rem.is_zero() {
                outcome.timed_out = true;
                break;
            }
            let step_timeout = rem.min(per_rpc_timeout);
            let id = manifest.services[idx].id.as_str();
            session.set_timeout(step_timeout);
            if let Some(receipt) = purpose.stop(
                session,
                id,
                resolve_sig(idx),
                manifest.services[idx].stop_grace(step_timeout),
                step_timeout,
            ) {
                outcome.record(id, receipt);
            }
        }
        return outcome;
    }

    let mut dag = ServiceDag::build(manifest, target_indices);
    let mut ready_queue: VecDeque<usize> = (0..n)
        .rev()
        .filter(|&pos| dag.remaining_dependents[pos] == 0)
        .collect();
    let mut receipts = vec![None; n];
    let mut completion_seen = vec![false; n];
    let expected_boot = session.boot.clone();
    let expected_incarnation = session.incarnation.clone();
    let cancel_connect = AtomicBool::new(false);
    let mut spawn_exhausted = false;

    #[derive(Clone, Copy)]
    enum DownStep {
        Stopped(StopReceipt),
        Failed,
        IdentityMismatch,
    }

    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel::<(usize, DownStep)>();
        let mut active_handles: Vec<(usize, thread::ScopedJoinHandle<'_, ()>)> =
            Vec::with_capacity(n);
        let mut in_flight = 0usize;
        let mut last_keepalive = Instant::now();
        let poll_slice = keepalive_interval.min(Duration::from_millis(50));

        loop {
            if Instant::now() >= deadline {
                outcome.timed_out = true;
                cancel_connect.store(true, Ordering::SeqCst);
            }

            while !outcome.identity_mismatch
                && !outcome.timed_out
                && !spawn_exhausted
                && in_flight < MAX_DAG_CONCURRENCY
                && let Some(pos) = ready_queue.pop_front()
            {
                let idx = target_indices[pos];
                let id = manifest.services[idx].id.as_str();
                let sig = resolve_sig(idx);
                let tx_worker = tx.clone();
                let boot_ref = expected_boot.as_str();
                let inc_ref = expected_incarnation.as_str();
                let cancel_ref = &cancel_connect;
                match spawn_dag_worker(scope, format!("dag-down-{id}"), move || {
                    let guard = DagWorkerGuard::new(pos, tx_worker, || DownStep::Failed);
                    let step = match deadline.checked_duration_since(Instant::now()) {
                        Some(rem) if !rem.is_zero() => {
                            let step_timeout = rem.min(per_rpc_timeout);
                            let step_deadline = Instant::now() + step_timeout;
                            match connect_ready_agent_until(
                                agent_sock,
                                step_deadline,
                                Some(cancel_ref),
                            ) {
                                Ok(s) => match step_deadline
                                    .checked_duration_since(Instant::now())
                                    .filter(|d| !d.is_zero())
                                {
                                    Some(hs_rem) => match Session::ready(&s, hs_rem) {
                                        Ok(mut ps) => {
                                            if ps.boot != boot_ref || ps.incarnation != inc_ref {
                                                DownStep::IdentityMismatch
                                            } else if let Some(rpc_rem) = step_deadline
                                                .checked_duration_since(Instant::now())
                                                .filter(|d| !d.is_zero())
                                            {
                                                ps.set_timeout(rpc_rem);
                                                purpose
                                                    .stop(
                                                        &mut ps,
                                                        id,
                                                        sig,
                                                        manifest.services[idx].stop_grace(rpc_rem),
                                                        rpc_rem,
                                                    )
                                                    .map_or(DownStep::Failed, DownStep::Stopped)
                                            } else {
                                                DownStep::Failed
                                            }
                                        }
                                        Err(_) => DownStep::Failed,
                                    },
                                    None => DownStep::Failed,
                                },
                                Err(_) => DownStep::Failed,
                            }
                        }
                        _ => DownStep::Failed,
                    };
                    guard.send(step);
                }) {
                    Ok(handle) => {
                        in_flight += 1;
                        active_handles.push((pos, handle));
                    }
                    Err(_) => {
                        spawn_exhausted = true;
                        outcome.spawn_fallbacks += 1;
                        ready_queue.push_front(pos);
                        break;
                    }
                }
            }

            if in_flight == 0 {
                break;
            }

            match rx.recv_timeout(poll_slice) {
                Ok((pos, step)) => {
                    if !completion_seen[pos] {
                        completion_seen[pos] = true;
                        in_flight = in_flight.saturating_sub(1);
                    }
                    match step {
                        DownStep::Stopped(receipt) => {
                            receipts[pos] = Some(receipt);
                            for &dep in &dag.dependencies[pos] {
                                dag.remaining_dependents[dep] -= 1;
                                if dag.remaining_dependents[dep] == 0 {
                                    ready_queue.push_back(dep);
                                }
                            }
                        }
                        DownStep::Failed => {
                            for &dep in &dag.dependencies[pos] {
                                dag.remaining_dependents[dep] -= 1;
                                if dag.remaining_dependents[dep] == 0 {
                                    ready_queue.push_back(dep);
                                }
                            }
                        }
                        DownStep::IdentityMismatch => {
                            outcome.identity_mismatch = true;
                            cancel_connect.store(true, Ordering::SeqCst);
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    let mut idx = 0;
                    while idx < active_handles.len() {
                        if active_handles[idx].1.is_finished() {
                            let (pos, handle) = active_handles.swap_remove(idx);
                            let _ = handle.join();
                            while let Ok((rpos, step)) = rx.try_recv() {
                                if !completion_seen[rpos] {
                                    completion_seen[rpos] = true;
                                    in_flight = in_flight.saturating_sub(1);
                                }
                                match step {
                                    DownStep::Stopped(receipt) => {
                                        receipts[rpos] = Some(receipt);
                                        for &dep in &dag.dependencies[rpos] {
                                            dag.remaining_dependents[dep] -= 1;
                                            if dag.remaining_dependents[dep] == 0 {
                                                ready_queue.push_back(dep);
                                            }
                                        }
                                    }
                                    DownStep::Failed => {
                                        for &dep in &dag.dependencies[rpos] {
                                            dag.remaining_dependents[dep] -= 1;
                                            if dag.remaining_dependents[dep] == 0 {
                                                ready_queue.push_back(dep);
                                            }
                                        }
                                    }
                                    DownStep::IdentityMismatch => {
                                        outcome.identity_mismatch = true;
                                        cancel_connect.store(true, Ordering::SeqCst);
                                    }
                                }
                            }
                            if !completion_seen[pos] {
                                completion_seen[pos] = true;
                                in_flight = in_flight.saturating_sub(1);
                                for &dep in &dag.dependencies[pos] {
                                    dag.remaining_dependents[dep] -= 1;
                                    if dag.remaining_dependents[dep] == 0 {
                                        ready_queue.push_back(dep);
                                    }
                                }
                            }
                        } else {
                            idx += 1;
                        }
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }

            // Keep the primary agent session alive across long parallel teardowns so the
            // guest agent's 10s idle read deadline never drops it before `tcp_forward_stop`
            // and `shutdown(true)` run after `run_dag_stop_down` returns. Skip keepalives
            // when remaining budget is below `MIN_KEEPALIVE_BUDGET` so an arbitrarily short
            // timeout cannot retire the primary session.
            if !outcome.identity_mismatch
                && !outcome.timed_out
                && session.is_idle()
                && last_keepalive.elapsed() >= keepalive_interval
                && let Some(rem) = deadline.checked_duration_since(Instant::now())
                && rem >= MIN_KEEPALIVE_BUDGET
            {
                session.set_timeout(rem.min(per_rpc_timeout).min(Duration::from_secs(2)));
                let _ = session.execute(&hack_vm_protocol::Request::Facts {});
                last_keepalive = Instant::now();
            }
        }

        drop(tx);
        for (_pos, handle) in active_handles {
            let _ = handle.join();
        }
        while let Ok((rpos, step)) = rx.try_recv() {
            if !completion_seen[rpos] {
                completion_seen[rpos] = true;
            }
            match step {
                DownStep::Stopped(receipt) => {
                    receipts[rpos] = Some(receipt);
                    for &dep in &dag.dependencies[rpos] {
                        dag.remaining_dependents[dep] -= 1;
                        if dag.remaining_dependents[dep] == 0 {
                            ready_queue.push_back(dep);
                        }
                    }
                }
                DownStep::Failed => {
                    for &dep in &dag.dependencies[rpos] {
                        dag.remaining_dependents[dep] -= 1;
                        if dag.remaining_dependents[dep] == 0 {
                            ready_queue.push_back(dep);
                        }
                    }
                }
                DownStep::IdentityMismatch => {
                    outcome.identity_mismatch = true;
                }
            }
        }
    });

    // If OS thread spawning failed under resource pressure, finish remaining ready
    // services sequentially over the already-established primary session (zero extra threads).
    if spawn_exhausted && !outcome.identity_mismatch {
        while let Some(pos) = ready_queue.pop_front() {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                outcome.timed_out = true;
                break;
            };
            if rem.is_zero() {
                outcome.timed_out = true;
                break;
            }
            let step_timeout = rem.min(per_rpc_timeout);
            let idx = target_indices[pos];
            let id = manifest.services[idx].id.as_str();
            session.set_timeout(step_timeout);
            if let Some(receipt) = purpose.stop(
                session,
                id,
                resolve_sig(idx),
                manifest.services[idx].stop_grace(step_timeout),
                step_timeout,
            ) {
                receipts[pos] = Some(receipt);
            }
            for &dep in &dag.dependencies[pos] {
                dag.remaining_dependents[dep] -= 1;
                if dag.remaining_dependents[dep] == 0 {
                    ready_queue.push_back(dep);
                }
            }
        }
    }

    for pos in (0..n).rev() {
        if let Some(receipt) = receipts[pos] {
            outcome.record(&manifest.services[target_indices[pos]].id, receipt);
        }
    }
    outcome
}

/// Summary of stack initialization after service readiness checks.
#[derive(Debug, Clone, PartialEq)]
pub struct StackSessionBootstrap {
    pub shares_mounted: usize,
    pub service_order: Vec<String>,
    pub services: Vec<StackServiceState>,
    pub memory: Option<MemoryStatsSummary>,
}

/// Mount VirtioFS shares, start all services in topological dependency order
/// via `ContainerStart`, enable guest `AF_VSOCK` -> loopback TCP forwards, and verify
/// configured readiness checks (`wait_for_exit`, `health_exec_argv`, `health_http_path`)
/// before starting dependent services.
///
/// `timeout` is enforced as a single aggregate deadline across all services and readiness checks.
pub fn bootstrap_stack_session(
    session: &mut Session<'_>,
    manifest: &StackManifest,
    forwards: &[BoundForward],
    timeout: Duration,
) -> Result<StackSessionBootstrap, VmmError> {
    bootstrap_stack_session_until(session, None, manifest, forwards, timeout, None)
}

fn bootstrap_stack_session_until(
    session: &mut Session<'_>,
    agent_sock: Option<&Path>,
    manifest: &StackManifest,
    forwards: &[BoundForward],
    timeout: Duration,
    interrupted: Option<&AtomicBool>,
) -> Result<StackSessionBootstrap, VmmError> {
    if !session.has_capability(CAP_CONTAINER) {
        return Err(VmmError::MissingCapability {
            required: CAP_CONTAINER,
            negotiated: session.capabilities,
        });
    }
    if !manifest.shares.is_empty() && !session.has_capability(CAP_BOOTSTRAP) {
        return Err(VmmError::MissingCapability {
            required: CAP_BOOTSTRAP,
            negotiated: session.capabilities,
        });
    }
    if !forwards.is_empty() && !session.has_capability(CAP_SOCKETS) {
        return Err(VmmError::MissingCapability {
            required: CAP_SOCKETS,
            negotiated: session.capabilities,
        });
    }
    if manifest.services.iter().any(|svc| svc.init) {
        let required_init = CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_INIT;
        if !session.has_capability(required_init) {
            return Err(VmmError::MissingCapability {
                required: required_init,
                negotiated: session.capabilities,
            });
        }
    }
    if manifest.services.iter().any(|svc| !svc.mounts.is_empty()) {
        let required_mounts = CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_MOUNTS;
        if !session.has_capability(required_mounts) {
            return Err(VmmError::MissingCapability {
                required: required_mounts,
                negotiated: session.capabilities,
            });
        }
    }
    if manifest
        .services
        .iter()
        .any(|svc| svc.user.is_some() || !svc.hosts.is_empty())
    {
        let required_cfg = CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_CONFIG;
        if !session.has_capability(required_cfg) {
            return Err(VmmError::MissingCapability {
                required: required_cfg,
                negotiated: session.capabilities,
            });
        }
    }
    if manifest
        .services
        .iter()
        .any(|svc| svc.health_exec_argv.is_some() && svc.health_timing.is_some())
    {
        let required_health = CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING;
        if !session.has_capability(required_health) {
            return Err(VmmError::MissingCapability {
                required: required_health,
                negotiated: session.capabilities,
            });
        }
    }
    let has_config_cap =
        session.has_capability(CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_CONFIG);
    for svc in &manifest.services {
        let _ = svc.resolved_stop_signal()?;
        validate_service_health_timing_budget(svc, timeout)?;
        validate_service_mounts(svc, &manifest.shares)?;
        validate_service_user_and_hosts(svc, manifest)?;
        if has_config_cap {
            validate_service_hosts_mount_conflict(svc, &effective_service_hosts(manifest, svc))?;
        }
    }

    let deadline = Instant::now() + timeout;
    let mut shares_mounted = 0usize;
    for share in &manifest.shares {
        if interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return Err(VmmError::supervisor(
                "stack_up",
                "interrupted while mounting stack shares",
            ));
        }
        let remaining = remaining_budget(
            deadline,
            "stack_up",
            &format!("stack up timed out before mounting share '{}'", share.tag),
        )?;
        session.set_timeout(remaining);
        let _ = session
            .configure_mount(share.tag.clone(), share.guest_path.clone(), share.readonly)
            .map_err(|source| VmmError::Protocol {
                context: "mounting stack virtiofs share",
                source,
            })?;
        shares_mounted += 1;
    }

    let target_indices: Vec<usize> = topological_service_waves(&manifest.services)?
        .into_iter()
        .flatten()
        .collect();
    let service_order: Vec<String> = target_indices
        .iter()
        .map(|&idx| manifest.services[idx].id.clone())
        .collect();
    let mut started_services = Vec::with_capacity(manifest.services.len());
    let peers = agent_sock.map(DagPeers::new);
    let result = run_dag_start(
        session,
        peers.as_ref(),
        manifest,
        &target_indices,
        forwards,
        true,
        "stack_up",
        SERVICE_START,
        deadline,
        interrupted,
        &mut started_services,
    );
    if let Err(error) = result {
        drop(peers);
        if agent_sock.is_some() {
            startup_rollback::stop_ready(
                session,
                manifest,
                &target_indices,
                &started_services,
                deadline,
                interrupted,
            );
        }
        return Err(error);
    }

    let memory = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .and_then(|remaining| {
            session.set_timeout(remaining.min(Duration::from_secs(2)));
            query_memory_stats(session)
        });

    Ok(StackSessionBootstrap {
        shares_mounted,
        service_order,
        services: started_services,
        memory,
    })
}

fn query_memory_stats(session: &mut Session<'_>) -> Option<MemoryStatsSummary> {
    if !session.has_capability(CAP_MEMORY) {
        return None;
    }
    session.memory_stats().ok().map(|m| MemoryStatsSummary {
        total_kib: m.total_kib,
        available_kib: m.available_kib,
        free_kib: m.free_kib,
        buffers_kib: m.buffers_kib,
        cached_kib: m.cached_kib,
        reclaimable_kib: m.reclaimable_kib,
        psi_some_avg10_x100: m.psi_some_avg10_x100,
        psi_full_avg10_x100: m.psi_full_avg10_x100,
    })
}

// ============================================================================
// Stack Lifecycle Commands (`up`, `ps`, `exec`, `freeze`, `thaw`, `down`)
// ============================================================================

fn load_stack_state_opt(state_dir: &Path) -> Result<Option<StackState>, VmmError> {
    let state_path = state_dir.join("stack-state.json");
    match fs::symlink_metadata(&state_path) {
        Ok(_) => {
            let mut state: StackState = read_bounded_json_file(
                &state_path,
                MAX_PERSISTED_JSON_BYTES,
                "reading stack-state.json",
            )?;
            let boot = host_boot_id()?;
            state.disown_foreign_boot(boot.as_deref());
            sockets::verify(state_dir, &state)?;
            state.adopt_unbound_processes(state_dir)?;
            Ok(Some(state))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(VmmError::Io {
            context: "inspecting stack-state.json",
            source,
        }),
    }
}

fn validate_proxy_ready_bindings(
    spec: &ProxySpec,
    bindings: &[BoundForward],
) -> Result<(), VmmError> {
    if bindings.len() != spec.bindings.len() {
        return Err(VmmError::supervisor(
            "stack_port_proxy",
            format!(
                "port-proxy readiness binding count mismatch (expected {}, got {})",
                spec.bindings.len(),
                bindings.len()
            ),
        ));
    }
    for (expected, actual) in spec.bindings.iter().zip(bindings.iter()) {
        if actual.service_id != expected.service_id
            || actual.guest_port != expected.guest_port
            || actual.vsock_port != expected.vsock_port
            || actual.host_socket_path != expected.host_socket_path
            || actual.host_port == 0
            || (expected.host_port != 0 && actual.host_port != expected.host_port)
        {
            return Err(VmmError::supervisor(
                "stack_port_proxy",
                format!(
                    "port-proxy readiness binding for service '{}' did not match admitted forward spec",
                    expected.service_id
                ),
            ));
        }
    }
    Ok(())
}

fn wait_for_proxy_ready_fd(
    read_fd: &OwnedFd,
    expected_pid: Option<u32>,
    expected_start_token: Option<u64>,
    expected_spec: Option<&ProxySpec>,
    mut guard: Option<&mut DetachedStartupGuard>,
    timeout: Duration,
) -> Result<ProxyReadyReport, VmmError> {
    let max_bytes = MAX_PERSISTED_JSON_BYTES as usize;
    let deadline = Instant::now() + timeout;
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];

    loop {
        if startup_interrupted() {
            return Err(VmmError::supervisor(
                "stack_port_proxy",
                "interrupted while waiting for stack port-proxy readiness",
            ));
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(VmmError::supervisor(
                "stack_port_proxy",
                format!(
                    "timed out after {}ms waiting for port-proxy readiness pipe",
                    timeout.as_millis()
                ),
            ));
        };
        let poll_ms = remaining
            .min(Duration::from_millis(50))
            .as_millis()
            .clamp(1, i32::MAX as u128) as libc::c_int;
        let mut pfd = libc::pollfd {
            fd: read_fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to a single valid `pollfd` referencing live `read_fd`.
        let ready = unsafe { libc::poll(&mut pfd, 1, poll_ms) };
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(VmmError::Io {
                context: "polling port-proxy readiness pipe",
                source: err,
            });
        }
        if ready == 0 {
            if let Some(ref mut g) = guard
                && let Some(status) = g.try_wait().map_err(|source| VmmError::Io {
                    context: "checking detached stack port-proxy status",
                    source,
                })?
            {
                return Err(VmmError::supervisor(
                    "stack_port_proxy",
                    format!("stack port-proxy exited early ({status}) before binding host ports"),
                ));
            }
            continue;
        }
        if (pfd.revents & libc::POLLNVAL) != 0 {
            return Err(VmmError::Io {
                context: "polling port-proxy readiness pipe",
                source: io::Error::from_raw_os_error(libc::EBADF),
            });
        }
        if (pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            let allow = (max_bytes + 1).saturating_sub(buf.len()).min(chunk.len());
            // SAFETY: `read_fd` is live and `chunk[..allow]` is writable.
            let n = unsafe { libc::read(read_fd.as_raw_fd(), chunk.as_mut_ptr().cast(), allow) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(VmmError::Io {
                    context: "reading port-proxy readiness pipe",
                    source: err,
                });
            }
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n as usize]);
            if buf.len() > max_bytes {
                return Err(VmmError::invalid_input(
                    "proxy_ready",
                    "port-proxy readiness payload exceeds size limit",
                ));
            }
        }
    }

    if buf.is_empty() {
        if let Some(ref mut g) = guard
            && let Some(status) = g.try_wait().map_err(|source| VmmError::Io {
                context: "checking detached stack port-proxy status",
                source,
            })?
        {
            return Err(VmmError::supervisor(
                "stack_port_proxy",
                format!("stack port-proxy exited early ({status}) before binding host ports"),
            ));
        }
        return Err(VmmError::supervisor(
            "stack_port_proxy",
            "stack port-proxy closed readiness pipe before sending readiness report",
        ));
    }

    let report: ProxyReadyReport =
        serde_json::from_slice(&buf).map_err(|source| VmmError::Json {
            context: "parsing port-proxy readiness pipe payload",
            reason: source.to_string(),
        })?;
    if let Some(pid) = expected_pid
        && report.pid != pid
    {
        return Err(VmmError::supervisor(
            "stack_port_proxy",
            format!(
                "port-proxy readiness report pid mismatch (expected {pid}, got {})",
                report.pid
            ),
        ));
    }
    if report.start_token == 0 {
        return Err(VmmError::supervisor(
            "stack_port_proxy",
            "port-proxy readiness report missing verified start_token",
        ));
    }
    if let Some(expected_tok) = expected_start_token
        && expected_tok != 0
        && report.start_token != expected_tok
    {
        return Err(VmmError::supervisor(
            "stack_port_proxy",
            format!(
                "port-proxy readiness report start_token mismatch (expected {expected_tok}, got {})",
                report.start_token
            ),
        ));
    }
    if let Some(spec) = expected_spec {
        validate_proxy_ready_bindings(spec, &report.bindings)?;
    }
    // Reject a proxy that wrote valid JSON and immediately exited before entering its accept loop.
    if let Some(ref mut g) = guard
        && let Some(status) = g.try_wait().map_err(|source| VmmError::Io {
            context: "verifying detached stack port-proxy liveness after readiness",
            source,
        })?
    {
        return Err(VmmError::supervisor(
            "stack_port_proxy",
            format!("stack port-proxy exited ({status}) immediately after reporting readiness"),
        ));
    }
    Ok(report)
}

fn write_admitted_manifest(state_dir: &Path, manifest: &StackManifest) -> Result<String, VmmError> {
    use std::os::unix::fs::OpenOptionsExt;

    let bytes = serde_json::to_vec_pretty(manifest).map_err(|source| VmmError::Json {
        context: "serializing stack-admitted-manifest.json",
        reason: source.to_string(),
    })?;
    let digest = crate::initramfs::sha256_hex(&bytes);
    let target = state_dir.join(ADMITTED_MANIFEST_FILE);
    let tmp = state_dir.join(format!(
        ".{ADMITTED_MANIFEST_FILE}.tmp.{}",
        std::process::id()
    ));
    let _ = fs::remove_file(&tmp);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)
        .map_err(|source| VmmError::Io {
            context: "creating temp stack-admitted-manifest.json",
            source,
        })?;
    if let Err(source) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&tmp);
        return Err(VmmError::Io {
            context: "writing temp stack-admitted-manifest.json",
            source,
        });
    }
    fs::rename(&tmp, &target).map_err(|source| {
        let _ = fs::remove_file(&tmp);
        VmmError::Io {
            context: "publishing stack-admitted-manifest.json",
            source,
        }
    })?;
    Ok(digest)
}

fn load_admitted_manifest(
    state_dir: &Path,
    expected_sha256: Option<&str>,
) -> Result<StackManifest, VmmError> {
    use std::os::unix::fs::OpenOptionsExt;

    let Some(expected) = expected_sha256.filter(|d| {
        d.len() == 64
            && d.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) else {
        return Err(VmmError::supervisor(
            "stack_restart",
            "stack-state.json is missing a valid admitted_manifest_sha256; run up again",
        ));
    };
    let path = state_dir.join(ADMITTED_MANIFEST_FILE);
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|source| VmmError::Io {
            context: "opening stack-admitted-manifest.json",
            source,
        })?;
    let mut bytes = Vec::new();
    file.take(MAX_PERSISTED_JSON_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| VmmError::Io {
            context: "reading stack-admitted-manifest.json",
            source,
        })?;
    if bytes.len() as u64 > MAX_PERSISTED_JSON_BYTES {
        return Err(VmmError::invalid_input(
            "admitted_manifest",
            format!("{ADMITTED_MANIFEST_FILE} exceeds size limit"),
        ));
    }
    let actual = crate::initramfs::sha256_hex(&bytes);
    if actual != expected {
        return Err(VmmError::supervisor(
            "stack_restart",
            format!(
                "{ADMITTED_MANIFEST_FILE} digest mismatch (expected {expected}, got {actual}); refusing restart"
            ),
        ));
    }
    let manifest: StackManifest =
        serde_json::from_slice(&bytes).map_err(|source| VmmError::Json {
            context: "parsing stack-admitted-manifest.json",
            reason: source.to_string(),
        })?;
    manifest.validate(state_dir)?;
    Ok(manifest)
}

/// Build the detached worker command for one stack boot.
///
/// `libkrun` returns freed guest pages to the host only when the setting is exactly `1`, and
/// treats a missing value as off. A stack turns it on unless the caller turned it off.
fn stack_worker_command(
    exe: &Path,
    options: &StackUpOptions,
    balloon_reclaim: Option<&OsStr>,
) -> Command {
    let mut command = Command::new(exe);
    command
        .arg("--internal-vmm-stack-worker")
        .arg("--state-dir")
        .arg(&options.state_dir)
        .arg("--libkrun")
        .arg(&options.libkrun_path)
        .env(
            BALLOON_RECLAIM_ENV,
            if stack_balloon_reclaim_enabled(balloon_reclaim) {
                "1"
            } else {
                "0"
            },
        );
    command
}

fn stack_balloon_reclaim_enabled(caller: Option<&OsStr>) -> bool {
    !caller
        .and_then(OsStr::to_str)
        .is_some_and(balloon_reclaim_off)
}

/// Launch a multi-service direct EROFS stack in a detached microVM worker (+ detached
/// TCP-to-vsock port-proxy when service ports are declared).
pub fn stack_up(options: &StackUpOptions) -> Result<StackUpReport, VmmError> {
    let started_at = Instant::now();
    let _ = validate_absolute_host_path("state_dir", &options.state_dir)?;
    let private = options.manifest_path == Path::new("-");
    let manifest = if private {
        private_input::read(std::io::stdin().lock(), &options.state_dir)?
    } else {
        let _ = validate_absolute_host_path("manifest", &options.manifest_path)?;
        StackManifest::load(&options.manifest_path, &options.state_dir)?
    };
    for svc in &manifest.services {
        validate_service_health_timing_budget(svc, options.timeout)?;
    }

    fs::create_dir_all(&options.state_dir).map_err(|source| VmmError::Io {
        context: "creating stack state directory",
        source,
    })?;
    fs::set_permissions(&options.state_dir, fs::Permissions::from_mode(0o700)).map_err(
        |source| VmmError::Io {
            context: "setting stack state directory permissions (0700)",
            source,
        },
    )?;

    let _lock = DirectoryLock::acquire(&options.state_dir, ".stack.lock")?;

    if let Some(existing) = load_stack_state_opt(&options.state_dir)? {
        // Recovery stops whatever is left, so it needs a worker that is known to
        // be gone. The lock is held from here through that stop.
        let (worker_live, _) = existing.live_processes()?;
        if worker_live && !existing.is_provisional() {
            return Err(VmmError::invalid_input(
                "stack_running",
                format!(
                    "stack '{}' is already running (worker_pid={})",
                    existing.name, existing.worker_pid
                ),
            ));
        }
        // Recover either an abandoned provisional startup (e.g. a prior `stack up`
        // was SIGKILLed before finalizing) or stale dead-worker state while holding
        // `.stack.lock`.
        let recovery_timeout = options.timeout.min(Duration::from_secs(3));
        let _ = stack_down_locked(&options.state_dir, recovery_timeout, DownPurpose::Recovery)?;
    }

    let mut staged_agent = manifest.agent.is_some();
    let effective_rootfs = match (&manifest.rootfs, &manifest.agent) {
        (Some(rootfs), Some(agent)) => {
            if rootfs.join("init").exists() {
                staged_agent = false;
            } else {
                let _ = stage_minimal_rootfs(agent, rootfs, manifest.owner_token.as_deref())?;
            }
            rootfs.clone()
        }
        (Some(rootfs), None) => rootfs.clone(),
        (None, Some(agent)) => {
            let staged = options.state_dir.join("rootfs");
            let _ = stage_minimal_rootfs(agent, &staged, manifest.owner_token.as_deref())?;
            staged
        }
        (None, None) => {
            return Err(VmmError::invalid_input(
                "rootfs",
                "stack manifest has neither rootfs nor agent",
            ));
        }
    };

    // Check the staged bytes, not the path they came from. Neither a host
    // without KVM access nor another CPU's agent can report its own failure.
    let host = crate::host::require_direct_host()?;
    let host_boot = host_boot_id()?;
    // Only a staged agent is known to be an ELF file. A prepared rootfs can use
    // a script or a guest link for /init. Its booted agent still reports its CPU.
    if staged_agent {
        crate::host::verify_guest_binary(&effective_rootfs.join("init"), host.guest)?;
    }

    let (vm_cfg, forwards) =
        build_stack_vm_config(&manifest, &options.state_dir, &effective_rootfs)?;
    let fwd_socks: Vec<PathBuf> = forwards
        .iter()
        .map(|f| f.host_socket_path.clone())
        .collect();
    sockets::clean(&options.state_dir, &fwd_socks, false)?;

    let vm_config_path = options.state_dir.join("vm-config.json");
    write_atomic_json_file(&vm_config_path, &vm_cfg, 0o600)?;

    let exe = env::current_exe().map_err(|source| VmmError::Io {
        context: "resolving current hack-vmm executable",
        source,
    })?;
    let mut worker_cmd =
        stack_worker_command(&exe, options, env::var_os(BALLOON_RECLAIM_ENV).as_deref());
    if manifest.internet {
        worker_cmd.env("SMOLVM_EGRESS_FLOOR", "strict");
    }
    let env_key = library_path_env_var();
    let existing_env = env::var_os(env_key);
    if let Some(lib_path_val) =
        build_library_search_path(&options.libkrun_path, existing_env.as_ref())
    {
        worker_cmd.env(env_key, lib_path_val);
    }

    let interrupt_guard = StartupInterruptGuard::install();
    if interrupt_guard.is_interrupted() {
        return Err(VmmError::supervisor(
            "stack_up",
            "interrupted before spawning stack worker",
        ));
    }

    let console_log = options.state_dir.join("console.log");
    let socket_dir = sockets::prepare(&options.state_dir)?;
    let mut worker_guard =
        spawn_detached_worker(&mut worker_cmd, &console_log).inspect_err(|_| {
            let _ = sockets::clean(&options.state_dir, &fwd_socks, true);
        })?;
    let worker_pid = worker_guard.pid();
    let worker_start_token = worker_guard.start_token();
    let agent_sock = socket_dir.join("agent.sock");
    let control_sock = socket_dir.join("control.sock");
    let mut proxy_guard_opt: Option<DetachedStartupGuard> = None;

    let startup = (|| -> Result<StackUpReport, VmmError> {
        // Persist the admitted manifest inside the rollback-covered closure under `.stack.lock`
        // and record its SHA-256 in stack-state.json so `stack restart` never loads an
        // unadmitted request manifest and any startup failure cleans it up.
        let admitted_manifest_sha256 = if private {
            private_input::persist(&options.state_dir, &manifest)?
        } else {
            write_admitted_manifest(&options.state_dir, &manifest)?
        };
        // Persist recoverable worker ownership immediately after spawning so even an
        // untrappable crash (e.g. SIGKILL) during startup leaves `stack-state.json`
        // populated for subsequent `stack ps`/`stack down` cleanup.
        let provisional_forwards: Vec<BoundForward> = forwards
            .iter()
            .map(|f| BoundForward {
                service_id: f.service_id.clone(),
                host_port: f.requested_host_port,
                guest_port: f.guest_port,
                vsock_port: f.vsock_port,
                host_socket_path: f.host_socket_path.clone(),
            })
            .collect();
        let mut provisional_state = StackState {
            schema_version: 1,
            name: manifest.name.clone(),
            worker_pid,
            worker_start_token,
            proxy_pid: None,
            proxy_start_token: None,
            boot_uuid: String::new(),
            incarnation_uuid: String::new(),
            started_unix_ms: now_unix_ms(),
            agent_sock: agent_sock.clone(),
            control_sock: control_sock.clone(),
            libkrun_path: options.libkrun_path.clone(),
            service_order: Vec::new(),
            services: Vec::new(),
            forwards: provisional_forwards,
            provisional: true,
            admitted_manifest_sha256: Some(admitted_manifest_sha256.clone()),
            host_boot_id: host_boot.clone(),
        };
        write_atomic_json_file(
            &options.state_dir.join("stack-state.json"),
            &provisional_state,
            0o600,
        )?;

        let proxy_spec_path = options.state_dir.join("proxy-spec.json");
        let (proxy_pid, proxy_start_token, bound_forwards) = if forwards.is_empty() {
            let _ = fs::remove_file(&proxy_spec_path);
            (None, None, Vec::new())
        } else {
            let proxy_spec = ProxySpec {
                bindings: forwards
                    .iter()
                    .map(|f| ProxyBindingSpec {
                        service_id: f.service_id.clone(),
                        host_port: f.requested_host_port,
                        guest_port: f.guest_port,
                        vsock_port: f.vsock_port,
                        host_socket_path: f.host_socket_path.clone(),
                    })
                    .collect(),
            };
            let _ = fs::remove_file(options.state_dir.join("proxy-ready.json"));
            write_atomic_json_file_if_changed(&proxy_spec_path, &proxy_spec, 0o600)?;

            let (ready_r, ready_w) = create_cloexec_pipe()?;
            let (release_r, release_w) = create_cloexec_pipe()?;
            let mut proxy_cmd = Command::new(&exe);
            proxy_cmd
                .arg("--internal-vmm-port-proxy")
                .arg("--spec")
                .arg(&proxy_spec_path)
                .arg("--ready-fd")
                .arg(ready_w.as_raw_fd().to_string())
                .arg("--release-fd")
                .arg(release_r.as_raw_fd().to_string());
            let proxy_log = options.state_dir.join("proxy.log");
            let spawn_res = spawn_detached_worker_with_inherited_fds(
                &mut proxy_cmd,
                &proxy_log,
                &[ready_w.as_raw_fd(), release_r.as_raw_fd()],
            );
            // Close child-side pipe ends immediately in the parent so EOF fires cleanly if the
            // child exits early or if the launcher dies before publishing provisional ownership.
            drop(ready_w);
            drop(release_r);
            let pguard = spawn_res?;
            let ppid = pguard.pid();
            let ptok_initial = pguard.start_token();
            proxy_guard_opt = Some(pguard);
            provisional_state.proxy_pid = Some(ppid);
            provisional_state.proxy_start_token = Some(ptok_initial);
            write_atomic_json_file(
                &options.state_dir.join("stack-state.json"),
                &provisional_state,
                0o600,
            )?;
            // Release the proxy ONLY after provisional ownership is durably published so a
            // launcher SIGKILL before publication causes the proxy to exit via EOF on release_fd.
            write_all_fd(release_w.as_raw_fd(), &[PROXY_OWNERSHIP_RELEASE_BYTE]).map_err(
                |source| VmmError::Io {
                    context: "releasing port-proxy after provisional ownership publication",
                    source,
                },
            )?;
            drop(release_w);

            let ready = wait_for_proxy_ready_fd(
                &ready_r,
                Some(ppid),
                Some(ptok_initial),
                Some(&proxy_spec),
                Some(
                    proxy_guard_opt
                        .as_mut()
                        .expect("proxy guard was stored immediately after spawn"),
                ),
                options.timeout.min(Duration::from_secs(10)),
            )?;
            drop(ready_r);
            // Keep the launcher's kernel-derived start_token authoritative; only adopt the
            // reported token if the kernel lookup initially returned 0.
            let ptok = if ptok_initial != 0 {
                ptok_initial
            } else {
                ready.start_token
            };
            if ptok != ptok_initial || ready.bindings != provisional_state.forwards {
                provisional_state.proxy_start_token = Some(ptok);
                provisional_state.forwards = ready.bindings.clone();
                write_atomic_json_file(
                    &options.state_dir.join("stack-state.json"),
                    &provisional_state,
                    0o600,
                )?;
            }
            (Some(ppid), Some(ptok), ready.bindings)
        };

        let (facts, boot) = with_ready_agent_session(
            &agent_sock,
            &mut worker_guard,
            options.timeout,
            "stack_up",
            |session, facts| {
                crate::host::verify_guest_arch(&facts.arch, host.guest)?;
                bootstrap_stack_session_until(
                    session,
                    Some(&agent_sock),
                    &manifest,
                    &bound_forwards,
                    options.timeout,
                    Some(interrupt_guard.flag()),
                )
            },
        )?;

        if interrupt_guard.is_interrupted() {
            return Err(VmmError::supervisor(
                "stack_up",
                "interrupted while completing stack startup",
            ));
        }

        if stack_hint_free_enabled() {
            let remaining = options.timeout.saturating_sub(started_at.elapsed());
            let _ = hint_free_pages_on_control_socket(&control_sock, remaining);
            if interrupt_guard.is_interrupted() {
                return Err(VmmError::supervisor(
                    "stack_up",
                    "interrupted while reclaiming free guest pages after stack startup",
                ));
            }
        }

        // Recheck detached proxy liveness before publishing final non-provisional state and
        // disarming the startup guard.
        if let Some(ref mut pguard) = proxy_guard_opt
            && let Some(status) = pguard.try_wait().map_err(|source| VmmError::Io {
                context: "verifying stack port-proxy liveness before finalizing stack_up",
                source,
            })?
        {
            return Err(VmmError::supervisor(
                "stack_port_proxy",
                format!("stack port-proxy exited ({status}) during guest bootstrap"),
            ));
        }

        let started_unix_ms = now_unix_ms();
        let state = StackState {
            schema_version: 1,
            name: manifest.name.clone(),
            worker_pid,
            worker_start_token,
            proxy_pid,
            proxy_start_token,
            boot_uuid: facts.boot.clone(),
            incarnation_uuid: facts.incarnation.clone(),
            started_unix_ms,
            agent_sock: agent_sock.clone(),
            control_sock: control_sock.clone(),
            libkrun_path: options.libkrun_path.clone(),
            service_order: boot.service_order,
            services: boot.services.clone(),
            forwards: bound_forwards.clone(),
            provisional: false,
            admitted_manifest_sha256: Some(admitted_manifest_sha256.clone()),
            host_boot_id: host_boot.clone(),
        };
        write_atomic_json_file(&options.state_dir.join("stack-state.json"), &state, 0o600)?;

        Ok(StackUpReport {
            name: manifest.name.clone(),
            state_dir: options.state_dir.clone(),
            worker_pid,
            proxy_pid,
            boot_uuid: facts.boot,
            incarnation_uuid: facts.incarnation,
            started_unix_ms,
            agent_sock,
            control_sock,
            shares_mounted: boot.shares_mounted,
            services: boot.services,
            forwards: bound_forwards,
            memory: boot.memory,
        })
    })();

    match startup {
        Ok(report) => {
            worker_guard.disarm();
            if let Some(mut pguard) = proxy_guard_opt {
                pguard.disarm();
            }
            Ok(report)
        }
        Err(err) => {
            drop(proxy_guard_opt);
            drop(worker_guard);
            let _ = fs::remove_file(options.state_dir.join("stack-state.json"));
            let _ = fs::remove_file(options.state_dir.join(ADMITTED_MANIFEST_FILE));
            let _ = fs::remove_file(options.state_dir.join("proxy-ready.json"));
            let _ = sockets::clean(&options.state_dir, &fwd_socks, true);
            Err(err)
        }
    }
}

fn stack_hint_free_enabled() -> bool {
    !env::var_os("HACK_VMM_STACK_HINT_FREE").is_some_and(|v| v == "0" || v == "false")
        && !env::var_os("HACK_VMM_STACK_COMPACT").is_some_and(|v| v == "0" || v == "false")
        && stack_balloon_reclaim_enabled(env::var_os(BALLOON_RECLAIM_ENV).as_deref())
}

/// Parse a `libkrun` control-socket `HINT_FREE` reply (`"OK hinted <bytes> bytes in <ms> ms"`).
fn parse_hint_free_reply(reply: &str) -> Option<u64> {
    let trimmed = reply.trim();
    let rest = trimmed.strip_prefix("OK hinted ")?;
    let bytes_token = rest.split_ascii_whitespace().next()?;
    let bytes = bytes_token.parse::<u64>().ok()?;
    let after_bytes = rest[bytes_token.len()..].trim_start();
    after_bytes.starts_with("bytes").then_some(bytes)
}

/// Request an immediate synchronous virtio-balloon free-page-hint sweep (`HINT_FREE <ms>`)
/// over `libkrun`'s optional `control.sock`.
///
/// Fails open (`None`) when `control.sock` is absent or the loaded `libkrun`/guest does not
/// support `HINT_FREE`. The caller's remaining budget covers the entire exchange, including
/// nonblocking connect and any partial reads or writes.
fn hint_free_pages_on_control_socket(control_sock: &Path, timeout: Duration) -> Option<u64> {
    let budget = timeout.min(Duration::from_millis(500));
    if budget < Duration::from_millis(50) {
        return None;
    }
    let deadline = Instant::now() + budget;
    let (fd, connecting) = connect_unix_nonblocking(control_sock).ok()?;
    let mut stream = UnixStream::from(fd);
    if connecting {
        wait_for_control_socket(&stream, libc::POLLOUT, deadline)?;
        stream.take_error().ok()?.is_none().then_some(())?;
        stream.peer_addr().ok()?;
    }

    let cmd = format!("HINT_FREE {}\n", budget.as_millis());
    let mut pending = cmd.as_bytes();
    while !pending.is_empty() {
        wait_for_control_socket(&stream, libc::POLLOUT, deadline)?;
        match stream.write(pending) {
            Ok(0) => return None,
            Ok(n) => pending = &pending[n..],
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            Err(_) => return None,
        }
    }

    let mut reply = [0u8; 256];
    let mut used = 0;
    while used < reply.len() {
        wait_for_control_socket(&stream, libc::POLLIN, deadline)?;
        match stream.read(&mut reply[used..]) {
            Ok(0) => break,
            Ok(n) => {
                used += n;
                if reply[used - n..used].contains(&b'\n') {
                    break;
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            Err(_) => return None,
        }
    }
    parse_hint_free_reply(std::str::from_utf8(&reply[..used]).ok()?)
}

fn wait_for_control_socket(
    stream: &UnixStream,
    events: libc::c_short,
    deadline: Instant,
) -> Option<()> {
    let mut socket = libc::pollfd {
        fd: stream.as_raw_fd(),
        events,
        revents: 0,
    };
    loop {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        let timeout_ms = i32::try_from(remaining.as_nanos().div_ceil(1_000_000)).ok()?;
        // SAFETY: the stream owns the descriptor and socket is a single live pollfd.
        let rc = unsafe { libc::poll(&mut socket, 1, timeout_ms) };
        if rc < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        // A closed peer can report only POLLHUP on Darwin. Let read consume
        // the last bytes or EOF even when the reply had no trailing newline.
        let ready = if events == libc::POLLIN {
            socket.revents & (libc::POLLIN | libc::POLLHUP) != 0
        } else {
            socket.revents & events != 0 && socket.revents & (libc::POLLERR | libc::POLLHUP) == 0
        };
        return (rc > 0 && ready && Instant::now() < deadline).then_some(());
    }
}

fn require_live_stack_state(state_dir: &Path) -> Result<StackState, VmmError> {
    let _ = validate_absolute_host_path("state_dir", state_dir)?;
    let Some(state) = load_stack_state_opt(state_dir)? else {
        return Err(VmmError::invalid_input(
            "state_dir",
            format!(
                "no running stack found in '{}' (missing stack-state.json)",
                state_dir.display()
            ),
        ));
    };
    if !state.live_processes()?.0 || !sockets::available(state_dir)? {
        return Err(VmmError::supervisor(
            "stack_state",
            format!(
                "stack '{}' worker (pid={}) is no longer running",
                state.name, state.worker_pid
            ),
        ));
    }
    Ok(state)
}

/// Read-only inspection of a running or stopped stack under `state_dir`.
pub fn stack_ps(state_dir: &Path) -> Result<StackPsReport, VmmError> {
    let _ = validate_absolute_host_path("state_dir", state_dir)?;
    let Some(state) = load_stack_state_opt(state_dir)? else {
        return Ok(StackPsReport {
            name: None,
            state_dir: state_dir.to_path_buf(),
            running: false,
            worker_pid: None,
            proxy_running: false,
            proxy_pid: None,
            agent_ready: false,
            boot_uuid: None,
            containers: Vec::new(),
            forwards: Vec::new(),
            memory: None,
            host_footprint: None,
        });
    };

    let (worker_alive, proxy_alive) = state.reported_processes(cfg!(target_os = "macos"))?;

    if !worker_alive {
        return Ok(StackPsReport {
            name: Some(state.name),
            state_dir: state_dir.to_path_buf(),
            running: false,
            worker_pid: None,
            proxy_running: proxy_alive,
            proxy_pid: proxy_alive.then_some(state.proxy_pid).flatten(),
            agent_ready: false,
            boot_uuid: None,
            containers: Vec::new(),
            forwards: state.forwards,
            memory: None,
            host_footprint: None,
        });
    }

    let host_footprint = (state.worker_start_token != 0)
        .then(|| sample_process_footprint(state.worker_pid))
        .flatten();
    let probe_timeout = Duration::from_secs(2);
    let mut agent_ready = false;
    let mut containers = Vec::new();
    let mut memory = None;
    if sockets::available(state_dir)?
        && let Ok(stream) = connect_ready_agent(&state.agent_sock, probe_timeout)
        && let Ok(mut session) = Session::ready(&stream, probe_timeout)
    {
        // Another guest is not an unready one. Do not report the record's owner.
        state.check_guest(&session)?;
        let listed = if session.has_capability(CAP_CONTAINER) {
            session.container_ps().ok()
        } else {
            Some(Vec::new())
        };
        if let Some(listed) = listed {
            agent_ready = true;
            containers = listed
                .into_iter()
                .map(ContainerSummaryReport::from)
                .collect();
            memory = query_memory_stats(&mut session);
        }
    }

    Ok(StackPsReport {
        name: Some(state.name),
        state_dir: state_dir.to_path_buf(),
        running: true,
        worker_pid: Some(state.worker_pid),
        proxy_running: proxy_alive,
        proxy_pid: proxy_alive.then_some(state.proxy_pid).flatten(),
        agent_ready,
        boot_uuid: (!state.boot_uuid.is_empty()).then_some(state.boot_uuid),
        containers,
        forwards: state.forwards,
        memory,
        host_footprint,
    })
}

fn validate_exec(options: &StackExecOptions) -> Result<(), VmmError> {
    validate_service_id(&options.service)?;
    if options.argv.is_empty() || options.argv.len() > MAX_SERVICE_ARGV {
        return Err(VmmError::invalid_input(
            "argv",
            format!("argv must contain 1..={MAX_SERVICE_ARGV} entries"),
        ));
    }
    if options.argv[0].is_empty() || options.argv.iter().any(|a| a.contains('\0')) {
        return Err(VmmError::invalid_input(
            "argv",
            "argv[0] must be non-empty and all arguments NUL-free",
        ));
    }
    for entry in &options.env {
        validate_env_entry(entry)?;
    }
    if !options.workdir.is_empty() {
        validate_absolute_guest_path("workdir", &options.workdir, true)?;
    }
    if options.timeout_ms == 0 || options.timeout_ms > 600_000 {
        return Err(VmmError::invalid_input(
            "timeout_ms",
            "timeout_ms must be in 1..=600000",
        ));
    }

    Ok(())
}

fn exec_bytes(
    options: &StackExecOptions,
    expected_boot: Option<&str>,
) -> Result<hack_vm_protocol::client::ContainerExecResult, VmmError> {
    let state = require_live_stack_state(&options.state_dir)?;
    if expected_boot.is_some_and(|boot| state.boot_uuid != boot || state.provisional) {
        return Err(VmmError::invalid_input(
            "boot",
            "the direct VM boot changed",
        ));
    }
    let rpc_timeout = Duration::from_millis(u64::from(options.timeout_ms)) + Duration::from_secs(5);
    let stream = connect_ready_agent(&state.agent_sock, rpc_timeout)?;
    let mut session =
        Session::ready(&stream, rpc_timeout).map_err(|source| VmmError::Protocol {
            context: "connecting to stack agent for exec",
            source,
        })?;
    state.check_guest(&session)?;
    if expected_boot.is_some()
        && (session.boot != state.boot_uuid || session.incarnation != state.incarnation_uuid)
    {
        return Err(VmmError::invalid_input(
            "boot",
            "the live guest identity changed",
        ));
    }
    if !session.has_capability(CAP_CONTAINER) {
        return Err(VmmError::MissingCapability {
            required: CAP_CONTAINER,
            negotiated: session.capabilities,
        });
    }

    let wire_workdir = if !options.workdir.is_empty() {
        options.workdir.clone()
    } else if session.has_capability(CAP_CONTAINER_CONFIG) {
        String::new()
    } else {
        DEFAULT_CONTAINER_WORKDIR.to_owned()
    };
    session
        .container_exec(ContainerExecSpec {
            id: options.service.clone(),
            argv: options.argv.clone(),
            env: options.env.clone(),
            workdir: wire_workdir,
            timeout_ms: options.timeout_ms,
            max_output_bytes: options.max_output_bytes,
        })
        .map_err(|source| VmmError::Protocol {
            context: "executing command in stack service container",
            source,
        })
}

/// Execute a command inside a running service container via `ContainerExec` (`setns`).
pub fn stack_exec(options: &StackExecOptions) -> Result<StackExecReport, VmmError> {
    validate_exec(options)?;
    let res = exec_bytes(options, None)?;

    Ok(StackExecReport {
        service: options.service.clone(),
        exit_code: res.exit_code,
        stdout: String::from_utf8_lossy(&res.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&res.stderr).into_owned(),
        exec_us: res.exec_us,
    })
}

/// Private installed-CLI transport. No command arguments or environment values
/// in child process listings. Return the exact bytes, including invalid UTF-8.
pub fn stack_exec_from_stdin(options: StackExecOptions) -> Result<serde_json::Value, VmmError> {
    let (options, boot) = private_input::exec_request(options, std::io::stdin().lock())?;
    let res = exec_bytes(&options, Some(&boot))?;
    // Reserve a one-byte lookahead within the agent's combined reply budget.
    // This makes truncation unambiguous even for exact-length binary output.
    let bound = (MAX_CONTAINER_OUTPUT_BYTES - 1024) / 2 - 1;
    let stdout = &res.stdout[..res.stdout.len().min(bound)];
    let stderr = &res.stderr[..res.stderr.len().min(bound)];
    Ok(
        serde_json::json!({"service":options.service,"exit_code":res.exit_code,
        "stdout_bytes":stdout,"stderr_bytes":stderr,"exec_us":res.exec_us,
        "truncated": stdout.len() < res.stdout.len() || stderr.len() < res.stderr.len()}),
    )
}

/// Query bounded recent stdout/stderr logs for one service or all services in a running stack
/// (`CAP_CONTAINER | CAP_CONTAINER_LOGS`), including completed `wait_for_exit` init containers.
pub fn stack_logs(options: &StackLogsOptions) -> Result<StackLogsReport, VmmError> {
    let _ = validate_absolute_host_path("state_dir", &options.state_dir)?;
    if let Some(ref svc) = options.service {
        validate_service_id(svc)?;
    }
    if options.tail_lines > MAX_CONTAINER_LOG_TAIL_LINES {
        return Err(VmmError::invalid_input(
            "tail_lines",
            format!("tail_lines must be in 0..={MAX_CONTAINER_LOG_TAIL_LINES}"),
        ));
    }
    if !(1..=MAX_CONTAINER_OUTPUT_BYTES as u32).contains(&options.max_bytes) {
        return Err(VmmError::invalid_input(
            "max_bytes",
            format!("max_bytes must be in 1..={MAX_CONTAINER_OUTPUT_BYTES}"),
        ));
    }
    if options.timeout_ms == 0 || options.timeout_ms > 600_000 {
        return Err(VmmError::invalid_input(
            "timeout_ms",
            "timeout_ms must be in 1..=600000",
        ));
    }

    let state = require_live_stack_state(&options.state_dir)?;
    let rpc_timeout = Duration::from_millis(u64::from(options.timeout_ms));
    let stream = connect_ready_agent(&state.agent_sock, rpc_timeout)?;
    let mut session =
        Session::ready(&stream, rpc_timeout).map_err(|source| VmmError::Protocol {
            context: "connecting to stack agent for logs",
            source,
        })?;
    state.check_guest(&session)?;
    let required = CAP_CONTAINER | CAP_CONTAINER_LOGS;
    if !session.has_capability(required) {
        return Err(VmmError::MissingCapability {
            required,
            negotiated: session.capabilities,
        });
    }

    let targets: Vec<String> = match &options.service {
        Some(svc) => vec![svc.clone()],
        None => {
            if !state.service_order.is_empty() {
                state.service_order.clone()
            } else {
                state.services.iter().map(|s| s.id.clone()).collect()
            }
        }
    };

    let mut services = Vec::with_capacity(targets.len());
    for id in targets {
        let maybe_logs = session
            .container_logs(&id, options.tail_lines, options.max_bytes)
            .map_err(|source| VmmError::Protocol {
                context: "fetching stack service container logs",
                source,
            })?;
        match maybe_logs {
            Some(logs) => {
                services.push(StackServiceLogs {
                    service: logs.id,
                    stdout: String::from_utf8_lossy(&logs.stdout).into_owned(),
                    stderr: String::from_utf8_lossy(&logs.stderr).into_owned(),
                    stdout_truncated: logs.stdout_truncated,
                    stderr_truncated: logs.stderr_truncated,
                    stdout_dropped_bytes: logs.stdout_dropped_bytes,
                    stderr_dropped_bytes: logs.stderr_dropped_bytes,
                });
            }
            None if options.service.is_some() => {
                return Err(VmmError::supervisor(
                    "stack_logs",
                    format!("service '{id}' is not present in guest container runtime"),
                ));
            }
            None => {}
        }
    }

    Ok(StackLogsReport {
        name: state.name,
        state_dir: options.state_dir.clone(),
        services,
    })
}

fn toggle_stack_services(
    options: &StackServiceToggleOptions,
    freeze: bool,
) -> Result<StackToggleReport, VmmError> {
    if let Some(ref svc) = options.service {
        validate_service_id(svc)?;
    }
    let state = require_live_stack_state(&options.state_dir)?;
    let rpc_timeout = Duration::from_secs(10);
    let stream = connect_ready_agent(&state.agent_sock, rpc_timeout)?;
    let mut session =
        Session::ready(&stream, rpc_timeout).map_err(|source| VmmError::Protocol {
            context: "connecting to stack agent for freeze/thaw",
            source,
        })?;
    state.check_guest(&session)?;
    if !session.has_capability(CAP_CONTAINER) {
        return Err(VmmError::MissingCapability {
            required: CAP_CONTAINER,
            negotiated: session.capabilities,
        });
    }

    let completed_init_ids: std::collections::HashSet<&str> = state
        .services
        .iter()
        .filter(|svc| svc.completed_init)
        .map(|svc| svc.id.as_str())
        .collect();
    let targets: Vec<String> = match &options.service {
        Some(svc) => vec![svc.clone()],
        None => {
            if freeze {
                state
                    .service_order
                    .iter()
                    .rev()
                    .filter(|id| !completed_init_ids.contains(id.as_str()))
                    .cloned()
                    .collect()
            } else {
                state
                    .service_order
                    .iter()
                    .filter(|id| !completed_init_ids.contains(id.as_str()))
                    .cloned()
                    .collect()
            }
        }
    };

    let mut results = Vec::with_capacity(targets.len());
    for id in targets {
        if freeze {
            let res = session
                .container_freeze(&id)
                .map_err(|source| VmmError::Protocol {
                    context: "freezing stack service container",
                    source,
                })?;
            results.push(StackServiceToggleResult {
                id: res.id,
                frozen: res.frozen,
                elapsed_us: res.elapsed_us,
            });
        } else {
            let res = session
                .container_thaw(&id)
                .map_err(|source| VmmError::Protocol {
                    context: "thawing stack service container",
                    source,
                })?;
            results.push(StackServiceToggleResult {
                id: res.id,
                frozen: res.frozen,
                elapsed_us: res.elapsed_us,
            });
        }
    }

    Ok(StackToggleReport {
        action: if freeze {
            "freeze".to_owned()
        } else {
            "thaw".to_owned()
        },
        services: results,
    })
}

/// Freeze one service (or all stack services) via cgroup v2 `ContainerFreeze`.
pub fn stack_freeze(options: &StackServiceToggleOptions) -> Result<StackToggleReport, VmmError> {
    toggle_stack_services(options, true)
}

/// Thaw one frozen service (or all stack services) via cgroup v2 `ContainerThaw`.
pub fn stack_thaw(options: &StackServiceToggleOptions) -> Result<StackToggleReport, VmmError> {
    toggle_stack_services(options, false)
}

/// Stop and restart one service (or all stack services in topological wave order)
/// inside the already-running microVM session without rebooting the VM or port-proxy.
///
/// `timeout` is enforced as a single aggregate deadline across all restarted waves.
pub fn restart_stack_session(
    session: &mut Session<'_>,
    manifest: &StackManifest,
    forwards: &[BoundForward],
    service: Option<&str>,
    timeout: Duration,
) -> Result<Vec<StackServiceState>, VmmError> {
    let mut restarted = Vec::new();
    restart_stack_session_until(
        session,
        None,
        manifest,
        forwards,
        service,
        timeout,
        None,
        &mut |_| Ok(()),
        &mut restarted,
    )?;
    Ok(restarted)
}

fn remaining_budget(
    deadline: Instant,
    stage: &'static str,
    detail: &str,
) -> Result<Duration, VmmError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| VmmError::supervisor(stage, detail))
}

fn stop_if_present(
    session: &mut Session<'_>,
    service: &StackServiceSpec,
    stop_signal: ContainerStopSignal,
    deadline: Instant,
) -> Result<(), VmmError> {
    let service_id = service.id.as_str();
    let remaining = remaining_budget(
        deadline,
        "stack_restart",
        &format!("restart timed out before stopping service '{service_id}'"),
    )?;
    let grace_ms = service.stop_grace(remaining);
    session.set_timeout(remaining);
    let result = if stop_signal != ContainerStopSignal::Term
        && session.has_capability(CAP_CONTAINER | CAP_CONTAINER_PERSIST | CAP_CONTAINER_STOP_SIGNAL)
    {
        session.container_stop_keep_state_with_signal(service_id, grace_ms, stop_signal)
    } else {
        session.container_stop_keep_state(service_id, grace_ms)
    };
    match result {
        Ok(
            hack_vm_protocol::client::ContainerStopKeepStateOutcome::Stopped(_)
            | hack_vm_protocol::client::ContainerStopKeepStateOutcome::Absent,
        ) => Ok(()),
        Ok(hack_vm_protocol::client::ContainerStopKeepStateOutcome::Conflict) => {
            Err(VmmError::supervisor(
                "stack_restart",
                format!(
                    "service '{service_id}' failed to stop cleanly while preserving writable state (conflict)"
                ),
            ))
        }
        Err(source) => Err(VmmError::Protocol {
            context: "stopping stack service container for restart",
            source,
        }),
    }
}

struct DownStopPlan {
    order: Vec<String>,
    signals: BTreeMap<String, ContainerStopSignal>,
    manifest: Option<StackManifest>,
}

impl DownStopPlan {
    fn dag(&self) -> Option<(&StackManifest, Vec<usize>)> {
        let manifest = self.manifest.as_ref()?;
        let known: BTreeSet<&str> = self.order.iter().map(String::as_str).collect();
        let targets: Vec<_> = topological_service_waves(&manifest.services)
            .ok()?
            .into_iter()
            .flatten()
            .filter(|&idx| known.contains(manifest.services[idx].id.as_str()))
            .collect();
        (targets.len() == known.len()).then_some((manifest, targets))
    }

    fn rpc_timeout(&self, remaining: Duration) -> Duration {
        // Give an explicit long stop window the same two seconds of RPC
        // headroom as the default. Never extend the caller's total budget.
        let longest = self
            .manifest
            .iter()
            .flat_map(|m| &m.services)
            .filter_map(|s| s.stop_grace_ms)
            .max()
            .unwrap_or(0)
            .max(DEFAULT_CONTAINER_STOP_GRACE_MS);
        remaining.min(Duration::from_millis(u64::from(longest)) + STOP_RPC_HEADROOM)
    }
}

fn resolve_down_stop_plan(state_dir: &Path, state: &StackState) -> DownStopPlan {
    let mut signals = BTreeMap::new();
    let mut order = state.service_order.clone();
    // Recover configured signals (and topological service order for provisional startup states
    // where `service_order` has not been published yet) from the digest-verified admitted
    // manifest first so even interrupted bootstrap or partial restart preserves OCI stop signals.
    let manifest =
        private_input::stop_plan(state_dir, state.admitted_manifest_sha256.as_deref()).ok();
    if let Some(manifest) = &manifest {
        if order.is_empty() {
            order = topological_service_order(&manifest.services)
                .map(|idxs| {
                    idxs.into_iter()
                        .map(|idx| manifest.services[idx].id.clone())
                        .collect()
                })
                .unwrap_or_else(|_| manifest.services.iter().map(|s| s.id.clone()).collect());
        }
        for svc in &manifest.services {
            if let Ok(sig) = svc.resolved_stop_signal()
                && sig != ContainerStopSignal::Term
            {
                signals.insert(svc.id.clone(), sig);
            }
        }
    }
    for svc in &state.services {
        if let Some(sig) = svc
            .stop_signal
            .as_deref()
            .and_then(ContainerStopSignal::parse_oci_name)
        {
            signals.insert(svc.id.clone(), sig);
        }
    }
    DownStopPlan {
        order,
        signals,
        manifest,
    }
}

fn stop_services_for_down(
    session: &mut Session<'_>,
    plan: &DownStopPlan,
    timeout: Duration,
    purpose: DownPurpose,
) -> DownOutcome {
    let deadline = Instant::now() + timeout;
    let mut outcome = DownOutcome::default();
    let mut attempted = BTreeSet::new();
    for id in plan.order.iter().rev() {
        if !attempted.insert(id) {
            continue;
        }
        let remaining = plan.rpc_timeout(deadline.saturating_duration_since(Instant::now()));
        if remaining.as_millis() == 0 {
            break;
        }
        session.set_timeout(remaining);
        let grace_ms = plan
            .manifest
            .as_ref()
            .and_then(|m| m.services.iter().find(|s| &s.id == id))
            .map_or_else(
                || bounded_stop_grace(DEFAULT_CONTAINER_STOP_GRACE_MS, remaining),
                |s| s.stop_grace(remaining),
            );
        let sig = plan
            .signals
            .get(id.as_str())
            .copied()
            .unwrap_or(ContainerStopSignal::Term);
        if let Some(receipt) = purpose.stop(session, id, sig, grace_ms, remaining) {
            outcome.record(id, receipt);
        }
    }
    outcome
}

impl DownPurpose {
    /// Choose exactly one request before dispatch. A failed reply can mean
    /// the stop already took effect, so never fall back after sending it.
    fn stop(
        self,
        session: &mut Session<'_>,
        id: &str,
        signal: ContainerStopSignal,
        grace_ms: u32,
        budget: Duration,
    ) -> Option<StopReceipt> {
        if self == Self::Project
            && session.has_capability(
                CAP_CONTAINER | CAP_CONTAINER_STOP_SIGNAL | CAP_CONTAINER_STOP_REPORT,
            )
        {
            let report = session.container_stop_report(id, grace_ms, signal).ok()?;
            return Some(StopReceipt::reported(
                report.kill_timeout_ms,
                grace_ms,
                budget,
            ));
        }
        stop_container_for_down(session, id, signal, grace_ms).then_some(StopReceipt {
            kill_timeout_ms: None,
        })
    }
}

fn stop_container_for_down(
    session: &mut Session<'_>,
    service_id: &str,
    stop_signal: ContainerStopSignal,
    grace_ms: u32,
) -> bool {
    if stop_signal != ContainerStopSignal::Term
        && session.has_capability(CAP_CONTAINER | CAP_CONTAINER_STOP_SIGNAL)
    {
        session
            .container_stop_with_signal(service_id, grace_ms, stop_signal)
            .is_ok()
    } else {
        session.container_stop(service_id, grace_ms).is_ok()
    }
}

#[allow(clippy::too_many_arguments)]
fn restart_stack_session_until(
    session: &mut Session<'_>,
    agent_sock: Option<&Path>,
    manifest: &StackManifest,
    forwards: &[BoundForward],
    service: Option<&str>,
    timeout: Duration,
    interrupted: Option<&AtomicBool>,
    on_stopped: &mut impl FnMut(&[String]) -> Result<(), VmmError>,
    restarted: &mut Vec<StackServiceState>,
) -> Result<(), VmmError> {
    let required = CAP_CONTAINER | CAP_CONTAINER_PERSIST;
    if !session.has_capability(required) {
        return Err(VmmError::MissingCapability {
            required,
            negotiated: session.capabilities,
        });
    }
    let deadline = Instant::now() + timeout;

    let target_indices: Vec<usize> = if let Some(target_id) = service {
        validate_service_id(target_id)?;
        let Some(idx) = manifest.services.iter().position(|s| s.id == target_id) else {
            return Err(VmmError::invalid_input(
                "service",
                format!(
                    "service '{target_id}' is not declared in stack '{}'",
                    manifest.name
                ),
            ));
        };
        vec![idx]
    } else {
        topological_service_waves(&manifest.services)?
            .into_iter()
            .flatten()
            .collect()
    };

    // Prevalidate every targeted service's stop_signal, mounts, and required capabilities
    // before stopping any container.
    let mut needs_init = false;
    let mut needs_mounts = false;
    let mut needs_config = false;
    let mut needs_health_timing = false;
    let has_config_cap =
        session.has_capability(CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_CONFIG);
    for &idx in &target_indices {
        let svc = &manifest.services[idx];
        let _ = svc.resolved_stop_signal()?;
        validate_service_health_timing_budget(svc, timeout)?;
        validate_service_mounts(svc, &manifest.shares)?;
        validate_service_user_and_hosts(svc, manifest)?;
        if has_config_cap {
            validate_service_hosts_mount_conflict(svc, &effective_service_hosts(manifest, svc))?;
        }
        if svc.init {
            needs_init = true;
        }
        if !svc.mounts.is_empty() {
            needs_mounts = true;
        }
        if svc.user.is_some() || !svc.hosts.is_empty() {
            needs_config = true;
        }
        if svc.health_exec_argv.is_some() && svc.health_timing.is_some() {
            needs_health_timing = true;
        }
    }
    if needs_init {
        let required_init = CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_INIT;
        if !session.has_capability(required_init) {
            return Err(VmmError::MissingCapability {
                required: required_init,
                negotiated: session.capabilities,
            });
        }
    }
    if needs_mounts {
        let required_mounts = CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_MOUNTS;
        if !session.has_capability(required_mounts) {
            return Err(VmmError::MissingCapability {
                required: required_mounts,
                negotiated: session.capabilities,
            });
        }
    }
    if needs_config {
        let required_cfg = CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_CONFIG;
        if !session.has_capability(required_cfg) {
            return Err(VmmError::MissingCapability {
                required: required_cfg,
                negotiated: session.capabilities,
            });
        }
    }
    if needs_health_timing {
        let required_health = CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING;
        if !session.has_capability(required_health) {
            return Err(VmmError::MissingCapability {
                required: required_health,
                negotiated: session.capabilities,
            });
        }
    }

    let peers = agent_sock.map(DagPeers::new);
    // Stop target services in reverse dependency order before restarting.
    let mut stopped_ids = Vec::new();
    if let Err(err) = run_dag_stop_keep_state(
        session,
        peers.as_ref(),
        manifest,
        &target_indices,
        deadline,
        interrupted,
        &mut stopped_ids,
    ) {
        if !stopped_ids.is_empty() {
            let _ = on_stopped(&stopped_ids);
        }
        return Err(err);
    }
    on_stopped(&stopped_ids)?;

    // Restart target services in forward dependency order, reusing live VM, shares,
    // existing AF_VSOCK TCP forwards, and any recent idle peer connections.
    run_dag_start(
        session,
        peers.as_ref(),
        manifest,
        &target_indices,
        forwards,
        false,
        "stack_restart",
        "restarting stack service container",
        deadline,
        interrupted,
        restarted,
    )
}

/// Restart one service (or all stack services) in-place inside a running direct microVM stack.
///
/// Reuses the live VM worker, VirtioFS mounts, and `AF_VSOCK` TCP forwards without rebooting.
/// `options.timeout` is enforced as a single aggregate deadline across all restarted waves.
pub fn stack_restart(options: &StackRestartOptions) -> Result<StackRestartReport, VmmError> {
    restart_admitted(options, || Ok(None))
}

/// The frontend resupplies the private configuration. Never replay a stop
/// record as a launch manifest, even when the service list looks identical.
pub fn stack_restart_from_stdin(
    options: &StackRestartOptions,
) -> Result<StackRestartReport, VmmError> {
    restart_admitted(options, || {
        private_input::read(std::io::stdin().lock(), &options.state_dir).map(Some)
    })
}

fn restart_admitted(
    options: &StackRestartOptions,
    read_input: impl FnOnce() -> Result<Option<StackManifest>, VmmError>,
) -> Result<StackRestartReport, VmmError> {
    let started_at = Instant::now();
    let _ = validate_absolute_host_path("state_dir", &options.state_dir)?;
    if let Some(ref svc) = options.service {
        validate_service_id(svc)?;
    }
    if options.timeout.is_zero() {
        return Err(VmmError::invalid_input(
            "timeout",
            "timeout must be greater than zero",
        ));
    }

    let input = read_input()?;
    let interrupt_guard = StartupInterruptGuard::install();
    if interrupt_guard.is_interrupted() {
        return Err(VmmError::supervisor(
            "stack_restart",
            "interrupted before acquiring stack lock",
        ));
    }

    let _lock = DirectoryLock::acquire(&options.state_dir, ".stack.lock")?;
    let mut state = require_live_stack_state(&options.state_dir)?;
    if state.is_provisional() {
        return Err(VmmError::supervisor(
            "stack_restart",
            format!(
                "stack '{}' startup is incomplete (provisional state); run down or up first",
                state.name
            ),
        ));
    }

    let manifest = private_input::restart_plan(
        &options.state_dir,
        state.admitted_manifest_sha256.as_deref(),
        input,
    )?;
    if manifest.name != state.name {
        return Err(VmmError::supervisor(
            "stack_restart",
            format!(
                "persisted manifest name '{}' does not match running stack '{}'",
                manifest.name, state.name
            ),
        ));
    }

    let deadline = started_at + options.timeout;
    let connect_budget = remaining_budget(
        deadline,
        "stack_restart",
        "restart timed out before connecting to stack agent",
    )?;
    let stream = connect_ready_agent(&state.agent_sock, connect_budget)?;
    let handshake_budget = remaining_budget(
        deadline,
        "stack_restart",
        "restart timed out during stack agent handshake",
    )?;
    let mut session =
        Session::ready(&stream, handshake_budget).map_err(|source| VmmError::Protocol {
            context: "connecting to stack agent for restart",
            source,
        })?;
    state.check_guest(&session)?;
    if state.is_unbound() {
        // The worker, proxy and guest are all proven now, in this boot.
        state.host_boot_id = host_boot_id()?;
    }
    let state_path = options.state_dir.join("stack-state.json");
    let agent_sock = state.agent_sock.clone();
    let forwards = state.forwards.clone();
    let mut restarted = Vec::new();
    let restart_budget = remaining_budget(
        deadline,
        "stack_restart",
        "restart timed out before stopping stack services",
    )?;
    let outcome = restart_stack_session_until(
        &mut session,
        Some(&agent_sock),
        &manifest,
        &forwards,
        options.service.as_deref(),
        restart_budget,
        Some(interrupt_guard.flag()),
        &mut |stopped_ids| {
            // Persist removal of stopped targets immediately so a crash or partial restart
            // failure never leaves stale old PIDs in stack-state.json.
            state
                .services
                .retain(|s| !stopped_ids.iter().any(|id| id == &s.id));
            write_atomic_json_file(&state_path, &state, 0o600)
        },
        &mut restarted,
    );

    finish_restart_persistence_and_reclaim(
        &mut state,
        &state_path,
        &restarted,
        options.service.is_none(),
        outcome,
        deadline,
        interrupt_guard.flag(),
    )?;

    Ok(StackRestartReport {
        name: state.name,
        state_dir: options.state_dir.clone(),
        services: restarted,
        elapsed_ms: started_at.elapsed().as_secs_f64() * 1000.0,
    })
}

fn finish_restart_persistence_and_reclaim(
    state: &mut StackState,
    state_path: &Path,
    restarted: &[StackServiceState],
    full_restart: bool,
    outcome: Result<(), VmmError>,
    deadline: Instant,
    interrupted: &AtomicBool,
) -> Result<(), VmmError> {
    // Record every service that actually completed restart+readiness (even on partial failure)
    // while leaving unstarted targets omitted from `state.services`.
    for updated in restarted {
        if let Some(slot) = state.services.iter_mut().find(|s| s.id == updated.id) {
            *slot = updated.clone();
        } else {
            state.services.push(updated.clone());
        }
    }
    if outcome.is_ok() && full_restart {
        state.service_order = restarted.iter().map(|s| s.id.clone()).collect();
    }
    // Persist the actual restarted state before running synchronous balloon reclaim so an
    // interruption or crash during reclaim never loses restarted container ownership on disk.
    let write_res = write_atomic_json_file(state_path, state, 0o600);
    outcome?;
    write_res?;

    if stack_hint_free_enabled()
        && let Some(remaining) = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
    {
        let _ = hint_free_pages_on_control_socket(&state.control_sock, remaining);
    }
    if interrupted.load(Ordering::SeqCst) {
        return Err(VmmError::supervisor(
            "stack_restart",
            "interrupted while reclaiming free guest pages after stack restart",
        ));
    }
    Ok(())
}

/// Stop all stack services, TCP forwards, guest VM, and detached port-proxy cleanly (idempotent).
pub fn stack_down(options: &StackDownOptions) -> Result<StackDownReport, VmmError> {
    let _ = validate_absolute_host_path("state_dir", &options.state_dir)?;
    if !options.state_dir.exists() {
        return Ok(StackDownReport {
            name: None,
            stopped: true,
            was_running: false,
            graceful: true,
            containers_stopped: Vec::new(),
            kill_timeouts: Vec::new(),
            forwards_stopped: Vec::new(),
            worker_pid: None,
            proxy_pid: None,
        });
    }
    let _lock = DirectoryLock::acquire(&options.state_dir, ".stack.lock")?;
    stack_down_locked(&options.state_dir, options.timeout, DownPurpose::Project)
}

fn confirm_recorded_exit(
    stack_name: &str,
    process: &str,
    pid: Option<u32>,
    start_token: Option<u64>,
    inspect: impl FnOnce(u32, u64) -> VerifiedProcessState,
) -> Result<(), VmmError> {
    let Some(pid) = pid else {
        return Ok(());
    };
    let tok = start_token.unwrap_or(0);
    match inspect(pid, tok) {
        VerifiedProcessState::ExitedOrReplaced => Ok(()),
        VerifiedProcessState::Alive => Err(VmmError::supervisor(
            "stack_down",
            format!(
                "stack '{stack_name}' {process} (pid={pid}) remained alive after termination; preserving ownership state"
            ),
        )),
        VerifiedProcessState::Unknown => Err(VmmError::supervisor(
            "stack_down",
            format!(
                "stack '{stack_name}' {process} (pid={pid}) identity could not be confirmed exited; preserving ownership state"
            ),
        )),
    }
}

fn down_guest_changed() -> VmmError {
    VmmError::supervisor(
        "stack_down",
        "the live guest identity changed. Ownership state was retained",
    )
}

/// Ensure a teardown primary session is still idle/usable before issuing follow-up forward
/// cleanup and guest shutdown. If an earlier RPC retired or closed `session`, reconnect to
/// `agent_sock` and adopt the replacement only when `(boot, incarnation)` matches.
fn recover_down_session_if_needed(
    session: &mut Session<'static>,
    agent_sock: &Path,
    rpc_timeout: Duration,
) -> Result<bool, VmmError> {
    if session.is_idle() {
        session.set_timeout(rpc_timeout);
        return Ok(true);
    }
    let Ok(stream) = connect_ready_agent(agent_sock, rpc_timeout) else {
        return Ok(false);
    };
    let Ok(mut fresh) = Session::ready_owned(stream, rpc_timeout) else {
        return Ok(false);
    };
    if fresh.boot != session.boot || fresh.incarnation != session.incarnation {
        return Err(down_guest_changed());
    }
    fresh.set_timeout(rpc_timeout);
    *session = fresh;
    Ok(true)
}

fn stack_down_locked(
    state_dir: &Path,
    timeout: Duration,
    purpose: DownPurpose,
) -> Result<StackDownReport, VmmError> {
    let Some(mut state) = load_stack_state_opt(state_dir)? else {
        sockets::clean(state_dir, &[], true)?;
        return Ok(StackDownReport {
            name: None,
            stopped: true,
            was_running: false,
            graceful: true,
            containers_stopped: Vec::new(),
            kill_timeouts: Vec::new(),
            forwards_stopped: Vec::new(),
            worker_pid: None,
            proxy_pid: None,
        });
    };

    // Know both states before either process is stopped.
    state.settle_untimed_proxy()?;
    let (worker_alive, proxy_alive) = state.live_processes()?;

    let rpc_timeout = timeout.min(Duration::from_secs(5));
    // Check the actual stop session before signalling the proxy, even for a
    // timed worker. No reply still permits host recovery. A different guest
    // must never receive a legacy stop, a forward close or a shutdown.
    let identified = if worker_alive && sockets::available(state_dir)? {
        connect_ready_agent(&state.agent_sock, rpc_timeout)
            .ok()
            .and_then(|stream| Session::ready_owned(stream, rpc_timeout).ok())
    } else {
        None
    };
    if let Some(session) = &identified {
        state.check_guest(session)?;
        if (!state.boot_uuid.is_empty() && session.boot != state.boot_uuid)
            || (!state.incarnation_uuid.is_empty() && session.incarnation != state.incarnation_uuid)
        {
            return Err(down_guest_changed());
        }
    }

    // Start verified host port-proxy shutdown on a helper thread so proxy exit can overlap with
    // guest container teardown. Joined via RAII guard before state cleanup or any error return,
    // and re-verified dead before deleting ownership state files.
    struct ProxyStopJoinGuard(Option<thread::JoinHandle<()>>);
    impl ProxyStopJoinGuard {
        fn join(&mut self) -> Result<(), VmmError> {
            if let Some(handle) = self.0.take() {
                handle.join().map_err(|_| {
                    VmmError::supervisor("stack_down", "port-proxy teardown helper thread panicked")
                })?;
            }
            Ok(())
        }
    }
    impl Drop for ProxyStopJoinGuard {
        fn drop(&mut self) {
            let _ = self.join();
        }
    }

    let mut proxy_stop_guard = if let (Some(pid), Some(tok)) =
        (state.proxy_pid, state.proxy_start_token)
        && proxy_alive
    {
        match thread::Builder::new()
            .name("stack-proxy-stop".to_owned())
            .spawn(move || {
                // Port-proxy waits for SIGTERM, so terminate immediately with 0s pre-signal grace.
                let _ = wait_or_terminate_verified_process(pid, tok, Duration::ZERO);
            }) {
            Ok(handle) => ProxyStopJoinGuard(Some(handle)),
            Err(_) => {
                // Fallback synchronously if thread spawn fails under resource pressure.
                let _ = wait_or_terminate_verified_process(pid, tok, Duration::ZERO);
                ProxyStopJoinGuard(None)
            }
        }
    } else {
        ProxyStopJoinGuard(None)
    };

    let mut down = DownOutcome::default();
    let mut forwards_stopped = Vec::new();
    let mut shutdown_requested = false;

    if let Some(mut session) = identified {
        if session.has_capability(CAP_CONTAINER) {
            let plan = resolve_down_stop_plan(state_dir, &state);
            // Stop services in reverse dependency order concurrently without coarse wave
            // barriers when the digest-verified admitted manifest covers every recorded
            // service; strict chains stay on the primary session, and missing/unverified
            // manifests fall back to sequential reverse-order stops.
            // Only a complete, checked identity can carry a timeout report.
            let purpose = if state.is_provisional() || state.incarnation_uuid.is_empty() {
                DownPurpose::Recovery
            } else {
                purpose
            };
            down = if let Some((manifest, target_indices)) = plan.dag() {
                run_dag_stop_down(
                    &mut session,
                    &state.agent_sock,
                    manifest,
                    &target_indices,
                    &plan.signals,
                    timeout,
                    plan.rpc_timeout(timeout),
                    purpose,
                )
            } else {
                stop_services_for_down(&mut session, &plan, timeout, purpose)
            };
        }
        if down.identity_mismatch {
            return Err(down_guest_changed());
        }
        if recover_down_session_if_needed(&mut session, &state.agent_sock, rpc_timeout)? {
            if session.has_capability(CAP_SOCKETS) {
                for fwd in &state.forwards {
                    if session.tcp_forward_stop(fwd.vsock_port).is_ok() {
                        forwards_stopped.push(fwd.vsock_port);
                    }
                }
            }
            if session.has_capability(CAP_POWER) {
                // A late or failed reply still means the guest may be syncing its
                // disks, so the worker keeps the full grace below.
                let _ = session.shutdown(true);
                shutdown_requested = true;
            }
        }
    }

    let mut graceful = true;
    if worker_alive {
        let grace = if shutdown_requested {
            timeout
        } else {
            Duration::ZERO
        };
        if state.worker_start_token != 0 {
            graceful = wait_or_terminate_verified_process(
                state.worker_pid,
                state.worker_start_token,
                grace,
            );
        } else {
            let wait_budget = if shutdown_requested {
                timeout
            } else {
                timeout.min(Duration::from_millis(250))
            };
            if !wait_for_unverified_worker_exit(state.worker_pid, &state.agent_sock, wait_budget) {
                let _ = proxy_stop_guard.join();
                return Err(VmmError::supervisor(
                    "stack_down",
                    format!(
                        "stack '{}' worker (pid={}) is still holding '{}' without a verified start token; refusing unverified kill",
                        state.name,
                        state.worker_pid,
                        state.agent_sock.display()
                    ),
                ));
            }
            graceful = shutdown_requested;
        }
    }
    // Join the proxy teardown thread, surface any panic, and confirm any recorded proxy
    // ownership is definitively exited/replaced (never Unknown or Alive) before deleting state.
    proxy_stop_guard.join()?;
    // The termination budget can expire while a worker is stuck in the kernel.
    // Its record is the only proof of ownership that a later stop can use. Check
    // a worker that looked absent too, since its identity may be unreadable. One
    // without a start token was already handled above.
    if state.worker_start_token != 0 {
        confirm_recorded_exit(
            &state.name,
            "VM worker",
            Some(state.worker_pid),
            Some(state.worker_start_token),
            settled_process_state,
        )?;
    }
    confirm_recorded_exit(
        &state.name,
        "port-proxy",
        state.proxy_pid,
        state.proxy_start_token,
        settled_process_state,
    )?;

    let fwd_socks: Vec<PathBuf> = state
        .forwards
        .iter()
        .map(|f| f.host_socket_path.clone())
        .collect();
    let _ = fs::remove_file(state_dir.join("stack-state.json"));
    let _ = fs::remove_file(state_dir.join(ADMITTED_MANIFEST_FILE));
    let _ = fs::remove_file(state_dir.join("proxy-ready.json"));
    // Preserve `proxy-spec.json` (like `vm-config.json`) so repeated `stack up` skips
    // redundant APFS `fsync` via `write_atomic_json_file_if_changed` when forwards match.
    sockets::clean(state_dir, &fwd_socks, true)?;

    down.kill_timeouts
        .sort_unstable_by(|a, b| a.service.cmp(&b.service));
    Ok(StackDownReport {
        name: Some(state.name),
        stopped: true,
        was_running: worker_alive || proxy_alive,
        graceful,
        containers_stopped: down.containers_stopped,
        kill_timeouts: down.kill_timeouts,
        forwards_stopped,
        worker_pid: worker_alive.then_some(state.worker_pid),
        proxy_pid: proxy_alive.then_some(state.proxy_pid).flatten(),
    })
}

/// Re-export default max output bytes for CLI callers.
pub const DEFAULT_STACK_EXEC_MAX_OUTPUT_BYTES: u32 = DEFAULT_CONTAINER_MAX_OUTPUT_BYTES;

#[cfg(test)]
mod tests {
    mod stack_sockets;
    mod startup_rollback;

    use super::*;
    use crate::machine::{ProcessTokenProbe, identify_process_from_probe};
    use crate::{krun::KrunCallRecord, live_boot::run_configured_worker};
    use hack_vm_agent::{
        Agent,
        bootstrap::BootstrapOps,
        container::{
            ContainerExecInput, ContainerExecOutcome, ContainerFreezeOutcome, ContainerOps,
            ContainerRunInput, ContainerRunOutcome, ContainerStartGenOutcome, ContainerStartInput,
            ContainerStartOutcome, ContainerStopOutcome,
            ContainerWaitOutcome as AgentContainerWaitOutcome, ContainerWaitReadyInput,
            ContainerWaitReadyOutcome as AgentContainerWaitReadyOutcome,
        },
        port_forward::{PortForwardHandle, PortForwardOps},
        serve_listener,
        system::SystemOps,
    };
    use hack_vm_protocol::ContainerSummary;
    use std::{
        net::Shutdown,
        os::unix::net::UnixListener,
        process::Stdio,
        sync::{Mutex, atomic::AtomicU64},
    };

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn short_temp_dir(prefix: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/{prefix}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_manifest() -> StackManifest {
        StackManifest {
            name: "demo-stack".to_owned(),
            internet: false,
            cpus: 2,
            memory_mib: 512,
            rootfs: Some(PathBuf::from("/tmp/rootfs")),
            agent: None,
            owner_token: None,
            disks: vec![
                StackDiskSpec {
                    id: "layer-db".to_owned(),
                    path: PathBuf::from("/tmp/db.erofs"),
                    format: DiskFormat::Raw,
                    read_only: true,
                },
                StackDiskSpec {
                    id: "layer-api".to_owned(),
                    path: PathBuf::from("/tmp/api.erofs"),
                    format: DiskFormat::Raw,
                    read_only: true,
                },
            ],
            shares: vec![StackShareSpec {
                tag: "code".to_owned(),
                host_path: PathBuf::from("/tmp/src"),
                guest_path: "/workspace".to_owned(),
                readonly: false,
                hot_reload_root: None,
            }],
            services: vec![
                StackServiceSpec {
                    id: "api".to_owned(),
                    erofs_devices: vec!["/dev/vdb".to_owned()],
                    argv: vec![
                        "/usr/bin/api".to_owned(),
                        "--port".to_owned(),
                        "8080".to_owned(),
                    ],
                    env: vec!["RUST_LOG=info".to_owned()],
                    workdir: "/app".to_owned(),
                    memory_max_mib: Some(128),
                    depends_on: vec!["db".to_owned()],
                    ports: vec![StackServicePort {
                        host_port: 0,
                        guest_port: 8080,
                        vsock_port: None,
                    }],
                    health_http_path: Some(StackHttpProbe::Legacy("/healthz".to_owned())),
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
                StackServiceSpec {
                    id: "db".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["/usr/bin/db".to_owned()],
                    env: vec!["DB_MODE=local".to_owned()],
                    workdir: "/".to_owned(),
                    memory_max_mib: Some(256),
                    depends_on: vec![],
                    ports: vec![StackServicePort {
                        host_port: 15432,
                        guest_port: 5432,
                        vsock_port: Some(6010),
                    }],
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
            ],
        }
    }

    #[test]
    fn private_restart_binds_stop_grace_and_accepts_legacy_records() {
        let dir = short_temp_dir("hv-grace");
        let mut manifest = sample_manifest();
        let raw = serde_json::to_string(&manifest).unwrap();
        assert!(!raw.contains("stop_grace_ms"));
        for ms in [None, Some(0), Some(10_000), Some(60_000)] {
            manifest.services[0].stop_grace_ms = ms;
            manifest.validate(&dir).unwrap();
            let digest = private_input::persist(&dir, &manifest).unwrap();
            let restart = |m| private_input::restart_plan(&dir, Some(&digest), Some(m));
            assert_eq!(restart(manifest.clone()).unwrap(), manifest);
            let verified = private_input::stop_plan(&dir, Some(&digest)).unwrap();
            assert_eq!(verified.services[0].stop_grace_ms, ms);
            let id = verified.services[0].id.clone();
            let plan = DownStopPlan {
                order: vec![id],
                signals: BTreeMap::new(),
                manifest: Some(verified),
            };
            assert_eq!(plan.dag().unwrap().1, [0]);
            assert_eq!(
                plan.rpc_timeout(Duration::from_secs(1)),
                Duration::from_secs(1)
            );
            assert_eq!(
                plan.rpc_timeout(Duration::from_secs(80)).as_millis(),
                u128::from(ms.unwrap_or(0).max(DEFAULT_CONTAINER_STOP_GRACE_MS) + 2_000)
            );
            let mut changed = manifest.clone();
            changed.services[0].stop_grace_ms = Some(1_500);
            assert!(restart(changed).is_err());
        }
        manifest.services[0].stop_grace_ms = Some(60_001);
        assert!(manifest.validate(&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn private_restart_accepts_a_stack_admitted_before_hot_reload_roots() {
        let dir = short_temp_dir("hv-reload");
        let before = sample_manifest();
        assert!(
            !serde_json::to_string(&before)
                .unwrap()
                .contains("hot_reload")
        );
        let digest = private_input::persist(&dir, &before).unwrap();
        let mut after = before;
        after.shares[0].hot_reload_root = Some("/tmp".into());
        after.validate(&dir).unwrap();
        let restart = |m| private_input::restart_plan(&dir, Some(&digest), Some(m));
        assert_eq!(restart(after.clone()).unwrap(), after);
        after.shares[0].host_path = "/tmp/other".into();
        assert!(restart(after.clone()).is_err());
        after.shares[0].hot_reload_root = Some("/tmp/src".into());
        assert!(after.validate(&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    /// Serve the agent protocol on `socket` and forward every invalidated path.
    fn record_invalidations(
        listener: UnixListener,
        tx: mpsc::Sender<(String, String)>,
        stop: mpsc::Receiver<()>,
    ) {
        use hack_vm_protocol::{
            ALL_CAPABILITIES, MAX_FRAME, MAX_JOBS, Request, Response, VERSION, read_frame,
            write_frame,
        };
        listener.set_nonblocking(true).unwrap();
        loop {
            let (mut stream, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if matches!(
                        stop.recv_timeout(Duration::from_millis(5)),
                        Err(RecvTimeoutError::Timeout)
                    ) {
                        continue;
                    }
                    return;
                }
                Err(error) => panic!("mock agent accept: {error}"),
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            while let Ok(frame) = read_frame::<Request>(&mut stream) {
                let reply = match frame.message {
                    Request::Hello { .. } => Response::Welcome {
                        version: VERSION,
                        capabilities: ALL_CAPABILITIES,
                        max_frame: MAX_FRAME as u32,
                        max_jobs: MAX_JOBS,
                        output_retention: 65536,
                        boot: "12345678-0000-4000-a000-000000000001".into(),
                        incarnation: "12345678-0000-4000-a000-000000000002".into(),
                    },
                    Request::InvalidatePaths { mount_tag, paths } => {
                        let count = paths.len() as u32;
                        for path in paths {
                            let _ = tx.send((mount_tag.clone(), path));
                        }
                        Response::Invalidated { count }
                    }
                    _ => Response::Ack {},
                };
                if write_frame(&mut stream, frame.channel, true, &reply).is_err() {
                    break;
                }
            }
        }
    }

    #[test]
    fn stack_worker_reports_host_edits_in_every_source_share_but_not_volumes() {
        let dir = fs::canonicalize(short_temp_dir("hv-watch")).unwrap();
        let project = dir.join("project");
        let volume = dir.join("volume");
        fs::create_dir_all(project.join(".hack")).unwrap();
        fs::create_dir_all(project.join("src/generated")).unwrap();
        fs::create_dir_all(&volume).unwrap();
        // Rules belong to the project even though `src` is a separate share.
        fs::write(project.join(".hack/hot-reload-ignore"), "/src/generated\n").unwrap();
        fs::write(project.join("src/app.ts"), "one").unwrap();

        let mut manifest = sample_manifest();
        manifest.shares = [
            ("h0", &project, false, true),
            ("h1", &project.join("src"), true, true),
            ("h2", &volume, false, false),
        ]
        .map(|(tag, host_path, readonly, source)| StackShareSpec {
            tag: tag.into(),
            host_path: host_path.clone(),
            guest_path: format!("/mnt/shares/{tag}"),
            readonly,
            hot_reload_root: source.then(|| project.clone()),
        })
        .into();
        let (config, _) = build_stack_vm_config(&manifest, &dir, Path::new("/tmp/rootfs")).unwrap();
        let listener = UnixListener::bind(dir.join("agent.sock")).unwrap();

        let api = crate::krun::MockKrunApi::new();
        thread::scope(|scope| {
            // The listener must close before the socket directory is removed.
            // Unwinding also drops both senders and joins both scoped threads.
            let (recording, stop) = mpsc::channel();
            let (tx, events) = mpsc::channel();
            scope.spawn(move || record_invalidations(listener, tx, stop));
            // Dropping `running` ends the VM, also when an assertion below fails.
            let (running, stopped) = std::sync::mpsc::channel();
            api.run_until_disconnected(stopped);
            let worker = scope.spawn(|| run_configured_worker(&api, &config, None));
            let entered = |call: &KrunCallRecord| matches!(call, KrunCallRecord::StartEnter { .. });
            while !api.calls().iter().any(entered) {
                assert!(
                    !worker.is_finished(),
                    "the worker stopped before the VM ran"
                );
                thread::sleep(Duration::from_millis(5));
            }
            let edit = |save: &dyn Fn()| {
                while events.try_recv().is_ok() {}
                fs::write(volume.join("row"), "guest data").unwrap();
                fs::write(project.join("src/generated/api.ts"), "skipped").unwrap();
                save();
                let mut seen = BTreeSet::new();
                let mut wait = |path: &str| {
                    let expected = [("h0", format!("src/{path}")), ("h1", path.to_owned())]
                        .map(|(tag, path)| (tag.to_owned(), path));
                    while !expected.iter().all(|event| seen.contains(event)) {
                        let event = events
                            .recv_timeout(Duration::from_secs(5))
                            .unwrap_or_else(|_| panic!("missing {path}; saw {seen:?}"));
                        seen.insert(event);
                    }
                };
                wait("app.ts");
                // A later edit arrives after everything in the earlier batches.
                fs::write(project.join("src/last.ts"), format!("{:?}", Instant::now())).unwrap();
                wait("last.ts");
                assert!(
                    seen.iter()
                        .all(|(tag, path)| tag != "h2" && !path.contains("generated/")),
                    "{seen:?}"
                );
            };
            // FSEvents attaches asynchronously.
            thread::sleep(Duration::from_millis(100));
            edit(&|| fs::write(project.join("src/app.ts"), "in-place").unwrap());
            edit(&|| {
                let next = project.join("src/.app.ts.tmp");
                fs::write(&next, "atomic save").unwrap();
                fs::rename(&next, project.join("src/app.ts")).unwrap();
            });
            drop::<std::sync::mpsc::Sender<()>>(running);
            worker.join().unwrap().unwrap();
            drop(recording);
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn private_restart_binds_the_http_policy_even_on_the_same_path() {
        let dir = short_temp_dir("hv-route");
        let mut manifest = sample_manifest();
        manifest.services[0].health_http_path = Some(StackHttpProbe::Route("/".into()));
        manifest.validate(&dir).unwrap();
        let digest = private_input::persist(&dir, &manifest).unwrap();
        let restart = |m| private_input::restart_plan(&dir, Some(&digest), Some(m));
        assert_eq!(restart(manifest.clone()).unwrap(), manifest);
        for changed in [
            StackHttpProbe::Legacy("/".into()),
            StackHttpProbe::Health("/".into()),
        ] {
            manifest.services[0].health_http_path = Some(changed);
            assert!(restart(manifest.clone()).is_err());
        }
        manifest.services[0].health_http_path = Some(StackHttpProbe::Route("/other".into()));
        assert!(manifest.validate(&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn private_stack_admission_keeps_stop_order_without_replaying_inputs() {
        let dir = short_temp_dir("hv-private");
        let mut manifest = sample_manifest();
        manifest.services[0].env = vec!["TEST=env-canary".into()];
        manifest.services[0].argv.push("arg-canary".into());
        manifest.services[0].health_http_path =
            Some(StackHttpProbe::Legacy("/ready?probe=http-canary".into()));
        manifest.services[0].hosts = vec!["db.internal".into()];
        manifest.services[1].health_exec_argv = Some(vec!["health-canary".into()]);
        manifest.services[1].stop_signal = Some("SIGINT".into());
        manifest.services[1].user = Some("postgres".into());
        manifest.services[1].health_timing = Some(StackHealthTiming {
            timeout_ms: Some(13_000),
            interval_ms: Some(1_000),
            retries: Some(1),
            start_period_ms: None,
            start_interval_ms: None,
        });
        let wire = serde_json::to_vec(&manifest).unwrap();
        let input = private_input::read(wire.as_slice(), &dir).unwrap();
        let digest = private_input::persist(&dir, &input).unwrap();
        let disk = fs::read_to_string(dir.join(ADMITTED_MANIFEST_FILE)).unwrap();
        assert!(!disk.contains("canary"));
        let stop = private_input::stop_plan(&dir, Some(&digest)).unwrap();
        assert_eq!(stop.services[0].depends_on, ["db"]);
        assert!(stop.services[0].health_http_path.is_none());
        assert!(stop.services[1].health_timing.is_none());
        assert_eq!(stop.services[1].stop_signal.as_deref(), Some("SIGINT"));
        assert!(private_input::restart_plan(&dir, Some(&digest), None).is_err());
        let restart = |m| private_input::restart_plan(&dir, Some(&digest), Some(m));
        let mut refreshed = input.clone();
        refreshed.services[0].env = vec!["TEST=new-value".into()];
        assert_eq!(restart(refreshed.clone()).unwrap(), refreshed);
        let mut changed = input.clone();
        changed.services[0].argv.push("changed".into());
        assert!(restart(changed).is_err());
        let mut changed = input.clone();
        changed.services[0].health_http_path = Some(StackHttpProbe::Legacy("/changed".into()));
        assert!(restart(changed).is_err());
        let mut changed = input.clone();
        changed.services[1].health_timing.as_mut().unwrap().retries = Some(2);
        assert!(restart(changed).is_err());
        let mut changed = input.clone();
        changed.services[0].hosts.push("extra.internal".into());
        assert!(restart(changed).is_err());
        let mut changed = input.clone();
        changed.services[1].user = Some("nobody".into());
        assert!(restart(changed).is_err());
        let mut changed = input.clone();
        changed.disks.swap(0, 1);
        assert!(restart(changed).is_err());
        fs::write(dir.join(ADMITTED_MANIFEST_FILE), "{}").unwrap();
        assert!(restart(input.clone()).is_err());
        let legacy = write_admitted_manifest(&dir, &sample_manifest()).unwrap();
        assert!(private_input::restart_plan(&dir, Some(&legacy), Some(input)).is_err());
        assert_eq!(
            private_input::restart_plan(&dir, Some(&legacy), None).unwrap(),
            sample_manifest()
        );

        // Existing private stacks without `health_timing` must keep the exact pre-timing
        // 3-element admission digest so upgrading does not break private restarts.
        let mut legacy_private = sample_manifest();
        legacy_private.services[0].env = vec!["SECRET=old".into()];
        legacy_private.services[0].health_http_path = Some(StackHttpProbe::Legacy("/ready".into()));
        legacy_private.services[1].health_exec_argv = Some(vec!["pg_isready".into()]);
        assert!(
            legacy_private
                .services
                .iter()
                .all(|s| s.health_timing.is_none())
        );
        let legacy_private_digest = private_input::persist(&dir, &legacy_private).unwrap();
        let legacy_stop = private_input::stop_plan(&dir, Some(&legacy_private_digest)).unwrap();
        for (svc, stop_svc) in legacy_private.services.iter().zip(&legacy_stop.services) {
            let expected_3_tuple =
                serde_json::to_vec(&(&svc.argv, &svc.health_exec_argv, &svc.health_http_path))
                    .unwrap();
            assert_eq!(
                stop_svc.argv,
                vec![crate::initramfs::sha256_hex(&expected_3_tuple)],
                "health_timing=None must preserve legacy 3-element private digest"
            );
        }
        let mut refreshed_legacy = legacy_private.clone();
        refreshed_legacy.services[0].env = vec!["SECRET=rotated".into()];
        assert_eq!(
            private_input::restart_plan(
                &dir,
                Some(&legacy_private_digest),
                Some(refreshed_legacy.clone()),
            )
            .unwrap(),
            refreshed_legacy
        );
        let mut added_timing = legacy_private;
        added_timing.services[1].health_timing = Some(StackHealthTiming::default());
        assert!(
            private_input::restart_plan(&dir, Some(&legacy_private_digest), Some(added_timing))
                .is_err(),
            "adding health_timing to a previously untimed private stack must fail restart check"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalid_restart_options_do_not_read_private_input() {
        for (dir, service, timeout) in [
            ("relative", None, Duration::from_secs(1)),
            (
                "/tmp/stack",
                Some("invalid/name".to_owned()),
                Duration::from_secs(1),
            ),
            ("/tmp/stack", None, Duration::ZERO),
        ] {
            let options = StackRestartOptions {
                state_dir: dir.into(),
                service,
                timeout,
            };
            assert!(restart_admitted(&options, || panic!("read private input")).is_err());
        }
    }

    #[test]
    fn private_input_refusals_omit_values() {
        let dir = Path::new("/tmp/hv-private");
        let mut manifest = sample_manifest();
        manifest.services[0].id = "invalid/id-canary".into();
        for wire in [
            b"canary".to_vec(),
            serde_json::to_vec(&manifest).unwrap(),
            vec![b'a'; MAX_PERSISTED_JSON_BYTES as usize + 1],
        ] {
            let error = private_input::read(wire.as_slice(), dir).unwrap_err();
            assert!(!error.to_string().contains("canary"));
        }
    }

    #[test]
    fn serial_targets_follow_the_selected_graph_in_topological_order() {
        let mut services = sample_manifest().services;
        // Declaration order is api, db. Execution order is db, api.
        assert!(targets_form_chain(&services, &[]));
        assert!(targets_form_chain(&services, &[0]));
        assert!(targets_form_chain(&services, &[1, 0]));

        let mut init = services[0].clone();
        init.id = "init".to_owned();
        init.wait_for_exit = true;
        services.push(init);
        services[0].depends_on = vec!["init".to_owned()];
        assert!(targets_form_chain(&services, &[1, 2, 0]));
        // Skipping init removes both edges. An explicit db dependency restores the chain.
        assert!(!targets_form_chain(&services, &[1, 0]));
        services[0].depends_on.push("db".to_owned());
        assert!(targets_form_chain(&services, &[1, 0]));

        let mut cache = services[2].clone();
        cache.id = "cache".to_owned();
        cache.wait_for_exit = false;
        services.push(cache);
        services[0].depends_on.push("cache".to_owned());
        assert!(!targets_form_chain(&services, &[2, 3]));
        assert!(!targets_form_chain(&services, &[1, 2, 3, 0]));
    }

    #[test]
    fn topological_sort_orders_dependencies_and_rejects_cycles_and_unknown_deps() {
        let manifest = sample_manifest();
        // `api` is index 0 and depends on `db` (index 1) -> order must be [1, 0].
        let order = topological_service_order(&manifest.services).unwrap();
        assert_eq!(order, vec![1, 0]);

        // Cycle detection: db -> api -> db.
        let mut cyclic = manifest.clone();
        cyclic.services[1].depends_on.push("api".to_owned());
        let err = topological_service_order(&cyclic.services).unwrap_err();
        assert!(err.to_string().contains("cycle"));

        // Self-dependency rejected.
        let mut self_dep = manifest.clone();
        self_dep.services[1].depends_on.push("db".to_owned());
        assert!(topological_service_order(&self_dep.services).is_err());

        // Unknown dependency rejected.
        let mut unknown = manifest;
        unknown.services[0].depends_on.push("redis".to_owned());
        let err = topological_service_order(&unknown.services).unwrap_err();
        assert!(err.to_string().contains("unknown"));
    }

    #[test]
    fn manifest_validation_and_vm_config_generation() {
        let state_dir = short_temp_dir("hvm-stk");
        let manifest = sample_manifest();
        let (vm_cfg, forwards) =
            build_stack_vm_config(&manifest, &state_dir, Path::new("/tmp/rootfs"))
                .expect("build_stack_vm_config succeeds");

        assert_eq!(vm_cfg.initial_vcpus, 2);
        assert_eq!(vm_cfg.initial_memory_mib, 512);
        assert_eq!(vm_cfg.max_memory_mib, vm_cfg.initial_memory_mib);
        assert_eq!(vm_cfg.disks.len(), 2);
        assert_eq!(vm_cfg.shares.len(), 1);
        assert_eq!(vm_cfg.vsock_bridges.len(), 3);
        assert_eq!(vm_cfg.vsock_bridges[0].port, 5000);
        assert_eq!(forwards.len(), 2);
        assert_eq!(forwards[0].service_id, "api");
        assert_eq!(forwards[0].vsock_port, 6000);
        assert_eq!(forwards[1].service_id, "db");
        assert_eq!(forwards[1].vsock_port, 6010);

        // Reject duplicate non-zero host_port.
        let mut dup_host = manifest.clone();
        dup_host.services[0].ports[0].host_port = 15432;
        assert!(dup_host.validate(&state_dir).is_err());

        // Reject duplicate guest_port.
        let mut dup_guest = manifest.clone();
        dup_guest.services[0].ports[0].guest_port = 5432;
        assert!(dup_guest.validate(&state_dir).is_err());

        // Reject invalid EROFS device path.
        let mut bad_dev = manifest.clone();
        bad_dev.services[0].erofs_devices = vec!["/dev/sda".to_owned()];
        assert!(bad_dev.validate(&state_dir).is_err());

        // Reject health_http_path without declared ports.
        let mut no_port_health = manifest;
        no_port_health.services[0].ports.clear();
        assert!(no_port_health.validate(&state_dir).is_err());

        let _ = fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn port_proxy_splices_tcp_to_uds_and_passes_http_health_probe() {
        let dir = short_temp_dir("hvm-px");
        let uds_path = dir.join("f6000.sock");
        let ready_path = dir.join("proxy-ready.json");

        // Mock backend listening on the Unix socket (standing in for libkrun vsock -> guest HTTP).
        let uds_listener = UnixListener::bind(&uds_path).unwrap();
        let backend_thread = thread::spawn(move || {
            if let Ok((mut stream, _)) = uds_listener.accept() {
                let mut req_buf = [0u8; 256];
                let _ = stream.read(&mut req_buf);
                stream.write_all(b"HTTP/1.0 200 OK\r\n\r\n").unwrap();
                // A streaming body outlives the guest control session's idle
                // deadline unless probing stops after the status line.
                for _ in 0..110 {
                    if stream.write_all(b"x").is_err() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        });

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let ready_clone = ready_path.clone();
        let spec = ProxySpec {
            bindings: vec![ProxyBindingSpec {
                service_id: "api".to_owned(),
                host_port: 0,
                guest_port: 8080,
                vsock_port: 6000,
                host_socket_path: uds_path,
            }],
        };

        let proxy_thread =
            thread::spawn(move || run_port_proxy_loop(&spec, &ready_clone, &stop_clone));

        // Wait for proxy-ready.json.
        let deadline = Instant::now() + Duration::from_secs(3);
        while !ready_path.is_file() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let ready: ProxyReadyReport =
            read_bounded_json_file(&ready_path, MAX_PERSISTED_JSON_BYTES, "read ready").unwrap();
        assert_eq!(ready.bindings.len(), 1);
        let bound_port = ready.bindings[0].host_port;
        assert_ne!(bound_port, 0);

        let probe_started = Instant::now();
        let status = wait_for_http_health(bound_port, "/healthz", Duration::from_secs(3))
            .expect("HTTP health probe succeeds through TCP->UDS proxy");
        assert_eq!(status, 200);
        assert!(probe_started.elapsed() < Duration::from_secs(3));

        stop_flag.store(true, Ordering::SeqCst);
        proxy_thread.join().unwrap().expect("proxy exits cleanly");
        backend_thread.join().unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn health_probe_deadline_bounds_a_trickled_status_line() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let backend = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 256];
            assert!(stream.read(&mut request).unwrap() > 0);
            for byte in b"HTTP/1.0 200 OK\r\n" {
                if stream.write_all(&[*byte]).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(30));
            }
        });
        let result = wait_for_http_health(port, "/healthz", Duration::from_millis(150));
        backend.join().unwrap();
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("stack_health_probe")
        );
    }

    #[test]
    fn port_proxy_event_driven_accept_handles_delayed_write_and_wakeup_pipe() {
        // Verify the nonblocking wakeup pipe wakes a blocking poll(-1) immediately.
        let (wake_read, wake_write) = create_wakeup_pipe().unwrap();
        let wake_thread = thread::spawn(move || {
            let mut pfd = libc::pollfd {
                fd: wake_read.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `wake_read` is owned by this thread across `poll(2)`.
            let rc = unsafe { libc::poll(&mut pfd, 1, -1) };
            assert_eq!(rc, 1);
            assert_ne!(pfd.revents & libc::POLLIN, 0);
        });
        thread::sleep(Duration::from_millis(10));
        let wake_start = Instant::now();
        let byte: u8 = 1;
        // SAFETY: `wake_write` is a live nonblocking pipe descriptor.
        assert_eq!(
            unsafe { libc::write(wake_write.as_raw_fd(), (&byte as *const u8).cast(), 1) },
            1
        );
        wake_thread.join().unwrap();
        assert!(
            wake_start.elapsed() < Duration::from_millis(200),
            "wakeup pipe took too long: {:?}",
            wake_start.elapsed()
        );

        // Verify event-driven accept handles delayed client writes and fast sequential accepts.
        let dir = short_temp_dir("hvm-px-ev");
        let uds_path = dir.join("f6001.sock");
        let ready_path = dir.join("proxy-ready.json");

        let uds_listener = UnixListener::bind(&uds_path).unwrap();
        let backend_thread = thread::spawn(move || {
            for _ in 0..4 {
                if let Ok((mut stream, _)) = uds_listener.accept() {
                    let mut req_buf = [0u8; 4];
                    if stream.read_exact(&mut req_buf).is_ok() {
                        assert_eq!(&req_buf, b"ping");
                        let _ = stream.write_all(b"pong");
                        let _ = stream.flush();
                    }
                }
            }
        });

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let ready_clone = ready_path.clone();
        let spec = ProxySpec {
            bindings: vec![ProxyBindingSpec {
                service_id: "api".to_owned(),
                host_port: 0,
                guest_port: 8081,
                vsock_port: 6001,
                host_socket_path: uds_path,
            }],
        };

        let proxy_thread =
            thread::spawn(move || run_port_proxy_loop(&spec, &ready_clone, &stop_clone));

        let deadline = Instant::now() + Duration::from_secs(3);
        while !ready_path.is_file() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let ready: ProxyReadyReport =
            read_bounded_json_file(&ready_path, MAX_PERSISTED_JSON_BYTES, "read ready").unwrap();
        let bound_port = ready.bindings[0].host_port;

        // First connection delays writing after connect to ensure blocking mode is restored on accept.
        let mut delayed = TcpStream::connect(("127.0.0.1", bound_port)).unwrap();
        delayed
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        thread::sleep(Duration::from_millis(20));
        delayed.write_all(b"ping").unwrap();
        let mut reply = [0u8; 4];
        delayed.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"pong");
        drop(delayed);

        // Next 3 back-to-back connections should be accepted without 15ms polling sleep jitter.
        let burst_start = Instant::now();
        for _ in 0..3 {
            let mut client = TcpStream::connect(("127.0.0.1", bound_port)).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            client.write_all(b"ping").unwrap();
            let mut buf = [0u8; 4];
            client.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"pong");
        }
        assert!(
            burst_start.elapsed() < Duration::from_millis(250),
            "event-driven port-proxy burst took too long: {:?}",
            burst_start.elapsed()
        );

        stop_flag.store(true, Ordering::SeqCst);
        proxy_thread.join().unwrap().expect("proxy exits cleanly");
        backend_thread.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    struct FakeSystem {
        proc_root: PathBuf,
    }

    impl FakeSystem {
        fn new(dir: &Path) -> Self {
            let proc_root = dir.join("proc");
            fs::create_dir_all(&proc_root).unwrap();
            let meminfo = "MemTotal:       524288 kB\nMemFree:        262144 kB\nMemAvailable:   393216 kB\nBuffers:         16384 kB\nCached:          65536 kB\nSReclaimable:     8192 kB\n";
            fs::write(proc_root.join("meminfo"), meminfo).unwrap();
            Self { proc_root }
        }
    }

    impl SystemOps for FakeSystem {
        fn proc_root(&self) -> &Path {
            &self.proc_root
        }
        fn sync(&self) {}
        fn set_realtime_clock(&self, ns: u64) -> io::Result<u64> {
            Ok(ns)
        }
    }

    #[derive(Default)]
    struct MockBootstrap {
        mounts: Mutex<Vec<(String, String, bool)>>,
    }

    impl BootstrapOps for MockBootstrap {
        fn mount_virtiofs(&self, tag: &str, guest_path: &Path, readonly: bool) -> io::Result<()> {
            self.mounts.lock().unwrap().push((
                tag.to_owned(),
                guest_path.display().to_string(),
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
            Ok(String::new())
        }
    }

    struct NoopForward;
    impl PortForwardHandle for NoopForward {
        fn stop(&mut self) {}
    }

    #[derive(Default)]
    struct MockPortForwards {
        started: Mutex<Vec<(u32, u16)>>,
    }

    impl PortForwardOps for MockPortForwards {
        fn start_forward(
            &self,
            vsock_port: u32,
            guest_port: u16,
        ) -> io::Result<Box<dyn PortForwardHandle>> {
            self.started.lock().unwrap().push((vsock_port, guest_port));
            Ok(Box::new(NoopForward))
        }
    }

    #[derive(Default)]
    struct MockContainers {
        started_order: Mutex<Vec<String>>,
        stopped_order: Mutex<Vec<String>>,
        frozen: Mutex<BTreeMap<String, bool>>,
        next_pid: AtomicU64,
        dependency_port: Option<u16>,
        dependent_initialized: AtomicBool,
    }

    impl ContainerOps for MockContainers {
        fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
        fn start_container(
            &self,
            input: &ContainerStartInput,
        ) -> io::Result<ContainerStartOutcome> {
            if input.id == "api"
                && let Some(port) = self.dependency_port
            {
                let mut stream = TcpStream::connect(("127.0.0.1", port))?;
                stream.set_read_timeout(Some(Duration::from_secs(3)))?;
                stream.write_all(b"GET /healthz HTTP/1.0\r\n\r\n")?;
                let mut response = Vec::new();
                stream.read_to_end(&mut response)?;
                self.dependent_initialized.store(
                    parse_http_status_code(&response) == Some(200),
                    Ordering::SeqCst,
                );
            }
            self.started_order.lock().unwrap().push(input.id.clone());
            self.frozen.lock().unwrap().insert(input.id.clone(), false);
            let pid = (self.next_pid.fetch_add(1, Ordering::Relaxed) as u32) + 100;
            Ok(ContainerStartOutcome {
                pid,
                erofs_mount_us: 120,
                overlay_mount_us: 80,
                start_us: 350,
            })
        }
        fn start_container_gen(
            &self,
            input: &ContainerStartInput,
        ) -> io::Result<ContainerStartGenOutcome> {
            let out = self.start_container(input)?;
            Ok(ContainerStartGenOutcome {
                pid: out.pid,
                generation: u64::from(out.pid),
                erofs_mount_us: out.erofs_mount_us,
                overlay_mount_us: out.overlay_mount_us,
                start_us: out.start_us,
            })
        }
        fn exec_container(&self, input: &ContainerExecInput) -> io::Result<ContainerExecOutcome> {
            Ok(ContainerExecOutcome {
                exit_code: 0,
                stdout: format!("exec:{}:{}", input.id, input.argv.join(" ")).into_bytes(),
                stderr: Vec::new(),
                exec_us: 45,
            })
        }
        fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
            let map = self.frozen.lock().unwrap();
            Ok(map
                .iter()
                .enumerate()
                .map(|(i, (id, &is_frozen))| ContainerSummary {
                    id: id.clone(),
                    pid: 100 + i as u32,
                    state: if is_frozen {
                        "frozen".to_owned()
                    } else {
                        "running".to_owned()
                    },
                    exit_code: 0,
                    memory_current_bytes: 8 * 1024 * 1024,
                })
                .collect())
        }
        fn freeze_container(&self, id: &str) -> io::Result<ContainerFreezeOutcome> {
            self.frozen.lock().unwrap().insert(id.to_owned(), true);
            Ok(ContainerFreezeOutcome {
                frozen: true,
                elapsed_us: 25,
            })
        }
        fn thaw_container(&self, id: &str) -> io::Result<ContainerFreezeOutcome> {
            self.frozen.lock().unwrap().insert(id.to_owned(), false);
            Ok(ContainerFreezeOutcome {
                frozen: false,
                elapsed_us: 20,
            })
        }
        fn stop_container(&self, id: &str, _grace_ms: u32) -> io::Result<ContainerStopOutcome> {
            self.stopped_order.lock().unwrap().push(id.to_owned());
            self.frozen.lock().unwrap().remove(id);
            Ok(ContainerStopOutcome {
                exit_code: 0,
                stop_us: 60,
            })
        }
        fn stop_container_keep_state(
            &self,
            id: &str,
            _grace_ms: u32,
        ) -> io::Result<ContainerStopOutcome> {
            self.stopped_order.lock().unwrap().push(id.to_owned());
            self.frozen.lock().unwrap().remove(id);
            Ok(ContainerStopOutcome {
                exit_code: 0,
                stop_us: 45,
            })
        }
    }

    #[test]
    fn mock_agent_stack_waits_for_dependency_health_before_dependent_initialization() {
        check_dependency_initialization(true);
    }

    #[test]
    fn mock_agent_stack_does_not_start_dependent_after_dependency_health_timeout() {
        check_dependency_initialization(false);
    }

    fn check_dependency_initialization(becomes_healthy: bool) {
        let state_dir = short_temp_dir("hvm-se2e");
        let mut manifest = sample_manifest();
        manifest.services[0].health_http_path = None;
        manifest.services[1].health_http_path = Some(StackHttpProbe::Legacy("/healthz".to_owned()));
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let dependency_port = listener.local_addr().unwrap().port();
        let health_stop = Arc::new(AtomicBool::new(false));
        let health_stop_ref = Arc::clone(&health_stop);
        let requests = Arc::new(AtomicU64::new(0));
        let requests_ref = Arc::clone(&requests);
        let health_thread = thread::spawn(move || {
            let started = Instant::now();
            while !health_stop_ref.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_millis(250)))
                            .unwrap();
                        stream
                            .set_write_timeout(Some(Duration::from_millis(250)))
                            .unwrap();
                        let mut request = [0; 256];
                        match stream.read(&mut request) {
                            Ok(0) => continue,
                            Ok(_) => {}
                            Err(err)
                                if matches!(
                                    err.kind(),
                                    io::ErrorKind::WouldBlock
                                        | io::ErrorKind::TimedOut
                                        | io::ErrorKind::ConnectionReset
                                        | io::ErrorKind::ConnectionAborted
                                        | io::ErrorKind::BrokenPipe
                                        | io::ErrorKind::UnexpectedEof
                                ) =>
                            {
                                continue;
                            }
                            Err(err) => panic!("health request read: {err}"),
                        }
                        let attempt = requests_ref.fetch_add(1, Ordering::SeqCst);
                        let status = if !becomes_healthy
                            || attempt < 2
                            || started.elapsed() < Duration::from_secs(11)
                        {
                            "503 Unavailable"
                        } else {
                            "200 OK"
                        };
                        if let Err(err) =
                            write!(stream, "HTTP/1.0 {status}\r\nContent-Length: 0\r\n\r\n")
                        {
                            if matches!(
                                err.kind(),
                                io::ErrorKind::BrokenPipe
                                    | io::ErrorKind::ConnectionReset
                                    | io::ErrorKind::ConnectionAborted
                                    | io::ErrorKind::WouldBlock
                                    | io::ErrorKind::TimedOut
                            ) {
                                continue;
                            }
                            panic!("health response write: {err}");
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(err) => panic!("health listener: {err}"),
                }
            }
        });
        let forwards: Vec<BoundForward> = manifest
            .resolve_forwards(&state_dir)
            .unwrap()
            .into_iter()
            .map(|f| BoundForward {
                host_port: if f.service_id == "db" {
                    dependency_port
                } else {
                    18080
                },
                service_id: f.service_id,
                guest_port: f.guest_port,
                vsock_port: f.vsock_port,
                host_socket_path: f.host_socket_path,
            })
            .collect();
        let agent_sock = state_dir.join("agent.sock");

        // Stack ps before launch reports stopped cleanly.
        let ps_before = stack_ps(&state_dir).unwrap();
        assert!(!ps_before.running);
        assert!(ps_before.containers.is_empty());

        let listener = UnixListener::bind(&agent_sock).unwrap();
        let mock_boot = Arc::new(MockBootstrap::default());
        let mock_boot_ref = Arc::clone(&mock_boot);
        let mock_ctr = Arc::new(MockContainers {
            dependency_port: Some(dependency_port),
            ..MockContainers::default()
        });
        let mock_ctr_ref = Arc::clone(&mock_ctr);
        let mock_pf = Arc::new(MockPortForwards::default());
        let mock_pf_ref = Arc::clone(&mock_pf);
        let fake_sys = Arc::new(FakeSystem::new(&state_dir));

        let agent_thread = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000201".to_owned(),
                    "00000000-0000-4000-8000-000000000202".to_owned(),
                    "6.18.60".to_owned(),
                    fake_sys,
                )
                .with_bootstrap(mock_boot_ref)
                .with_containers(mock_ctr_ref)
                .with_port_forwards(mock_pf_ref),
            );
            serve_listener(listener, agent)
        });

        // 1. Bootstrap stack session: mounts share, starts `db` BEFORE `api`, starts forwards.
        let stream = UnixStream::connect(&agent_sock).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(5)).unwrap();
        let timeout = Duration::from_secs(if becomes_healthy { 15 } else { 1 });
        let boot = bootstrap_stack_session(&mut session, &manifest, &forwards, timeout);
        health_stop.store(true, Ordering::SeqCst);
        health_thread.join().unwrap();
        let dependent_initialized = mock_ctr.dependent_initialized.load(Ordering::SeqCst);
        if !becomes_healthy || !dependent_initialized {
            session.shutdown(true).unwrap();
            drop(stream);
            agent_thread.join().unwrap().expect("agent exited cleanly");
            fs::remove_dir_all(&state_dir).unwrap();
            assert!(
                !becomes_healthy,
                "dependent without a health probe must connect successfully during initialization"
            );
            assert!(boot.unwrap_err().to_string().contains("stack_health_probe"));
            assert_eq!(*mock_ctr.started_order.lock().unwrap(), vec!["db"]);
            assert_eq!(*mock_pf.started.lock().unwrap(), vec![(6010, 5432)]);
            return;
        }
        let boot = boot.expect("bootstrap_stack_session succeeds");
        drop(stream);
        assert!(requests.load(Ordering::SeqCst) >= 4);
        assert!(boot.services[0].health_checked);
        assert!(!boot.services[1].health_checked);

        assert_eq!(boot.shares_mounted, 1);
        assert_eq!(boot.service_order, vec!["db", "api"]);
        assert_eq!(*mock_ctr.started_order.lock().unwrap(), vec!["db", "api"]);
        assert_eq!(
            *mock_pf.started.lock().unwrap(),
            vec![(6010, 5432), (6000, 8080)]
        );
        assert!(boot.memory.is_some());

        // Spawn a real dummy sleeper subprocess as verified worker PID and persist stack-state.json.
        let mut sleeper = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let worker_pid = sleeper.id();
        let worker_tok = process_start_token(worker_pid).unwrap();
        let state = StackState {
            schema_version: 1,
            name: manifest.name.clone(),
            worker_pid,
            worker_start_token: worker_tok,
            proxy_pid: None,
            proxy_start_token: None,
            boot_uuid: "00000000-0000-4000-8000-000000000201".to_owned(),
            incarnation_uuid: "00000000-0000-4000-8000-000000000202".to_owned(),
            started_unix_ms: now_unix_ms(),
            agent_sock: agent_sock.clone(),
            control_sock: state_dir.join("control.sock"),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            service_order: boot.service_order,
            services: boot.services,
            forwards: forwards.clone(),
            provisional: false,
            admitted_manifest_sha256: None,
            host_boot_id: host_boot_id().unwrap(),
        };
        write_atomic_json_file(&state_dir.join("stack-state.json"), &state, 0o600).unwrap();

        // 2. stack ps reports both running containers + memory + host footprint.
        let ps = stack_ps(&state_dir).unwrap();
        assert!(ps.running);
        assert!(ps.agent_ready);
        assert_eq!(ps.containers.len(), 2);
        assert!(ps.memory.is_some());
        assert!(ps.host_footprint.is_some());

        // 3. stack exec runs inside `api`.
        let exec = stack_exec(&StackExecOptions {
            state_dir: state_dir.clone(),
            service: "api".to_owned(),
            argv: vec!["/bin/echo".to_owned(), "hi".to_owned()],
            env: vec!["K=V".to_owned()],
            workdir: "/app".to_owned(),
            timeout_ms: 5_000,
            max_output_bytes: 4096,
        })
        .unwrap();
        assert_eq!(exec.exit_code, 0);
        assert_eq!(exec.stdout, "exec:api:/bin/echo hi");

        // 4. stack freeze (all) and stack thaw (single + all).
        let frz = stack_freeze(&StackServiceToggleOptions {
            state_dir: state_dir.clone(),
            service: None,
        })
        .unwrap();
        assert_eq!(frz.services.len(), 2);
        assert!(frz.services.iter().all(|s| s.frozen));

        let ps_frozen = stack_ps(&state_dir).unwrap();
        assert!(ps_frozen.containers.iter().all(|c| c.state == "frozen"));

        let thw = stack_thaw(&StackServiceToggleOptions {
            state_dir: state_dir.clone(),
            service: None,
        })
        .unwrap();
        assert_eq!(thw.services.len(), 2);
        assert!(thw.services.iter().all(|s| !s.frozen));

        // 5. stack down stops containers in reverse order (`api` then `db`), stops forwards,
        // sends Shutdown, terminates sleeper, and cleans up state/sockets.
        let down = stack_down(&StackDownOptions {
            state_dir: state_dir.clone(),
            timeout: Duration::from_millis(200),
        })
        .unwrap();
        assert!(down.stopped);
        assert!(down.was_running);
        assert_eq!(down.containers_stopped, vec!["api", "db"]);
        assert_eq!(down.forwards_stopped, vec![6000, 6010]);
        assert_eq!(*mock_ctr.stopped_order.lock().unwrap(), vec!["api", "db"]);
        let _ = sleeper.wait();
        agent_thread.join().unwrap().expect("agent exited cleanly");
        assert!(!state_dir.join("stack-state.json").exists());
        assert!(!agent_sock.exists());

        // 6. Second stack down is idempotent.
        let down_again = stack_down(&StackDownOptions {
            state_dir: state_dir.clone(),
            timeout: Duration::from_millis(200),
        })
        .unwrap();
        assert!(down_again.stopped);
        assert!(!down_again.was_running);

        let _ = fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn interrupted_stack_startup_provisional_state_is_recoverable() {
        let state_dir = short_temp_dir("hvmm-stack-prov");
        let manifest_path = state_dir.join("stack.json");
        let manifest = sample_manifest();
        write_atomic_json_file(&manifest_path, &manifest, 0o600).unwrap();

        let agent_sock = state_dir.join("agent.sock");
        let fwd_sock = state_dir.join("fwd-6000.sock");
        drop(UnixListener::bind(&agent_sock).unwrap());
        drop(UnixListener::bind(&fwd_sock).unwrap());

        let mut worker = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep worker");
        let worker_pid = worker.id();
        let worker_tok = process_start_token(worker_pid).unwrap();

        let mut proxy = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep proxy");
        let proxy_pid = proxy.id();
        let proxy_tok = process_start_token(proxy_pid).unwrap();

        let provisional = StackState {
            schema_version: 1,
            name: manifest.name.clone(),
            worker_pid,
            worker_start_token: worker_tok,
            proxy_pid: Some(proxy_pid),
            proxy_start_token: Some(proxy_tok),
            boot_uuid: String::new(),
            incarnation_uuid: String::new(),
            started_unix_ms: now_unix_ms(),
            agent_sock: agent_sock.clone(),
            control_sock: state_dir.join("control.sock"),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            service_order: Vec::new(),
            services: Vec::new(),
            forwards: vec![BoundForward {
                service_id: "api".to_owned(),
                host_port: 8080,
                guest_port: 8080,
                vsock_port: 6000,
                host_socket_path: fwd_sock.clone(),
            }],
            provisional: true,
            admitted_manifest_sha256: None,
            host_boot_id: host_boot_id().unwrap(),
        };
        write_atomic_json_file(&state_dir.join("stack-state.json"), &provisional, 0o600).unwrap();

        // stack_ps reports both worker and proxy live, agent_ready=false, boot_uuid=None.
        let ps = stack_ps(&state_dir).unwrap();
        assert!(ps.running);
        assert_eq!(ps.worker_pid, Some(worker_pid));
        assert!(ps.proxy_running);
        assert_eq!(ps.proxy_pid, Some(proxy_pid));
        assert!(!ps.agent_ready);
        assert_eq!(ps.boot_uuid, None);

        // stack_down terminates both worker and proxy and cleans state/sockets.
        let down = stack_down(&StackDownOptions {
            state_dir: state_dir.clone(),
            timeout: Duration::from_secs(2),
        })
        .expect("stack_down recovers provisionally-started stack");
        assert!(down.stopped);
        assert!(down.was_running);
        assert_eq!(down.worker_pid, Some(worker_pid));
        assert_eq!(down.proxy_pid, Some(proxy_pid));
        let _ = worker.wait();
        let _ = proxy.wait();
        assert!(!verify_process_alive(worker_pid, worker_tok));
        assert!(!verify_process_alive(proxy_pid, proxy_tok));
        assert!(!state_dir.join("stack-state.json").exists());
        assert!(!agent_sock.exists());
        assert!(!fwd_sock.exists());

        let _ = fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn stack_up_recovers_abandoned_provisional_worker_and_proxy_under_lock() {
        let state_dir = short_temp_dir("hvmm-stk-rec");
        let manifest_path = state_dir.join("stack.json");
        let mut manifest = sample_manifest();
        // Force deterministic failure right after provisional recovery (before spawning any new worker).
        manifest.rootfs = None;
        manifest.agent = Some(state_dir.join("missing-agent"));
        write_atomic_json_file(&manifest_path, &manifest, 0o600).unwrap();

        let agent_sock = state_dir.join("agent.sock");
        let fwd_sock = state_dir.join("f6000.sock");

        // Stage 2 provisional state (boot_uuid already populated, provisional=true, both worker + proxy live).
        drop(UnixListener::bind(&agent_sock).unwrap());
        drop(UnixListener::bind(&fwd_sock).unwrap());
        let mut worker = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn provisional worker");
        let worker_pid = worker.id();
        let worker_tok = process_start_token(worker_pid).unwrap();
        let mut proxy = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn provisional proxy");
        let proxy_pid = proxy.id();
        let proxy_tok = process_start_token(proxy_pid).unwrap();

        let stage2_provisional = StackState {
            schema_version: 1,
            name: manifest.name.clone(),
            worker_pid,
            worker_start_token: worker_tok,
            proxy_pid: Some(proxy_pid),
            proxy_start_token: Some(proxy_tok),
            boot_uuid: "00000000-0000-4000-8000-000000000401".to_owned(),
            incarnation_uuid: "00000000-0000-4000-8000-000000000402".to_owned(),
            started_unix_ms: now_unix_ms(),
            agent_sock: agent_sock.clone(),
            control_sock: state_dir.join("control.sock"),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            service_order: vec!["db".to_owned(), "api".to_owned()],
            services: Vec::new(),
            forwards: vec![BoundForward {
                service_id: "api".to_owned(),
                host_port: 8080,
                guest_port: 8080,
                vsock_port: 6000,
                host_socket_path: fwd_sock.clone(),
            }],
            provisional: true,
            admitted_manifest_sha256: None,
            host_boot_id: host_boot_id().unwrap(),
        };
        write_atomic_json_file(
            &state_dir.join("stack-state.json"),
            &stage2_provisional,
            0o600,
        )
        .unwrap();

        // `stack_up` must NOT fail with `stack_running`; it must recover both worker and proxy first.
        let up_err = stack_up(&StackUpOptions {
            manifest_path: manifest_path.clone(),
            state_dir: state_dir.clone(),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            timeout: Duration::from_secs(2),
        })
        .expect_err("expected failure at missing agent after provisional recovery");
        assert!(
            !up_err.to_string().contains("stack_running"),
            "provisional stack must be recovered, not refused as stack_running: {up_err}"
        );
        let _ = worker.wait();
        let _ = proxy.wait();
        assert!(!verify_process_alive(worker_pid, worker_tok));
        assert!(!verify_process_alive(proxy_pid, proxy_tok));
        assert!(!state_dir.join("stack-state.json").exists());
        assert!(!agent_sock.exists());
        assert!(!fwd_sock.exists());

        // Finalized live stack (`provisional: false` + non-empty `boot_uuid`) MUST still be refused.
        let mut live_worker = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn finalized worker");
        let live_pid = live_worker.id();
        let live_tok = process_start_token(live_pid).unwrap();
        let finalized = StackState {
            schema_version: 1,
            name: manifest.name.clone(),
            worker_pid: live_pid,
            worker_start_token: live_tok,
            proxy_pid: None,
            proxy_start_token: None,
            boot_uuid: "00000000-0000-4000-8000-000000000403".to_owned(),
            incarnation_uuid: "00000000-0000-4000-8000-000000000404".to_owned(),
            started_unix_ms: now_unix_ms(),
            agent_sock: agent_sock.clone(),
            control_sock: state_dir.join("control.sock"),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            service_order: Vec::new(),
            services: Vec::new(),
            forwards: Vec::new(),
            provisional: false,
            admitted_manifest_sha256: None,
            host_boot_id: host_boot_id().unwrap(),
        };
        write_atomic_json_file(&state_dir.join("stack-state.json"), &finalized, 0o600).unwrap();

        let dup_err = stack_up(&StackUpOptions {
            manifest_path,
            state_dir: state_dir.clone(),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            timeout: Duration::from_secs(1),
        })
        .expect_err("finalized running stack must still refuse duplicate stack_up");
        assert!(dup_err.to_string().contains("stack_running"));
        assert!(verify_process_alive(live_pid, live_tok));

        let _ = live_worker.kill();
        let _ = live_worker.wait();
        let _ = fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn zero_start_token_live_stack_worker_is_detected_via_socket_lock_and_not_treated_as_dead() {
        use std::{fs::OpenOptions, os::fd::AsRawFd};

        let state_dir = short_temp_dir("hvmm-stk-z0");
        let manifest_path = state_dir.join("stack.json");
        let manifest = sample_manifest();
        write_atomic_json_file(&manifest_path, &manifest, 0o600).unwrap();

        let agent_sock = state_dir.join("agent.sock");
        let lock_path = state_dir.join(".agent.sock.lock");
        let lock_holder = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .expect("open .agent.sock.lock");
        // SAFETY: `lock_holder` is a valid open file descriptor owned by this test.
        let lock_rc =
            unsafe { libc::flock(lock_holder.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        assert_eq!(lock_rc, 0, "acquire test flock on .agent.sock.lock");

        let zero_token_state = StackState {
            schema_version: 1,
            name: manifest.name.clone(),
            worker_pid: std::process::id(),
            worker_start_token: 0,
            proxy_pid: None,
            proxy_start_token: None,
            boot_uuid: "00000000-0000-4000-8000-000000000501".to_owned(),
            incarnation_uuid: "00000000-0000-4000-8000-000000000502".to_owned(),
            started_unix_ms: now_unix_ms(),
            agent_sock: agent_sock.clone(),
            control_sock: state_dir.join("control.sock"),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            service_order: Vec::new(),
            services: Vec::new(),
            forwards: Vec::new(),
            provisional: false,
            admitted_manifest_sha256: None,
            host_boot_id: host_boot_id().unwrap(),
        };
        write_atomic_json_file(
            &state_dir.join("stack-state.json"),
            &zero_token_state,
            0o600,
        )
        .unwrap();

        // Live zero-token worker must NOT read as dead, and must not sample footprint of unverified PID.
        let ps = stack_ps(&state_dir).unwrap();
        assert!(ps.running);
        assert_eq!(ps.worker_pid, Some(std::process::id()));
        assert!(ps.host_footprint.is_none());

        // `stack_up` refuses double-launch while held.
        let up_err = stack_up(&StackUpOptions {
            manifest_path,
            state_dir: state_dir.clone(),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            timeout: Duration::from_secs(1),
        })
        .expect_err("stack_up must refuse live zero-token worker");
        assert!(up_err.to_string().contains("stack_running"));

        // `stack_down` fails closed without wiping state or sending unverified kill while held.
        let down_err = stack_down(&StackDownOptions {
            state_dir: state_dir.clone(),
            timeout: Duration::from_millis(150),
        })
        .expect_err("stack_down must fail closed if zero-token worker does not exit gracefully");
        assert!(
            down_err
                .to_string()
                .contains("without a verified start token")
        );
        assert!(state_dir.join("stack-state.json").is_file());

        // Once the holder releases `.agent.sock.lock`, ps reads stopped and stack_down cleans up.
        let _inherited = crate::machine::release_test_worker_lock(lock_holder, &agent_sock);
        let ps_after = stack_ps(&state_dir).unwrap();
        assert!(!ps_after.running);
        let down_ok = stack_down(&StackDownOptions {
            state_dir: state_dir.clone(),
            timeout: Duration::from_secs(1),
        })
        .expect("stack_down cleans up after zero-token worker exits");
        assert!(!down_ok.was_running);
        assert!(!state_dir.join("stack-state.json").exists());

        let _ = fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn topological_waves_and_validation_for_exec_health_and_wait_for_exit() {
        let state_dir = short_temp_dir("hvm-waves");
        let make_svc = |id: &str, deps: &[&str]| StackServiceSpec {
            id: id.to_owned(),
            erofs_devices: vec!["/dev/vda".to_owned()],
            argv: vec!["/bin/true".to_owned()],
            env: Vec::new(),
            workdir: "/".to_owned(),
            memory_max_mib: Some(64),
            depends_on: deps.iter().map(|s| (*s).to_owned()).collect(),
            ports: Vec::new(),
            health_http_path: None,
            health_exec_argv: None,
            health_timing: None,
            wait_for_exit: false,
            stop_signal: None,
            stop_grace_ms: None,
            init: false,
            mounts: Vec::new(),
            user: None,
            hosts: Vec::new(),
        };
        let services = vec![
            make_svc("web", &["migrate", "cache"]),
            make_svc("migrate", &["db"]),
            make_svc("db", &[]),
            make_svc("cache", &[]),
            make_svc("worker", &["migrate"]),
        ];
        let waves = topological_service_waves(&services).unwrap();
        // Wave 0: db (2), cache (3); Wave 1: migrate (1); Wave 2: web (0), worker (4).
        assert_eq!(waves, vec![vec![2, 3], vec![1], vec![0, 4]]);

        // Validation rejects empty health_exec_argv, NUL, and conflicting wait_for_exit.
        let mut bad_exec = sample_manifest();
        bad_exec.services[1].health_exec_argv = Some(Vec::new());
        assert!(bad_exec.validate(&state_dir).is_err());

        let mut bad_nul = sample_manifest();
        bad_nul.services[1].health_exec_argv = Some(vec!["pg_isready\0".to_owned()]);
        assert!(bad_nul.validate(&state_dir).is_err());

        let mut conflict_http = sample_manifest();
        conflict_http.services[0].wait_for_exit = true;
        assert!(conflict_http.validate(&state_dir).is_err());

        let mut conflict_exec = sample_manifest();
        conflict_exec.services[1].wait_for_exit = true;
        conflict_exec.services[1].health_exec_argv = Some(vec!["true".to_owned()]);
        assert!(conflict_exec.validate(&state_dir).is_err());

        let _ = fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn wave_bootstrap_exec_health_wait_for_exit_and_in_vm_restart() {
        use std::sync::atomic::AtomicUsize;

        struct WaveMockContainers {
            events: Mutex<Vec<String>>,
            exec_envs: Mutex<Vec<Vec<String>>>,
            stop_graces: Mutex<Vec<u32>>,
            stop_delay_ms: AtomicU64,
            running: Mutex<BTreeMap<String, (String, i32)>>,
            exec_attempts: AtomicUsize,
            migrate_polls: AtomicUsize,
            fail_db_crash: AtomicBool,
            fail_migrate_exit: AtomicBool,
            next_pid: AtomicU64,
        }

        impl Default for WaveMockContainers {
            fn default() -> Self {
                Self {
                    events: Mutex::new(Vec::new()),
                    exec_envs: Mutex::new(Vec::new()),
                    stop_graces: Mutex::new(Vec::new()),
                    stop_delay_ms: AtomicU64::new(0),
                    running: Mutex::new(BTreeMap::new()),
                    exec_attempts: AtomicUsize::new(0),
                    migrate_polls: AtomicUsize::new(0),
                    fail_db_crash: AtomicBool::new(false),
                    fail_migrate_exit: AtomicBool::new(false),
                    next_pid: AtomicU64::new(0),
                }
            }
        }

        impl ContainerOps for WaveMockContainers {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                let started = self.start_container_gen(input)?;
                Ok(ContainerStartOutcome {
                    pid: started.pid,
                    erofs_mount_us: started.erofs_mount_us,
                    overlay_mount_us: started.overlay_mount_us,
                    start_us: started.start_us,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                self.events
                    .lock()
                    .unwrap()
                    .push(format!("start:{}", input.id));
                self.running
                    .lock()
                    .unwrap()
                    .insert(input.id.clone(), ("running".to_owned(), 0));
                let seq = self.next_pid.fetch_add(1, Ordering::Relaxed);
                let pid = (seq as u32) + 200;
                Ok(ContainerStartGenOutcome {
                    pid,
                    generation: seq + 1,
                    erofs_mount_us: 50,
                    overlay_mount_us: 30,
                    start_us: 100,
                })
            }
            fn wait_container(
                &self,
                id: &str,
                _generation: u64,
                _timeout_ms: u32,
            ) -> io::Result<AgentContainerWaitOutcome> {
                let p = self.migrate_polls.fetch_add(1, Ordering::SeqCst);
                if p == 0 {
                    return Ok(AgentContainerWaitOutcome {
                        exited: false,
                        exit_code: 0,
                        wait_us: 500,
                    });
                }
                let code = if self.fail_migrate_exit.load(Ordering::SeqCst) {
                    42
                } else {
                    0
                };
                if let Some((state, exit_code)) = self.running.lock().unwrap().get_mut(id) {
                    *state = "exited".to_owned();
                    *exit_code = code;
                }
                Ok(AgentContainerWaitOutcome {
                    exited: true,
                    exit_code: code,
                    wait_us: 800,
                })
            }
            fn wait_container_ready(
                &self,
                input: &ContainerWaitReadyInput,
            ) -> io::Result<AgentContainerWaitReadyOutcome> {
                self.events
                    .lock()
                    .unwrap()
                    .push(format!("exec:{}", input.id));
                self.exec_envs.lock().unwrap().push(input.env.clone());
                if input.id == "db" {
                    let n = self.exec_attempts.fetch_add(1, Ordering::SeqCst);
                    if self.fail_db_crash.load(Ordering::SeqCst) {
                        self.running
                            .lock()
                            .unwrap()
                            .insert("db".to_owned(), ("exited".to_owned(), 137));
                        return Ok(AgentContainerWaitReadyOutcome {
                            ready: false,
                            container_exited: true,
                            exit_code: 137,
                            attempts: 1,
                            wait_us: 100,
                        });
                    }
                    if n == 0 {
                        return Ok(AgentContainerWaitReadyOutcome {
                            ready: false,
                            container_exited: false,
                            exit_code: 1,
                            attempts: 1,
                            wait_us: 100,
                        });
                    }
                }
                Ok(AgentContainerWaitReadyOutcome {
                    ready: true,
                    container_exited: false,
                    exit_code: 0,
                    attempts: 1,
                    wait_us: 100,
                })
            }
            fn exec_container(
                &self,
                input: &ContainerExecInput,
            ) -> io::Result<ContainerExecOutcome> {
                self.events
                    .lock()
                    .unwrap()
                    .push(format!("exec:{}", input.id));
                self.exec_envs.lock().unwrap().push(input.env.clone());
                if input.id == "db" {
                    let n = self.exec_attempts.fetch_add(1, Ordering::SeqCst);
                    if self.fail_db_crash.load(Ordering::SeqCst) {
                        self.running
                            .lock()
                            .unwrap()
                            .insert("db".to_owned(), ("exited".to_owned(), 137));
                        return Ok(ContainerExecOutcome {
                            exit_code: 1,
                            stdout: Vec::new(),
                            stderr: b"starting".to_vec(),
                            exec_us: 10,
                        });
                    }
                    // Succeed on 2nd attempt to exercise fast retry loop.
                    let code = i32::from(n.is_multiple_of(2));
                    return Ok(ContainerExecOutcome {
                        exit_code: code,
                        stdout: Vec::new(),
                        stderr: if code == 0 {
                            Vec::new()
                        } else {
                            b"not ready yet".to_vec()
                        },
                        exec_us: 10,
                    });
                }
                Ok(ContainerExecOutcome {
                    exit_code: 0,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    exec_us: 10,
                })
            }
            fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
                let mut map = self.running.lock().unwrap();
                if let Some((state, code)) = map.get_mut("migrate")
                    && state == "running"
                {
                    let p = self.migrate_polls.fetch_add(1, Ordering::SeqCst);
                    if p >= 1 {
                        *state = "exited".to_owned();
                        *code = if self.fail_migrate_exit.load(Ordering::SeqCst) {
                            42
                        } else {
                            0
                        };
                    }
                }
                Ok(map
                    .iter()
                    .enumerate()
                    .map(|(i, (id, (state, code)))| ContainerSummary {
                        id: id.clone(),
                        pid: 200 + i as u32,
                        state: state.clone(),
                        exit_code: *code,
                        memory_current_bytes: 4 * 1024 * 1024,
                    })
                    .collect())
            }
            fn freeze_container(&self, _id: &str) -> io::Result<ContainerFreezeOutcome> {
                Ok(ContainerFreezeOutcome {
                    frozen: true,
                    elapsed_us: 10,
                })
            }
            fn thaw_container(&self, _id: &str) -> io::Result<ContainerFreezeOutcome> {
                Ok(ContainerFreezeOutcome {
                    frozen: false,
                    elapsed_us: 10,
                })
            }
            fn stop_container(&self, id: &str, grace_ms: u32) -> io::Result<ContainerStopOutcome> {
                self.stop_graces.lock().unwrap().push(grace_ms);
                let delay = self.stop_delay_ms.load(Ordering::SeqCst);
                if delay > 0 {
                    thread::sleep(Duration::from_millis(delay));
                }
                self.events.lock().unwrap().push(format!("stop:{id}"));
                self.running.lock().unwrap().remove(id);
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 20,
                })
            }
            fn stop_container_keep_state(
                &self,
                id: &str,
                grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                self.stop_graces.lock().unwrap().push(grace_ms);
                let delay = self.stop_delay_ms.load(Ordering::SeqCst);
                if delay > 0 {
                    thread::sleep(Duration::from_millis(delay));
                }
                self.events.lock().unwrap().push(format!("stop_keep:{id}"));
                self.running.lock().unwrap().remove(id);
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 15,
                })
            }
        }

        let dir = short_temp_dir("hvm-wvr");
        let sock = dir.join("agent.sock");
        let containers = Arc::new(WaveMockContainers::default());
        let containers_srv = Arc::clone(&containers);
        let dir_srv = dir.clone();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000901".to_owned(),
                    "00000000-0000-4000-8000-000000000902".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_srv)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(containers_srv)
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(listener, agent);
        });

        let manifest = StackManifest {
            name: "wave-demo".to_owned(),
            internet: false,
            cpus: 2,
            memory_mib: 512,
            rootfs: Some(PathBuf::from("/tmp/rootfs")),
            agent: None,
            owner_token: None,
            disks: vec![StackDiskSpec {
                id: "base".to_owned(),
                path: PathBuf::from("/tmp/base.erofs"),
                format: DiskFormat::Raw,
                read_only: true,
            }],
            shares: Vec::new(),
            services: vec![
                StackServiceSpec {
                    id: "db".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["/bin/db".to_owned()],
                    env: vec![
                        "PGUSER=bench".to_owned(),
                        "PATH=/usr/local/bin:/usr/bin:/bin".to_owned(),
                    ],
                    workdir: "/".to_owned(),
                    memory_max_mib: Some(128),
                    depends_on: Vec::new(),
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: Some(vec!["pg_isready".to_owned()]),
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
                StackServiceSpec {
                    id: "cache".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["/bin/cache".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: Some(64),
                    depends_on: Vec::new(),
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: Some(0),
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
                StackServiceSpec {
                    id: "migrate".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["/bin/migrate".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: Some(64),
                    depends_on: vec!["db".to_owned()],
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: true,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
                StackServiceSpec {
                    id: "web".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["/bin/web".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: Some(128),
                    depends_on: vec!["migrate".to_owned(), "cache".to_owned()],
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: Some(725),
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
            ],
        };

        let stream = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(2)).unwrap();
        let boot = bootstrap_stack_session(&mut session, &manifest, &[], Duration::from_secs(5))
            .expect("wave bootstrap succeeds");
        assert_eq!(boot.service_order, vec!["db", "cache", "migrate", "web"]);
        assert!(
            boot.services
                .iter()
                .find(|s| s.id == "db")
                .unwrap()
                .health_checked
        );
        assert!(
            boot.services
                .iter()
                .find(|s| s.id == "migrate")
                .unwrap()
                .health_checked
        );

        // Both wave-0 siblings (`db`, `cache`) must start BEFORE `db`'s exec health probe runs!
        let events = containers.events.lock().unwrap().clone();
        let cache_start = events.iter().position(|e| e == "start:cache").unwrap();
        let first_db_exec = events.iter().position(|e| e == "exec:db").unwrap();
        let migrate_start = events.iter().position(|e| e == "start:migrate").unwrap();
        let web_start = events.iter().position(|e| e == "start:web").unwrap();
        assert!(
            cache_start < first_db_exec,
            "wave 0 siblings must start before readiness waits: {events:?}"
        );
        assert!(first_db_exec < migrate_start && migrate_start < web_start);

        // Full in-VM stack restart: stops in reverse wave order, restarts in forward wave order.
        containers.events.lock().unwrap().clear();
        containers.migrate_polls.store(0, Ordering::SeqCst);
        let restarted =
            restart_stack_session(&mut session, &manifest, &[], None, Duration::from_secs(5))
                .expect("full stack restart succeeds");
        assert_eq!(restarted.len(), 4);
        assert_eq!(
            *containers.stop_graces.lock().unwrap(),
            [
                725,
                DEFAULT_CONTAINER_STOP_GRACE_MS,
                0,
                DEFAULT_CONTAINER_STOP_GRACE_MS
            ]
        );
        let rev_events = containers.events.lock().unwrap().clone();
        assert_eq!(
            &rev_events[..4],
            &[
                "stop_keep:web",
                "stop_keep:migrate",
                "stop_keep:cache",
                "stop_keep:db"
            ]
        );
        assert_eq!(&rev_events[4..6], &["start:db", "start:cache"]);

        // Single-service restart touches only `web` and preserves its writable layer.
        containers.events.lock().unwrap().clear();
        let single = restart_stack_session(
            &mut session,
            &manifest,
            &[],
            Some("web"),
            Duration::from_secs(5),
        )
        .expect("single service restart succeeds");
        assert_eq!(single.len(), 1);
        assert_eq!(containers.stop_graces.lock().unwrap().last(), Some(&725));
        assert_eq!(single[0].id, "web");
        assert_eq!(
            containers.events.lock().unwrap().as_slice(),
            &["stop_keep:web", "start:web"]
        );

        // Fail fast when `db` crashes before exec health passes.
        containers.fail_db_crash.store(true, Ordering::SeqCst);
        let crash_err = restart_stack_session(
            &mut session,
            &manifest,
            &[],
            Some("db"),
            Duration::from_secs(5),
        )
        .expect_err("crashed service must fail fast");
        assert!(crash_err.to_string().contains("exited with code 137"));
        containers.fail_db_crash.store(false, Ordering::SeqCst);

        // Fail fast when `migrate` exits non-zero.
        containers.fail_migrate_exit.store(true, Ordering::SeqCst);
        containers.migrate_polls.store(0, Ordering::SeqCst);
        let migrate_err = restart_stack_session(
            &mut session,
            &manifest,
            &[],
            Some("migrate"),
            Duration::from_secs(5),
        )
        .expect_err("non-zero init exit must fail fast");
        assert!(migrate_err.to_string().contains("non-zero code 42"));

        // Verify exec health probes received the service's configured environment.
        let expected_db_env = vec![
            "PGUSER=bench".to_owned(),
            "PATH=/usr/local/bin:/usr/bin:/bin".to_owned(),
        ];
        let exec_envs = containers.exec_envs.lock().unwrap().clone();
        assert!(!exec_envs.is_empty());
        assert!(
            exec_envs.iter().all(|env| env == &expected_db_env),
            "health exec must forward service env, got {exec_envs:?}"
        );

        // Verify aggregate restart deadline bounds stop grace_ms and RPC timeout and
        // prevents starting waves after the stop phase exhausts the timeout.
        containers.events.lock().unwrap().clear();
        containers.stop_graces.lock().unwrap().clear();
        containers.stop_delay_ms.store(90, Ordering::SeqCst);
        let timeout_err = restart_stack_session(
            &mut session,
            &manifest,
            &[],
            None,
            Duration::from_millis(60),
        )
        .expect_err("restart must stop once aggregate deadline expires during stop phase");
        let timeout_msg = timeout_err.to_string();
        assert!(
            timeout_msg.contains("timed out") || timeout_msg.contains("Deadline"),
            "unexpected timeout error: {timeout_msg}"
        );
        let graces = containers.stop_graces.lock().unwrap().clone();
        assert_eq!(
            graces.len(),
            1,
            "only first stop should run before deadline"
        );
        assert!(
            graces[0] <= 40,
            "stop grace_ms must be bounded by remaining restart timeout, got {}",
            graces[0]
        );
        let events_after_timeout = containers.events.lock().unwrap().clone();
        assert!(
            !events_after_timeout.iter().any(|e| e.starts_with("start:")),
            "no service may start after restart deadline expired: {events_after_timeout:?}"
        );
        containers.stop_delay_ms.store(0, Ordering::SeqCst);
        drop(session);
        drop(stream);

        // Reconnect on a clean stream to shut down the mock server cleanly.
        let shutdown_stream = UnixStream::connect(&sock).unwrap();
        let mut shutdown_session =
            Session::ready(&shutdown_stream, Duration::from_secs(5)).unwrap();
        let _ = shutdown_session.shutdown(false);
        drop(shutdown_session);
        drop(shutdown_stream);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stack_restart_verifies_admitted_manifest_digest_and_persists_partial_failure_state() {
        struct PartialFailContainers {
            stopped: Mutex<Vec<String>>,
            fail_start_id: Mutex<Option<String>>,
            next_pid: AtomicU64,
        }
        impl ContainerOps for PartialFailContainers {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                if self.fail_start_id.lock().unwrap().as_deref() == Some(input.id.as_str()) {
                    return Err(io::Error::other("injected start failure"));
                }
                let pid = (self.next_pid.fetch_add(1, Ordering::SeqCst) as u32) + 500;
                Ok(ContainerStartOutcome {
                    pid,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                let out = self.start_container(input)?;
                Ok(ContainerStartGenOutcome {
                    pid: out.pid,
                    generation: u64::from(out.pid),
                    erofs_mount_us: out.erofs_mount_us,
                    overlay_mount_us: out.overlay_mount_us,
                    start_us: out.start_us,
                })
            }
            fn exec_container(
                &self,
                _input: &ContainerExecInput,
            ) -> io::Result<ContainerExecOutcome> {
                Ok(ContainerExecOutcome {
                    exit_code: 0,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    exec_us: 5,
                })
            }
            fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
                Ok(Vec::new())
            }
            fn freeze_container(&self, _id: &str) -> io::Result<ContainerFreezeOutcome> {
                Ok(ContainerFreezeOutcome {
                    frozen: true,
                    elapsed_us: 5,
                })
            }
            fn thaw_container(&self, _id: &str) -> io::Result<ContainerFreezeOutcome> {
                Ok(ContainerFreezeOutcome {
                    frozen: false,
                    elapsed_us: 5,
                })
            }
            fn stop_container(&self, id: &str, _grace_ms: u32) -> io::Result<ContainerStopOutcome> {
                self.stopped.lock().unwrap().push(id.to_owned());
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 10,
                })
            }
            fn stop_container_keep_state(
                &self,
                id: &str,
                _grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                self.stopped.lock().unwrap().push(id.to_owned());
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 10,
                })
            }
        }

        let state_dir = short_temp_dir("hvm-rst-sec");
        let agent_sock = state_dir.join("agent.sock");
        let containers = Arc::new(PartialFailContainers {
            stopped: Mutex::new(Vec::new()),
            fail_start_id: Mutex::new(None),
            next_pid: AtomicU64::new(0),
        });
        let containers_srv = Arc::clone(&containers);
        let dir_srv = state_dir.clone();
        let listener = UnixListener::bind(&agent_sock).unwrap();
        let server = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000951".to_owned(),
                    "00000000-0000-4000-8000-000000000952".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_srv)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(containers_srv)
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(listener, agent);
        });

        let mut worker = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let worker_pid = worker.id();
        let worker_tok = process_start_token(worker_pid).unwrap();

        let mut manifest = sample_manifest();
        manifest.services[0].health_http_path = None;
        let digest = write_admitted_manifest(&state_dir, &manifest).unwrap();

        let initial_state = StackState {
            schema_version: 1,
            name: manifest.name.clone(),
            worker_pid,
            worker_start_token: worker_tok,
            proxy_pid: None,
            proxy_start_token: None,
            boot_uuid: "00000000-0000-4000-8000-000000000951".to_owned(),
            incarnation_uuid: "00000000-0000-4000-8000-000000000952".to_owned(),
            started_unix_ms: now_unix_ms(),
            agent_sock: agent_sock.clone(),
            control_sock: state_dir.join("control.sock"),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            service_order: vec!["db".to_owned(), "api".to_owned()],
            services: vec![
                StackServiceState {
                    id: "db".to_owned(),
                    pid: 101,
                    erofs_mount_us: 1,
                    overlay_mount_us: 1,
                    start_us: 1,
                    health_checked: false,
                    completed_init: false,
                    stop_signal: None,
                },
                StackServiceState {
                    id: "api".to_owned(),
                    pid: 102,
                    erofs_mount_us: 1,
                    overlay_mount_us: 1,
                    start_us: 1,
                    health_checked: false,
                    completed_init: false,
                    stop_signal: None,
                },
            ],
            forwards: Vec::new(),
            provisional: false,
            admitted_manifest_sha256: Some(digest),
            host_boot_id: host_boot_id().unwrap(),
        };
        write_atomic_json_file(&state_dir.join("stack-state.json"), &initial_state, 0o600).unwrap();

        // 1. Tampering with stack-admitted-manifest.json must fail closed BEFORE stopping any service.
        let mut tampered = manifest.clone();
        tampered.services[0].argv = vec!["/bin/evil".to_owned()];
        write_admitted_manifest(&state_dir, &tampered).unwrap();
        let tamper_err = stack_restart(&StackRestartOptions {
            state_dir: state_dir.clone(),
            service: None,
            timeout: Duration::from_secs(5),
        })
        .expect_err("tampered admitted manifest must be refused");
        assert!(tamper_err.to_string().contains("digest mismatch"));
        assert!(
            containers.stopped.lock().unwrap().is_empty(),
            "no container may be stopped before manifest digest verification succeeds"
        );

        // 2. Restore exact admitted manifest, inject failure on `api` restart:
        //    `db` restarts with a new PID (>= 500) and `api` must be dropped from stack-state.json.
        write_admitted_manifest(&state_dir, &manifest).unwrap();
        *containers.fail_start_id.lock().unwrap() = Some("api".to_owned());
        let partial_err = stack_restart(&StackRestartOptions {
            state_dir: state_dir.clone(),
            service: None,
            timeout: Duration::from_secs(5),
        })
        .expect_err("injected api start failure must return error");
        assert!(
            partial_err
                .to_string()
                .contains("restarting stack service container")
        );

        let persisted: StackState = load_stack_state_opt(&state_dir)
            .unwrap()
            .expect("stack-state.json retained");
        assert_eq!(persisted.services.len(), 1);
        assert_eq!(persisted.services[0].id, "db");
        assert_eq!(persisted.services[0].pid, 500);

        // Shut down mock agent and clean up.
        let stream = connect_ready_agent(&agent_sock, Duration::from_secs(2)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(2)).unwrap();
        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        let _ = worker.kill();
        let _ = worker.wait();
        server.join().unwrap();
        let _ = fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn stack_freeze_and_thaw_skip_completed_init_services() {
        struct InitFreezeContainers {
            toggled: Mutex<Vec<String>>,
            next_pid: AtomicU64,
        }
        impl ContainerOps for InitFreezeContainers {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                _input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                let pid = (self.next_pid.fetch_add(1, Ordering::SeqCst) as u32) + 700;
                Ok(ContainerStartOutcome {
                    pid,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn start_container_gen(
                &self,
                _input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                let seq = self.next_pid.fetch_add(1, Ordering::SeqCst);
                Ok(ContainerStartGenOutcome {
                    pid: (seq as u32) + 700,
                    generation: seq + 1,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn wait_container(
                &self,
                _id: &str,
                _generation: u64,
                _timeout_ms: u32,
            ) -> io::Result<AgentContainerWaitOutcome> {
                Ok(AgentContainerWaitOutcome {
                    exited: true,
                    exit_code: 0,
                    wait_us: 20,
                })
            }
            fn exec_container(
                &self,
                _input: &ContainerExecInput,
            ) -> io::Result<ContainerExecOutcome> {
                Ok(ContainerExecOutcome {
                    exit_code: 0,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    exec_us: 5,
                })
            }
            fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
                Ok(vec![
                    ContainerSummary {
                        id: "db".to_owned(),
                        pid: 700,
                        state: "running".to_owned(),
                        exit_code: 0,
                        memory_current_bytes: 0,
                    },
                    ContainerSummary {
                        id: "migrate".to_owned(),
                        pid: 701,
                        state: "exited".to_owned(),
                        exit_code: 0,
                        memory_current_bytes: 0,
                    },
                    ContainerSummary {
                        id: "web".to_owned(),
                        pid: 702,
                        state: "running".to_owned(),
                        exit_code: 0,
                        memory_current_bytes: 0,
                    },
                ])
            }
            fn freeze_container(&self, id: &str) -> io::Result<ContainerFreezeOutcome> {
                if id == "migrate" {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "cannot freeze exited container",
                    ));
                }
                self.toggled.lock().unwrap().push(format!("freeze:{id}"));
                Ok(ContainerFreezeOutcome {
                    frozen: true,
                    elapsed_us: 5,
                })
            }
            fn thaw_container(&self, id: &str) -> io::Result<ContainerFreezeOutcome> {
                if id == "migrate" {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "cannot thaw exited container",
                    ));
                }
                self.toggled.lock().unwrap().push(format!("thaw:{id}"));
                Ok(ContainerFreezeOutcome {
                    frozen: false,
                    elapsed_us: 5,
                })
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
                    stop_us: 10,
                })
            }
        }

        let state_dir = short_temp_dir("hvm-init-frz");
        let agent_sock = state_dir.join("agent.sock");
        let containers = Arc::new(InitFreezeContainers {
            toggled: Mutex::new(Vec::new()),
            next_pid: AtomicU64::new(0),
        });
        let containers_srv = Arc::clone(&containers);
        let dir_srv = state_dir.clone();
        let listener = UnixListener::bind(&agent_sock).unwrap();
        let server = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000961".to_owned(),
                    "00000000-0000-4000-8000-000000000962".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_srv)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(containers_srv)
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(listener, agent);
        });

        let mut worker = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let worker_pid = worker.id();
        let worker_tok = process_start_token(worker_pid).unwrap();

        let manifest = StackManifest {
            name: "init-freeze-stack".to_owned(),
            internet: false,
            cpus: 2,
            memory_mib: 512,
            rootfs: None,
            agent: None,
            owner_token: None,
            disks: Vec::new(),
            shares: Vec::new(),
            services: vec![
                StackServiceSpec {
                    id: "db".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["/bin/db".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: None,
                    depends_on: Vec::new(),
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
                StackServiceSpec {
                    id: "migrate".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["/bin/migrate".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: None,
                    depends_on: vec!["db".to_owned()],
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: true,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
                StackServiceSpec {
                    id: "web".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["/bin/web".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: None,
                    depends_on: vec!["migrate".to_owned()],
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
            ],
        };

        let boot_stream = connect_ready_agent(&agent_sock, Duration::from_secs(2)).unwrap();
        let mut boot_session = Session::ready(&boot_stream, Duration::from_secs(2)).unwrap();
        let bootstrap =
            bootstrap_stack_session(&mut boot_session, &manifest, &[], Duration::from_secs(5))
                .expect("bootstrap with init service must succeed");
        drop(boot_session);
        drop(boot_stream);

        assert_eq!(bootstrap.service_order, vec!["db", "migrate", "web"]);
        assert!(!bootstrap.services[0].completed_init);
        assert!(bootstrap.services[1].completed_init);
        assert!(!bootstrap.services[2].completed_init);

        let digest = write_admitted_manifest(&state_dir, &manifest).unwrap();
        let state = StackState {
            schema_version: 1,
            name: manifest.name.clone(),
            worker_pid,
            worker_start_token: worker_tok,
            proxy_pid: None,
            proxy_start_token: None,
            boot_uuid: "00000000-0000-4000-8000-000000000961".to_owned(),
            incarnation_uuid: "00000000-0000-4000-8000-000000000962".to_owned(),
            started_unix_ms: now_unix_ms(),
            agent_sock: agent_sock.clone(),
            control_sock: state_dir.join("control.sock"),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            service_order: bootstrap.service_order,
            services: bootstrap.services,
            forwards: Vec::new(),
            provisional: false,
            admitted_manifest_sha256: Some(digest),
            host_boot_id: host_boot_id().unwrap(),
        };
        write_atomic_json_file(&state_dir.join("stack-state.json"), &state, 0o600).unwrap();

        let freeze_report = stack_freeze(&StackServiceToggleOptions {
            state_dir: state_dir.clone(),
            service: None,
        })
        .expect("stack-wide freeze must skip completed init service");
        assert_eq!(
            freeze_report
                .services
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            vec!["web", "db"]
        );

        let thaw_report = stack_thaw(&StackServiceToggleOptions {
            state_dir: state_dir.clone(),
            service: None,
        })
        .expect("stack-wide thaw must skip completed init service");
        assert_eq!(
            thaw_report
                .services
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            vec!["db", "web"]
        );

        assert_eq!(
            containers.toggled.lock().unwrap().as_slice(),
            &["freeze:web", "freeze:db", "thaw:db", "thaw:web"]
        );

        let stream = connect_ready_agent(&agent_sock, Duration::from_secs(2)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(2)).unwrap();
        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        let _ = worker.kill();
        let _ = worker.wait();
        server.join().unwrap();
        let _ = fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn stack_restart_preserves_writable_state_and_refuses_without_persist_capability() {
        #[derive(Default)]
        struct StatefulOverlayMock {
            active: Mutex<BTreeMap<String, String>>,
            preserved: Mutex<BTreeMap<String, String>>,
            keep_stops: Mutex<Vec<String>>,
            destructive_stops: Mutex<Vec<String>>,
            next_pid: AtomicU64,
        }
        impl ContainerOps for StatefulOverlayMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                let data = self
                    .preserved
                    .lock()
                    .unwrap()
                    .remove(&input.id)
                    .unwrap_or_else(|| "empty".to_owned());
                self.active.lock().unwrap().insert(input.id.clone(), data);
                let pid = (self.next_pid.fetch_add(1, Ordering::SeqCst) as u32) + 800;
                Ok(ContainerStartOutcome {
                    pid,
                    erofs_mount_us: 5,
                    overlay_mount_us: 5,
                    start_us: 10,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                let out = self.start_container(input)?;
                Ok(ContainerStartGenOutcome {
                    pid: out.pid,
                    generation: u64::from(out.pid),
                    erofs_mount_us: out.erofs_mount_us,
                    overlay_mount_us: out.overlay_mount_us,
                    start_us: out.start_us,
                })
            }
            fn exec_container(
                &self,
                input: &ContainerExecInput,
            ) -> io::Result<ContainerExecOutcome> {
                let mut active = self.active.lock().unwrap();
                let Some(state) = active.get_mut(&input.id) else {
                    return Err(io::Error::from(io::ErrorKind::NotFound));
                };
                if input.argv.first().map(String::as_str) == Some("write") {
                    *state = input
                        .argv
                        .get(1)
                        .cloned()
                        .unwrap_or_else(|| "written".to_owned());
                }
                Ok(ContainerExecOutcome {
                    exit_code: 0,
                    stdout: state.as_bytes().to_vec(),
                    stderr: Vec::new(),
                    exec_us: 5,
                })
            }
            fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
                Ok(self
                    .active
                    .lock()
                    .unwrap()
                    .keys()
                    .enumerate()
                    .map(|(i, id)| ContainerSummary {
                        id: id.clone(),
                        pid: 800 + (i as u32),
                        state: "running".to_owned(),
                        exit_code: 0,
                        memory_current_bytes: 0,
                    })
                    .collect())
            }
            fn stop_container(&self, id: &str, _grace_ms: u32) -> io::Result<ContainerStopOutcome> {
                self.destructive_stops.lock().unwrap().push(id.to_owned());
                self.active.lock().unwrap().remove(id);
                self.preserved.lock().unwrap().remove(id);
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 10,
                })
            }
            fn stop_container_keep_state(
                &self,
                id: &str,
                _grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                self.keep_stops.lock().unwrap().push(id.to_owned());
                if let Some(data) = self.active.lock().unwrap().remove(id) {
                    self.preserved.lock().unwrap().insert(id.to_owned(), data);
                }
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 10,
                })
            }
        }

        let dir = short_temp_dir("hvm-persist");
        let sock = dir.join("agent.sock");
        let containers = Arc::new(StatefulOverlayMock::default());
        let containers_srv = Arc::clone(&containers);
        let dir_srv = dir.clone();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000971".to_owned(),
                    "00000000-0000-4000-8000-000000000972".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_srv)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(containers_srv)
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(listener, agent);
        });

        let mut manifest = sample_manifest();
        manifest.services.retain(|s| s.id == "db");
        manifest.services[0].health_http_path = None;

        // 1. Session with CAP_BOOTSTRAP | CAP_CONTAINER (no CAP_CONTAINER_PERSIST) still supports
        //    bootstrap but must refuse in-VM restart fail-closed before stopping any service.
        let no_persist_stream = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut no_persist_session = Session::offer(
            &no_persist_stream,
            Duration::from_secs(2),
            (1, hack_vm_protocol::VERSION),
            CAP_BOOTSTRAP | CAP_CONTAINER,
        )
        .unwrap();
        bootstrap_stack_session(
            &mut no_persist_session,
            &manifest,
            &[],
            Duration::from_secs(5),
        )
        .expect("bootstrap must remain compatible with CAP_CONTAINER-only agents");
        let err = restart_stack_session(
            &mut no_persist_session,
            &manifest,
            &[],
            None,
            Duration::from_secs(5),
        )
        .expect_err("restart without CAP_CONTAINER_PERSIST must fail closed");
        assert!(matches!(
            err,
            VmmError::MissingCapability { required, .. }
                if required == (CAP_CONTAINER | CAP_CONTAINER_PERSIST)
        ));
        assert!(containers.keep_stops.lock().unwrap().is_empty());
        assert!(containers.destructive_stops.lock().unwrap().is_empty());
        no_persist_session.container_stop("db", 500).unwrap();
        containers.destructive_stops.lock().unwrap().clear();
        drop(no_persist_session);
        drop(no_persist_stream);

        // 2. Full session: start -> write state -> restart -> state survives -> destructive stop clears.
        let stream = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(2)).unwrap();
        bootstrap_stack_session(&mut session, &manifest, &[], Duration::from_secs(5)).unwrap();
        let wrote = session
            .container_exec(ContainerExecSpec {
                id: "db".to_owned(),
                argv: vec!["write".to_owned(), "row=persisted".to_owned()],
                env: Vec::new(),
                workdir: "/".to_owned(),
                timeout_ms: 1_000,
                max_output_bytes: 1_024,
            })
            .unwrap();
        assert_eq!(wrote.stdout, b"row=persisted");

        restart_stack_session(
            &mut session,
            &manifest,
            &[],
            Some("db"),
            Duration::from_secs(5),
        )
        .expect("restart with CAP_CONTAINER_PERSIST must succeed");
        assert_eq!(containers.keep_stops.lock().unwrap().as_slice(), &["db"]);
        assert!(containers.destructive_stops.lock().unwrap().is_empty());

        let after_restart = session
            .container_exec(ContainerExecSpec {
                id: "db".to_owned(),
                argv: vec!["read".to_owned()],
                env: Vec::new(),
                workdir: "/".to_owned(),
                timeout_ms: 1_000,
                max_output_bytes: 1_024,
            })
            .unwrap();
        assert_eq!(
            after_restart.stdout, b"row=persisted",
            "writable container state must survive in-VM restart"
        );

        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stack_restart_fails_closed_on_keep_state_conflict_even_when_ps_is_empty() {
        #[derive(Default)]
        struct ConflictKeepStateMock {
            starts: Mutex<Vec<String>>,
        }
        impl ContainerOps for ConflictKeepStateMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                self.starts.lock().unwrap().push(input.id.clone());
                Ok(ContainerStartOutcome {
                    pid: 850,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                let out = self.start_container(input)?;
                Ok(ContainerStartGenOutcome {
                    pid: out.pid,
                    generation: 1,
                    erofs_mount_us: out.erofs_mount_us,
                    overlay_mount_us: out.overlay_mount_us,
                    start_us: out.start_us,
                })
            }
            fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
                // Simulates the registry slot already having been removed after a busy unmount
                // discarded the writable layer.
                Ok(Vec::new())
            }
            fn stop_container_keep_state(
                &self,
                _id: &str,
                _grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "overlay busy during keep-state stop; writable state discarded",
                ))
            }
        }

        let dir = short_temp_dir("hvm-keep-conf");
        let sock = dir.join("agent.sock");
        let containers = Arc::new(ConflictKeepStateMock::default());
        let containers_srv = Arc::clone(&containers);
        let dir_srv = dir.clone();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000975".to_owned(),
                    "00000000-0000-4000-8000-000000000976".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_srv)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(containers_srv)
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(listener, agent);
        });

        let mut manifest = sample_manifest();
        manifest.services.retain(|s| s.id == "db");
        manifest.services[0].health_http_path = None;

        let stream = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(2)).unwrap();
        let err = restart_stack_session(
            &mut session,
            &manifest,
            &[],
            Some("db"),
            Duration::from_secs(2),
        )
        .expect_err("Conflict from ContainerStopKeepState must fail closed without restarting");
        assert!(
            err.to_string().contains("conflict"),
            "expected conflict error, got: {err}"
        );
        assert!(
            containers.starts.lock().unwrap().is_empty(),
            "must not call ContainerStart after a keep-state Conflict"
        );

        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bootstrap_stack_session_enforces_aggregate_timeout_across_starts() {
        struct SlowStartContainers;
        impl ContainerOps for SlowStartContainers {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                _input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                thread::sleep(Duration::from_millis(80));
                Ok(ContainerStartOutcome {
                    pid: 901,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 80_000,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                let out = self.start_container(input)?;
                Ok(ContainerStartGenOutcome {
                    pid: out.pid,
                    generation: 1,
                    erofs_mount_us: out.erofs_mount_us,
                    overlay_mount_us: out.overlay_mount_us,
                    start_us: out.start_us,
                })
            }
        }

        let dir = short_temp_dir("hvm-up-tmo");
        let sock = dir.join("agent.sock");
        let dir_srv = dir.clone();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000981".to_owned(),
                    "00000000-0000-4000-8000-000000000982".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_srv)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(Arc::new(SlowStartContainers))
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(listener, agent);
        });

        let mut manifest = sample_manifest();
        manifest.services[0].health_http_path = None;
        let stream = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(2)).unwrap();
        let err = bootstrap_stack_session(&mut session, &manifest, &[], Duration::from_millis(90))
            .expect_err("second service start must fail when aggregate stack_up budget is spent");
        let msg = err.to_string();
        assert!(
            msg.contains("timed out") || msg.contains("Deadline"),
            "expected aggregate stack_up timeout, got: {msg}"
        );

        drop(session);
        drop(stream);
        let shutdown_stream = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut shutdown_session =
            Session::ready(&shutdown_stream, Duration::from_secs(2)).unwrap();
        let _ = shutdown_session.shutdown(false);
        drop(shutdown_session);
        drop(shutdown_stream);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn port_proxy_signals_readiness_over_inherited_pipe_without_file_and_proxies_traffic() {
        let dir = short_temp_dir("hvm-prx-fd");
        let uds_path = dir.join("svc.sock");
        let uds_listener = UnixListener::bind(&uds_path).unwrap();
        let echo_thread = thread::spawn(move || {
            let (mut stream, _) = uds_listener.accept().unwrap();
            let mut buf = [0u8; 64];
            let n = stream.read(&mut buf).unwrap();
            stream.write_all(&buf[..n]).unwrap();
        });

        let spec = ProxySpec {
            bindings: vec![ProxyBindingSpec {
                service_id: "web".to_owned(),
                host_port: 0,
                guest_port: 8080,
                vsock_port: 6000,
                host_socket_path: uds_path.clone(),
            }],
        };

        let (ready_r, ready_w) = create_cloexec_pipe().unwrap();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let spec_clone = spec.clone();
        let proxy_thread =
            thread::spawn(move || run_port_proxy_loop_to_fd(&spec_clone, ready_w, &stop_clone));

        let report = wait_for_proxy_ready_fd(
            &ready_r,
            Some(std::process::id()),
            process_start_token(std::process::id()),
            Some(&spec),
            None,
            Duration::from_secs(2),
        )
        .expect("pipe readiness report must succeed immediately");
        assert_eq!(report.pid, std::process::id());
        assert_ne!(report.start_token, 0);
        assert_eq!(report.bindings.len(), 1);
        let host_port = report.bindings[0].host_port;
        assert_ne!(host_port, 0);
        // No readiness file is created on disk in pipe mode.
        assert!(!dir.join("proxy-ready.json").exists());

        // Verify live TCP-to-UDS forwarding over the bound port.
        let mut client = TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], host_port)),
            Duration::from_secs(2),
        )
        .unwrap();
        client.write_all(b"ping-pipe").unwrap();
        let mut reply = [0u8; 9];
        client.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"ping-pipe");

        stop_flag.store(true, Ordering::SeqCst);
        proxy_thread.join().unwrap().unwrap();
        echo_thread.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wait_for_proxy_ready_fd_rejects_eof_oversized_identity_binding_and_release_failures() {
        // 1. Early EOF without payload fails closed.
        let (r1, w1) = create_cloexec_pipe().unwrap();
        drop(w1);
        let eof_err = wait_for_proxy_ready_fd(
            &r1,
            Some(1234),
            None,
            None,
            None,
            Duration::from_millis(200),
        )
        .expect_err("empty EOF must fail");
        assert!(eof_err.to_string().contains("closed readiness pipe"));

        // 2. Oversized payload > MAX_PERSISTED_JSON_BYTES fails closed.
        let (r2, w2) = create_cloexec_pipe().unwrap();
        let writer = thread::spawn(move || {
            let huge = vec![b'x'; (MAX_PERSISTED_JSON_BYTES as usize) + 64];
            let _ = write_all_fd(w2.as_raw_fd(), &huge);
        });
        let big_err = wait_for_proxy_ready_fd(&r2, None, None, None, None, Duration::from_secs(2))
            .expect_err("oversized payload must fail");
        writer.join().unwrap();
        assert!(big_err.to_string().contains("size limit"));

        // 3. PID mismatch fails closed.
        let (r3, w3) = create_cloexec_pipe().unwrap();
        let mismatch = ProxyReadyReport {
            pid: 999_999,
            start_token: 42,
            bindings: Vec::new(),
        };
        write_all_fd(w3.as_raw_fd(), &serde_json::to_vec(&mismatch).unwrap()).unwrap();
        drop(w3);
        let pid_err =
            wait_for_proxy_ready_fd(&r3, Some(111_111), None, None, None, Duration::from_secs(2))
                .expect_err("PID mismatch must fail closed");
        assert!(pid_err.to_string().contains("pid mismatch"));

        // 4. Nonzero start_token mismatch fails closed.
        let (r4, w4) = create_cloexec_pipe().unwrap();
        write_all_fd(w4.as_raw_fd(), &serde_json::to_vec(&mismatch).unwrap()).unwrap();
        drop(w4);
        let tok_err = wait_for_proxy_ready_fd(
            &r4,
            Some(999_999),
            Some(99),
            None,
            None,
            Duration::from_secs(2),
        )
        .expect_err("start_token mismatch must fail closed");
        assert!(tok_err.to_string().contains("start_token mismatch"));

        // 5. Binding mismatch against admitted ProxySpec fails closed (including wrong fixed port).
        let spec = ProxySpec {
            bindings: vec![ProxyBindingSpec {
                service_id: "web".to_owned(),
                host_port: 8080,
                guest_port: 3000,
                vsock_port: 6000,
                host_socket_path: PathBuf::from("/tmp/fwd.sock"),
            }],
        };
        let (r5, w5) = create_cloexec_pipe().unwrap();
        let bad_binding = ProxyReadyReport {
            pid: 999_999,
            start_token: 42,
            bindings: vec![BoundForward {
                service_id: "web".to_owned(),
                host_port: 9090,
                guest_port: 3000,
                vsock_port: 6000,
                host_socket_path: PathBuf::from("/tmp/fwd.sock"),
            }],
        };
        write_all_fd(w5.as_raw_fd(), &serde_json::to_vec(&bad_binding).unwrap()).unwrap();
        drop(w5);
        let bind_err = wait_for_proxy_ready_fd(
            &r5,
            Some(999_999),
            Some(42),
            Some(&spec),
            None,
            Duration::from_secs(2),
        )
        .expect_err("mismatched host_port must fail closed");
        assert!(
            bind_err
                .to_string()
                .contains("did not match admitted forward spec")
        );

        // 6. Silent open pipe times out cleanly.
        let (r6, _w6) = create_cloexec_pipe().unwrap();
        let tmo_err =
            wait_for_proxy_ready_fd(&r6, None, None, None, None, Duration::from_millis(40))
                .expect_err("silent pipe must time out");
        assert!(tmo_err.to_string().contains("timed out"));

        // 7. Ownership release gate: EOF (launcher death before publication) & bad byte fail closed;
        //    expected release byte succeeds cleanly.
        let (rel_r1, rel_w1) = create_cloexec_pipe().unwrap();
        drop(rel_w1);
        assert!(await_proxy_ownership_release(rel_r1).is_err());

        let (rel_r2, rel_w2) = create_cloexec_pipe().unwrap();
        write_all_fd(rel_w2.as_raw_fd(), b"X").unwrap();
        drop(rel_w2);
        assert!(await_proxy_ownership_release(rel_r2).is_err());

        let (rel_r3, rel_w3) = create_cloexec_pipe().unwrap();
        write_all_fd(rel_w3.as_raw_fd(), &[PROXY_OWNERSHIP_RELEASE_BYTE]).unwrap();
        drop(rel_w3);
        assert!(await_proxy_ownership_release(rel_r3).is_ok());
    }

    #[test]
    fn an_unbound_record_needs_more_than_a_matching_process() {
        use VerifiedProcessState::{Alive, ExitedOrReplaced, Unknown};
        for (state, proves, expected) in [
            (ExitedOrReplaced, false, Unbound::Gone),
            (Alive, true, Unbound::Proven),
            (Alive, false, Unbound::Uncertain),
            (Unknown, true, Unbound::Uncertain),
            (Unknown, false, Unbound::Uncertain),
        ] {
            assert_eq!(
                classify_unbound(state, || proves),
                expected,
                "{state:?} {proves}"
            );
        }
    }

    /// A record as builds before the host boot field wrote it.
    fn unbound_record(
        state_dir: &Path,
        worker: (u32, u64),
        proxy: Option<(u32, u64)>,
    ) -> serde_json::Value {
        serde_json::json!({
            "schema_version": 1, "name": "demo",
            "worker_pid": worker.0, "worker_start_token": worker.1,
            "proxy_pid": proxy.map(|p| p.0), "proxy_start_token": proxy.map(|p| p.1),
            "boot_uuid": "00000000-0000-4000-8000-000000000601",
            "incarnation_uuid": "00000000-0000-4000-8000-000000000602",
            "started_unix_ms": 1, "agent_sock": state_dir.join("agent.sock"),
            "control_sock": state_dir.join("control.sock"),
            "libkrun_path": "/tmp/libkrun.so", "service_order": [], "services": [],
            "forwards": [],
        })
    }

    fn down(state_dir: &Path) -> Result<StackDownReport, VmmError> {
        stack_down(&StackDownOptions {
            state_dir: state_dir.to_path_buf(),
            timeout: Duration::from_millis(100),
        })
    }

    #[test]
    fn a_record_from_another_boot_never_signals_the_process_that_has_its_pid() {
        let state_dir = short_temp_dir("hvmm-stk-boot");
        let mut other = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let (pid, token) = (other.id(), process_start_token(other.id()).unwrap());
        let mut record = unbound_record(&state_dir, (pid, token), None);
        record["host_boot_id"] = serde_json::json!("00000000-0000-4000-8000-0000000000ff");
        write_atomic_json_file(&state_dir.join("stack-state.json"), &record, 0o600).unwrap();
        assert!(!stack_ps(&state_dir).unwrap().running);
        assert_eq!(
            settled_process_state(pid, FOREIGN_BOOT_TOKEN),
            VerifiedProcessState::ExitedOrReplaced
        );
        assert!(!down(&state_dir).unwrap().was_running);
        assert!(!state_dir.join("stack-state.json").exists());
        assert!(verify_process_alive(pid, token));
        let _ = other.kill();
        let _ = other.wait();
        fs::remove_dir_all(&state_dir).unwrap();
    }

    #[test]
    fn an_unreadable_start_time_is_never_evidence_that_a_process_is_gone() {
        use ProcessTokenProbe::{Running, Unavailable, ZombieOrDead};
        let settle = |reads: &[ProcessTokenProbe], exists: fn() -> io::Result<bool>, proof| {
            let mut reads = reads.iter().copied();
            let mut last = Unavailable;
            settle_unbound_with(
                Duration::from_millis(50),
                || {
                    last = reads.next().unwrap_or(last);
                    identify_process_from_probe(7, |_| exists(), |_| last)
                },
                |token| {
                    assert_eq!(token, 41, "proof must use the token that was read");
                    proof
                },
            )
        };
        let live = || Ok(true);
        let absent = || Ok(false);
        let denied = || Err(io::Error::from(io::ErrorKind::PermissionDenied));
        // The first read fails and the next one finds a live process.
        assert_eq!(
            settle(&[Unavailable, Running(41)], live, true),
            (Unbound::Proven, 41)
        );
        assert_eq!(
            settle(&[Unavailable, Running(41)], live, false),
            (Unbound::Uncertain, 41)
        );
        assert_eq!(settle(&[Unavailable], live, true).0, Unbound::Uncertain);
        assert_eq!(settle(&[Unavailable], denied, true).0, Unbound::Uncertain);
        // Only positive absence is gone.
        for reads in [&[Unavailable][..], &[ZombieOrDead]] {
            assert_eq!(
                settle(reads, absent, true),
                (Unbound::Gone, FOREIGN_BOOT_TOKEN)
            );
        }
        assert_eq!(
            settle(&[Unavailable, ZombieOrDead], live, true).0,
            Unbound::Gone
        );
    }

    #[test]
    fn an_unreadable_process_never_starts_a_recovery_or_a_partial_stop() {
        use VerifiedProcessState::{Alive, ExitedOrReplaced, Unknown};
        for (reads, expected) in [
            (&[Unknown, Alive][..], Alive),
            (&[Unknown, ExitedOrReplaced], ExitedOrReplaced),
            (&[Unknown], Unknown),
        ] {
            let mut reads = reads.iter().copied();
            let mut last = Unknown;
            let state = readable_state(Duration::from_millis(50), || {
                last = reads.next().unwrap_or(last);
                last
            });
            assert_eq!(state, expected);
        }
        // No host can inspect this PID or prove that it is absent.
        let unreadable = (u32::MAX, 7);
        assert_eq!(
            inspect_verified_process_state(unreadable.0, unreadable.1),
            Unknown
        );
        let state_dir = short_temp_dir("hvmm-stk-unr");
        let path = state_dir.join("stack-state.json");
        let manifest = state_dir.join("m.json");
        write_atomic_json_file(&manifest, &sample_manifest(), 0o600).unwrap();
        let mut other = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let live = (other.id(), process_start_token(other.id()).unwrap());
        let mut failures = Vec::new();
        for (worker, proxy) in [(unreadable, live), (live, unreadable)] {
            let mut record = unbound_record(&state_dir, worker, Some(proxy));
            record["host_boot_id"] = serde_json::json!(host_boot_id().unwrap());
            write_atomic_json_file(&path, &record, 0o600).unwrap();
            let before = fs::read(&path).unwrap();
            let up = stack_up(&StackUpOptions {
                manifest_path: manifest.clone(),
                state_dir: state_dir.clone(),
                libkrun_path: PathBuf::from("/tmp/libkrun.so"),
                timeout: Duration::from_secs(1),
            });
            let mut errors = vec![up.err(), down(&state_dir).err()];
            // Exercise both hosts' status rules here, and this host's own below.
            let state = load_stack_state_opt(&state_dir).unwrap().unwrap();
            let expected = (worker == live, proxy == live);
            errors.push(state.reported_processes(false).err());
            let hidden = state.reported_processes(true).ok();
            if hidden != Some(expected) {
                failures.push(format!("{hidden:?} instead of {expected:?}"));
            }
            let ps = stack_ps(&state_dir);
            if cfg!(target_os = "macos") {
                let ps = ps
                    .map(|ps| (ps.running, ps.worker_pid, ps.proxy_running, ps.proxy_pid))
                    .map_err(|error| error.to_string());
                let pid = |alive: bool| alive.then_some(live.0);
                let status = (expected.0, pid(expected.0), expected.1, pid(expected.1));
                if ps != Ok(status) {
                    failures.push(format!("{ps:?} instead of {status:?}"));
                }
            } else {
                errors.push(ps.err());
            }
            for error in errors {
                let text = error.map(|error| error.to_string()).unwrap_or_default();
                if !text.contains("(pid=4294967295) identity could not be read") {
                    failures.push(text);
                }
            }
            if fs::read(&path).ok() != Some(before) || !verify_process_alive(live.0, live.1) {
                failures.push(format!("{worker:?} {proxy:?} was changed"));
            }
        }
        if matches!(other.try_wait(), Ok(None)) {
            let _ = other.kill();
            let _ = other.wait();
        }
        fs::remove_dir_all(&state_dir).unwrap();
        assert!(failures.is_empty(), "{failures:?}");
    }

    #[cfg(target_os = "linux")]
    const STAND_IN: &str = "HACK_VMM_TEST_STAND_IN";

    /// Let this test binary run with a real launch command line. The loader calls
    /// this before libtest reads the arguments. Without the variable it returns.
    #[cfg(target_os = "linux")]
    #[used]
    #[unsafe(link_section = ".init_array")]
    static WAIT_AS_STAND_IN: extern "C" fn() = {
        extern "C" fn wait() {
            // SAFETY: `getenv` reads a constant C string, and `pause` only waits.
            unsafe {
                if !libc::getenv(c"HACK_VMM_TEST_STAND_IN".as_ptr()).is_null() {
                    loop {
                        libc::pause();
                    }
                }
            }
        }
        wait
    };

    /// An owned child that never outlives its test, including after a panic. The
    /// inspection under test can already have reaped it.
    struct Owned(std::process::Child);

    impl Owned {
        fn id(&self) -> (u32, u64) {
            (self.0.id(), process_start_token(self.0.id()).unwrap())
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // Once reaped, the PID can belong to someone else.
            if matches!(self.0.try_wait(), Ok(None)) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    /// A finished record of this boot whose proxy start time was lost.
    #[test]
    fn a_live_proxy_without_a_start_time_stops_nothing() {
        let state_dir = short_temp_dir("hvmm-stk-dmg");
        let path = state_dir.join("stack-state.json");
        let manifest = state_dir.join("m.json");
        write_atomic_json_file(&manifest, &sample_manifest(), 0o600).unwrap();
        let sleeper = || Owned(Command::new("/bin/sleep").arg("60").spawn().unwrap());
        let (worker, proxy, ended) = (sleeper(), sleeper(), sleeper().id());
        let damaged = |worker, proxy: u32, token: Option<u64>| {
            let mut record = unbound_record(&state_dir, worker, Some((proxy, 0)));
            record["proxy_start_token"] = serde_json::json!(token);
            record["host_boot_id"] = serde_json::json!(host_boot_id().unwrap());
            write_atomic_json_file(&path, &record, 0o600).unwrap();
            fs::read(&path).unwrap()
        };
        for token in [None, Some(0)] {
            // Neither a stop nor the recovery of an ended worker may go on.
            for worker in [worker.id(), ended] {
                let before = damaged(worker, proxy.id().0, token);
                let up = || {
                    stack_up(&StackUpOptions {
                        manifest_path: manifest.clone(),
                        state_dir: state_dir.clone(),
                        libkrun_path: PathBuf::from("/tmp/libkrun.so"),
                        timeout: Duration::from_secs(1),
                    })
                };
                let mut errors = vec![down(&state_dir).unwrap_err()];
                if worker == ended {
                    errors.push(up().unwrap_err());
                }
                for error in errors {
                    let text = error.to_string();
                    let named = format!("port-proxy (pid={}) has no recorded start", proxy.id().0);
                    assert!(text.contains(&named), "{text}");
                }
                assert_eq!(fs::read(&path).unwrap(), before);
            }
            for process in [&worker, &proxy] {
                let (pid, token) = process.id();
                assert!(verify_process_alive(pid, token));
            }
        }
        // A proxy that is known to be gone does not keep its VM from stopping.
        let (pid, token) = worker.id();
        damaged((pid, token), ended.0, None);
        assert!(down(&state_dir).unwrap().was_running);
        assert!(!path.exists() && !verify_process_alive(pid, token));
        fs::remove_dir_all(&state_dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    fn open(path: &Path) -> fs::File {
        fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .unwrap()
    }

    #[cfg(target_os = "linux")]
    fn stand_in(args: &[&std::ffi::OsStr], input: Stdio, output: Option<&fs::File>) -> Owned {
        let stream = || output.map_or_else(Stdio::null, |f| f.try_clone().unwrap().into());
        Owned(
            Command::new(env::current_exe().unwrap())
                .args(args)
                .env(STAND_IN, "1")
                .stdin(input)
                .stdout(stream())
                .stderr(stream())
                .spawn()
                .unwrap(),
        )
    }

    /// Hold the worker's lock only through the child's inherited descriptor.
    #[cfg(target_os = "linux")]
    fn locked(path: &Path) -> Stdio {
        let file = open(path);
        // SAFETY: `file` is an open descriptor owned here.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        assert_eq!(rc, 0, "lock the owned fixture");
        file.into()
    }

    #[cfg(target_os = "linux")]
    fn worker_args(dir: &Path) -> [&std::ffi::OsStr; 3] {
        use std::ffi::OsStr;
        [
            OsStr::new("--internal-vmm-stack-worker"),
            OsStr::new("--state-dir"),
            dir.as_os_str(),
        ]
    }

    #[cfg(target_os = "linux")]
    fn gone() -> (u32, u64) {
        let process = Owned(Command::new("/bin/sleep").arg("30").spawn().unwrap());
        process.id()
    }

    /// Every operation must refuse, name exactly these processes, and leave both
    /// the record and each live process as they were.
    #[cfg(target_os = "linux")]
    fn assert_refused(state_dir: &Path, record: &serde_json::Value, named: &str, live: &[&Owned]) {
        let path = state_dir.join("stack-state.json");
        write_atomic_json_file(&path, record, 0o600).unwrap();
        let before = fs::read(&path).unwrap();
        let ids: Vec<_> = live.iter().map(|process| process.id()).collect();
        let manifest = state_dir.join("m.json");
        write_atomic_json_file(&manifest, &sample_manifest(), 0o600).unwrap();
        let up = stack_up(&StackUpOptions {
            manifest_path: manifest,
            state_dir: state_dir.to_path_buf(),
            libkrun_path: PathBuf::from("/tmp/libkrun.so"),
            timeout: Duration::from_secs(1),
        });
        for error in [stack_ps(state_dir).err(), down(state_dir).err(), up.err()] {
            let text = error.expect("an uncertain owner must refuse").to_string();
            assert!(
                text.starts_with(&format!(
                    "VMM supervisor error while {UNCERTAIN_OWNER}: {named};"
                )),
                "{named}: {text}"
            );
        }
        assert_eq!(fs::read(&path).unwrap(), before, "{named}");
        for (pid, token) in ids {
            assert!(verify_process_alive(pid, token), "{named}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_uncertain_unbound_process_keeps_its_record_and_is_never_signalled() {
        use std::ffi::OsStr;
        let state_dir = short_temp_dir("hvmm-stk-unb");
        let other_dir = short_temp_dir("hvmm-stk-oth");
        let lock = state_dir.join(".agent.sock.lock");
        let role = worker_args(&state_dir);
        let shifted = [&[OsStr::new("--other")][..], &role[..]].concat();
        let cases = [
            // Unrelated, then the right arguments without the lock.
            Owned(Command::new("/bin/sleep").arg("60").spawn().unwrap()),
            stand_in(&role, open(&lock).into(), None),
            // The arguments in another position, then another stack's worker.
            stand_in(&shifted, open(&lock).into(), None),
            stand_in(
                &worker_args(&other_dir),
                locked(&other_dir.join(".agent.sock.lock")),
                None,
            ),
        ];
        for process in &cases {
            let (pid, token) = process.id();
            // A missing start time must not weaken the check.
            for token in [token, 0] {
                assert_refused(
                    &state_dir,
                    &unbound_record(&state_dir, (pid, token), None),
                    &format!("worker={pid}"),
                    &[process],
                );
                assert_refused(
                    &state_dir,
                    &unbound_record(&state_dir, gone(), Some((pid, token))),
                    &format!("proxy={pid}"),
                    &[process],
                );
            }
        }
        // Reading the log is not writing to it.
        let log = state_dir.join("proxy.log");
        let spec = state_dir.join("proxy-spec.json");
        let args = [
            OsStr::new("--internal-vmm-port-proxy"),
            OsStr::new("--spec"),
            spec.as_os_str(),
        ];
        drop(open(&log));
        let reader = stand_in(&args, Stdio::null(), Some(&fs::File::open(&log).unwrap()));
        let pid = reader.id().0;
        assert_refused(
            &state_dir,
            &unbound_record(&state_dir, gone(), Some(reader.id())),
            &format!("proxy={pid}"),
            &[&reader],
        );
        // A proven worker is not touched while its proxy is uncertain, and the
        // refusal names both.
        let worker = stand_in(&role, locked(&lock), None);
        assert_refused(
            &state_dir,
            &unbound_record(&state_dir, worker.id(), Some((pid, 0))),
            &format!("worker={},proxy={pid}", worker.id().0),
            &[&worker, &reader],
        );
        // The recorded worker is gone, but a live process holds this stack's lock.
        let (absent, token) = gone();
        assert_refused(
            &state_dir,
            &unbound_record(&state_dir, (absent, token), None),
            "lock=held",
            &[&worker],
        );
        assert_refused(
            &state_dir,
            &unbound_record(&state_dir, (absent, 0), Some((pid, 0))),
            &format!("lock=held,proxy={pid}"),
            &[&worker, &reader],
        );
        // The same, but an unrelated live process now has the recorded PID.
        let sleeper = &cases[0];
        for token in [sleeper.id().1, 0] {
            assert_refused(
                &state_dir,
                &unbound_record(&state_dir, (sleeper.id().0, token), Some((pid, 0))),
                &format!("worker={},lock=held,proxy={pid}", sleeper.id().0),
                &[sleeper, &worker, &reader],
            );
        }
        drop(worker);
        // With every process gone, each shape of the record can be cleaned up.
        let path = state_dir.join("stack-state.json");
        for token in [token, 0] {
            let record = unbound_record(&state_dir, (absent, token), Some((absent, token)));
            write_atomic_json_file(&path, &record, 0o600).unwrap();
            assert!(!stack_ps(&state_dir).unwrap().running);
            assert!(!down(&state_dir).unwrap().was_running);
            assert!(!path.exists());
        }
        fs::remove_dir_all(&state_dir).unwrap();
        fs::remove_dir_all(&other_dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_same_boot_upgrade_still_stops_a_worker_and_proxy_that_show_their_role() {
        use std::ffi::OsStr;
        let state_dir = short_temp_dir("hvmm-stk-upg");
        let spec = state_dir.join("proxy-spec.json");
        let args = [
            OsStr::new("--internal-vmm-port-proxy"),
            OsStr::new("--spec"),
            spec.as_os_str(),
        ];
        let path = state_dir.join("stack-state.json");
        // An older launch can have spelled the same directory with a final slash.
        let mut spelled = state_dir.clone().into_os_string();
        spelled.push("/");
        for (timed, spelled) in [
            (true, state_dir.as_path()),
            (false, state_dir.as_path()),
            (true, Path::new(&spelled)),
        ] {
            let worker = stand_in(
                &worker_args(spelled),
                locked(&state_dir.join(".agent.sock.lock")),
                None,
            );
            let log = open(&state_dir.join("proxy.log"));
            let proxy = stand_in(&args, Stdio::null(), Some(&log));
            let (first, second) = (worker.id(), proxy.id());
            let recorded = |id: (u32, u64)| if timed { id } else { (id.0, 0) };
            let record = unbound_record(&state_dir, recorded(first), Some(recorded(second)));
            write_atomic_json_file(&path, &record, 0o600).unwrap();
            let adopted = load_stack_state_opt(&state_dir).unwrap().unwrap();
            assert!(adopted.is_unbound(), "each session must check the guest");
            assert_eq!(adopted.worker_start_token, first.1);
            assert_eq!(adopted.proxy_start_token, Some(second.1));
            assert!(stack_ps(&state_dir).unwrap().running);
            assert!(down(&state_dir).unwrap().was_running);
            assert!(!path.exists());
            for (pid, token) in [first, second] {
                assert!(!verify_process_alive(pid, token));
            }
        }
        fs::remove_dir_all(&state_dir).unwrap();
    }

    /// A guest agent on the stack's socket, stopped and joined with its test.
    struct Guest(Arc<Agent>, Option<thread::JoinHandle<()>>);

    #[cfg(target_os = "linux")]
    impl Guest {
        /// Drop the first `silent` connections, like a guest too busy to answer.
        fn serve(state_dir: &Path, last: &str, silent: usize) -> Self {
            let sock = state_dir.join("agent.sock");
            let _ = fs::remove_file(&sock);
            let listener = UnixListener::bind(sock).unwrap();
            let agent = Arc::new(Agent::new(
                format!("00000000-0000-4000-8000-0000000006{last}1"),
                format!("00000000-0000-4000-8000-0000000006{last}2"),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem::new(state_dir)),
            ));
            let server = Arc::clone(&agent);
            listener.set_nonblocking(true).unwrap();
            let handle = thread::spawn(move || {
                // A test that fails before it connects must still be able to end.
                let mut dropped = 0;
                while dropped < silent && !server.is_shutting_down() {
                    match listener.accept() {
                        Ok(_) => dropped += 1,
                        Err(_) => thread::sleep(Duration::from_millis(1)),
                    }
                }
                serve_listener(listener, server).unwrap();
            });
            Self(agent, Some(handle))
        }
    }

    impl Drop for Guest {
        fn drop(&mut self) {
            self.0.trigger_shutdown();
            let joined = self.1.take().unwrap().join();
            assert!(joined.is_ok() || thread::panicking());
        }
    }

    #[test]
    fn a_bound_down_refuses_a_replacement_guest_before_proxy_teardown() {
        let dir = short_temp_dir("hvmm-down-identity");
        let path = dir.join("stack-state.json");
        let sleeper = || Owned(Command::new("/bin/sleep").arg("60").spawn().unwrap());
        let (worker, proxy) = (sleeper(), sleeper());
        let (first, second) = (worker.id(), proxy.id());
        let mut record = unbound_record(&dir, first, Some(second));
        record["host_boot_id"] = serde_json::json!(host_boot_id().unwrap());
        record["service_order"] = serde_json::json!(["db"]);
        let listener = UnixListener::bind(dir.join("agent.sock")).unwrap();
        let containers = Arc::new(MockContainers::default());
        let agent = Arc::new(
            Agent::new(
                record["boot_uuid"].as_str().unwrap().to_owned(),
                record["incarnation_uuid"].as_str().unwrap().to_owned(),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_containers(containers.clone()),
        );
        let server = Arc::clone(&agent);
        let guest = Guest(
            agent,
            Some(thread::spawn(move || {
                serve_listener(listener, server).unwrap()
            })),
        );
        for field in ["boot_uuid", "incarnation_uuid"] {
            let mut replaced = record.clone();
            replaced[field] = serde_json::json!("00000000-0000-4000-8000-0000000006ff");
            write_atomic_json_file(&path, &replaced, 0o600).unwrap();
            let before = fs::read(&path).unwrap();
            let error = stack_down(&StackDownOptions {
                state_dir: dir.clone(),
                timeout: Duration::from_secs(3),
            })
            .unwrap_err();
            assert!(error.to_string().contains("live guest identity changed"));
            assert!(containers.stopped_order.lock().unwrap().is_empty());
            assert!(!guest.0.is_shutting_down());
            assert_eq!(fs::read(&path).unwrap(), before);
            for (pid, token) in [first, second] {
                assert!(verify_process_alive(pid, token));
            }
        }
        drop(guest);
        fs::remove_dir_all(dir).unwrap();
    }

    /// The socket's guest must be the recorded one before any request can stop it,
    /// on the session that would carry the request.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_replacement_guest_is_never_stopped_for_an_unbound_record() {
        use std::ffi::OsStr;
        let state_dir = short_temp_dir("hvmm-stk-gst");
        let spec = state_dir.join("proxy-spec.json");
        let args = [
            OsStr::new("--internal-vmm-port-proxy"),
            OsStr::new("--spec"),
            spec.as_os_str(),
        ];
        let worker = stand_in(
            &worker_args(&state_dir),
            locked(&state_dir.join(".agent.sock.lock")),
            None,
        );
        let log = open(&state_dir.join("proxy.log"));
        let proxy = stand_in(&args, Stdio::null(), Some(&log));
        let named = format!("worker={}", worker.id().0);
        for token in [worker.id().1, 0] {
            let guest = Guest::serve(&state_dir, "f", 0);
            assert_refused(
                &state_dir,
                &unbound_record(&state_dir, (worker.id().0, token), None),
                &named,
                &[&worker],
            );
            assert!(!guest.0.is_shutting_down());
        }
        // The settlement gets no answer, and the next session meets the other
        // guest. Neither it nor the proxy may be touched, startup finished or not.
        let path = state_dir.join("stack-state.json");
        let both = format!("{named},proxy={}", proxy.id().0);
        let mut record = unbound_record(&state_dir, worker.id(), Some(proxy.id()));
        for provisional in [false, true] {
            record["provisional"] = serde_json::json!(provisional);
            write_atomic_json_file(&path, &record, 0o600).unwrap();
            let before = fs::read(&path).unwrap();
            let toggle = || {
                stack_freeze(&StackServiceToggleOptions {
                    state_dir: state_dir.clone(),
                    service: None,
                })
                .err()
            };
            let stop = || down(&state_dir).err();
            let list = || stack_ps(&state_dir).err();
            for operation in [&stop as &dyn Fn() -> Option<VmmError>, &toggle, &list] {
                let guest = Guest::serve(&state_dir, "f", 1);
                let text = operation().expect("another guest must refuse").to_string();
                assert!(
                    text.starts_with(&format!(
                        "VMM supervisor error while {UNCERTAIN_OWNER}: {both};"
                    )),
                    "{text}"
                );
                assert!(!guest.0.is_shutting_down());
                assert_eq!(fs::read(&path).unwrap(), before);
                for process in [&worker, &proxy] {
                    let (pid, token) = process.id();
                    assert!(verify_process_alive(pid, token));
                }
            }
        }
        // A proxy that is known to be gone is not named.
        record["provisional"] = serde_json::json!(false);
        record["proxy_pid"] = serde_json::json!(gone().0);
        write_atomic_json_file(&path, &record, 0o600).unwrap();
        let guest = Guest::serve(&state_dir, "f", 1);
        let text = down(&state_dir).unwrap_err().to_string();
        assert!(
            text.contains(&format!("{UNCERTAIN_OWNER}: {named};")),
            "{text}"
        );
        drop(guest);
        record["proxy_pid"] = serde_json::json!(proxy.id().0);
        // The recorded guest can be as slow, and still gets a graceful stop.
        let guest = Guest::serve(&state_dir, "0", 1);
        write_atomic_json_file(&path, &record, 0o600).unwrap();
        assert!(down(&state_dir).unwrap().was_running);
        assert!(guest.0.is_shutting_down());
        assert!(!path.exists());
        drop(guest);
        fs::remove_dir_all(&state_dir).unwrap();
    }

    #[test]
    fn confirm_recorded_proxy_exited_preserves_ownership_on_alive_or_unknown_identity() {
        use crate::machine::inspect_verified_process_state_with;

        // Confirmed exited/replaced authorizes state cleanup.
        assert!(
            confirm_recorded_exit("demo", "port-proxy", Some(4242), Some(77), |_, _| {
                VerifiedProcessState::ExitedOrReplaced
            })
            .is_ok()
        );
        // No recorded proxy authorizes cleanup.
        assert!(
            confirm_recorded_exit("demo", "port-proxy", None, None, |_, _| {
                VerifiedProcessState::Unknown
            })
            .is_ok()
        );
        // Alive proxy refuses cleanup.
        let alive_err =
            confirm_recorded_exit("demo", "port-proxy", Some(4242), Some(77), |_, _| {
                VerifiedProcessState::Alive
            })
            .expect_err("alive proxy must preserve ownership state");
        assert!(alive_err.to_string().contains("remained alive"));

        // Injected identity-inspection failure (process exists or EPERM, start_token returns None)
        // produces Unknown and refuses ownership deletion.
        let unknown_state = inspect_verified_process_state_with(4242, 77, |_| Ok(true), |_| None);
        assert_eq!(unknown_state, VerifiedProcessState::Unknown);
        let perm_err_state = inspect_verified_process_state_with(
            4242,
            77,
            |_| Err(io::Error::from_raw_os_error(libc::EPERM)),
            |_| None,
        );
        assert_eq!(perm_err_state, VerifiedProcessState::Unknown);
        let unknown_err =
            confirm_recorded_exit("demo", "port-proxy", Some(4242), Some(77), |p, t| {
                inspect_verified_process_state_with(p, t, |_| Ok(true), |_| None)
            })
            .expect_err("unknown proxy identity must preserve ownership state");
        assert!(
            unknown_err
                .to_string()
                .contains("preserving ownership state")
        );

        // Missing/zero token on recorded proxy also resolves to Unknown and refuses cleanup.
        let zero_tok_err =
            confirm_recorded_exit("demo", "port-proxy", Some(4242), Some(0), |p, t| {
                inspect_verified_process_state_with(p, t, |_| Ok(false), |_| None)
            })
            .expect_err("zero start_token must fail closed");
        assert!(
            zero_tok_err
                .to_string()
                .contains("preserving ownership state")
        );
    }

    /// Helper subprocess for `spawn_detached_worker_release_gate_and_post_readiness_liveness_checks`,
    /// exercising real inherited Rust `OwnedFd` pipe descriptors (including elevated fd >= 12)
    /// without relying on nonportable `/bin/sh` fd redirections or spawned `sleep` subshells.
    #[test]
    #[ignore = "helper subprocess invoked by spawn_detached_worker_release_gate_and_post_readiness_liveness_checks"]
    fn proxy_pipe_fixture_child() {
        let ready_fd: libc::c_int = env::var("HACK_PROXY_FIXTURE_READY_FD")
            .expect("missing ready fd")
            .parse()
            .expect("valid ready fd");
        let release_fd: libc::c_int = env::var("HACK_PROXY_FIXTURE_RELEASE_FD")
            .expect("missing release fd")
            .parse()
            .expect("valid release fd");
        let mode = env::var("HACK_PROXY_FIXTURE_MODE").expect("missing mode");
        // SAFETY: Both descriptors were inherited exclusively for this test fixture subprocess.
        let ready = unsafe { OwnedFd::from_raw_fd(ready_fd) };
        let release = unsafe { OwnedFd::from_raw_fd(release_fd) };

        if await_proxy_ownership_release(release).is_err() {
            std::process::exit(7);
        }
        let pid = std::process::id();
        let start_token = process_start_token(pid).expect("kernel start_token for fixture child");
        let report = ProxyReadyReport {
            pid,
            start_token,
            bindings: Vec::new(),
        };
        let bytes = serde_json::to_vec(&report).unwrap();
        write_all_fd(ready.as_raw_fd(), &bytes).unwrap();
        drop(ready);
        if mode == "exit_after_ready" {
            std::process::exit(0);
        }
        // Stay alive without spawning any child process until terminated by the parent guard.
        loop {
            // SAFETY: `pause(2)` sleeps indefinitely in this process until signaled.
            unsafe {
                libc::pause();
            }
        }
    }

    fn dup_fd_above_12(fd: OwnedFd) -> OwnedFd {
        // SAFETY: `F_DUPFD_CLOEXEC` duplicates `fd` onto a descriptor `>= 12`, explicitly testing
        // elevated descriptor numbers above single-digit shell redirection limits.
        let duped = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 12) };
        assert!(duped >= 12, "F_DUPFD_CLOEXEC >= 12 failed");
        unsafe { OwnedFd::from_raw_fd(duped) }
    }

    #[test]
    fn spawn_detached_worker_release_gate_and_post_readiness_liveness_checks() {
        let dir = short_temp_dir("hvm-inh-fd");
        let log_path = dir.join("child.log");
        let test_exe = env::current_exe().expect("resolve current test binary");

        let build_fixture_cmd = |ready_w: &OwnedFd, rel_r: &OwnedFd, mode: &str| {
            let mut cmd = Command::new(&test_exe);
            cmd.arg("--exact")
                .arg("stack_runner::tests::proxy_pipe_fixture_child")
                .arg("--ignored")
                .arg("--nocapture")
                .env(
                    "HACK_PROXY_FIXTURE_READY_FD",
                    ready_w.as_raw_fd().to_string(),
                )
                .env(
                    "HACK_PROXY_FIXTURE_RELEASE_FD",
                    rel_r.as_raw_fd().to_string(),
                )
                .env("HACK_PROXY_FIXTURE_MODE", mode);
            cmd
        };

        // 1. Positive control with elevated descriptors (>= 12): child blocks on release pipe until
        //    parent publishes ownership, writes exact PID + kernel start_token, and stays alive.
        let (ready_r, ready_w_low) = create_cloexec_pipe().unwrap();
        let (rel_r_low, rel_w) = create_cloexec_pipe().unwrap();
        let ready_w = dup_fd_above_12(ready_w_low);
        let rel_r = dup_fd_above_12(rel_r_low);
        assert!(ready_w.as_raw_fd() >= 12 && rel_r.as_raw_fd() >= 12);

        let mut cmd = build_fixture_cmd(&ready_w, &rel_r, "live");
        let mut guard = spawn_detached_worker_with_inherited_fds(
            &mut cmd,
            &log_path,
            &[ready_w.as_raw_fd(), rel_r.as_raw_fd()],
        )
        .expect("spawn with elevated inherited fds must succeed");
        drop(ready_w);
        drop(rel_r);

        let expected_tok = guard.start_token();
        assert_ne!(expected_tok, 0);
        write_all_fd(rel_w.as_raw_fd(), &[PROXY_OWNERSHIP_RELEASE_BYTE]).unwrap();
        drop(rel_w);

        let report = wait_for_proxy_ready_fd(
            &ready_r,
            Some(guard.pid()),
            Some(expected_tok),
            None,
            Some(&mut guard),
            Duration::from_secs(5),
        )
        .expect("live child must pass readiness with verified pid and start_token");
        assert_eq!(report.pid, guard.pid());
        assert_eq!(report.start_token, expected_tok);
        drop(guard);

        // 2. Launcher death before publication: closing release pipe without releasing causes
        //    child to exit immediately without writing readiness (never lingering as an orphan).
        let (die_ready_r, die_ready_w_low) = create_cloexec_pipe().unwrap();
        let (die_rel_r_low, die_rel_w) = create_cloexec_pipe().unwrap();
        let die_ready_w = dup_fd_above_12(die_ready_w_low);
        let die_rel_r = dup_fd_above_12(die_rel_r_low);
        let mut die_cmd = build_fixture_cmd(&die_ready_w, &die_rel_r, "live");
        let mut die_guard = spawn_detached_worker_with_inherited_fds(
            &mut die_cmd,
            &log_path,
            &[die_ready_w.as_raw_fd(), die_rel_r.as_raw_fd()],
        )
        .expect("spawn gated child must succeed deterministically while blocked on release pipe");
        drop(die_ready_w);
        drop(die_rel_r);
        drop(die_rel_w);

        let early_err = wait_for_proxy_ready_fd(
            &die_ready_r,
            Some(die_guard.pid()),
            Some(die_guard.start_token()),
            None,
            Some(&mut die_guard),
            Duration::from_secs(5),
        )
        .expect_err("unreleased child must exit without readiness");
        let early_msg = early_err.to_string();
        assert!(
            early_msg.contains("exited early") || early_msg.contains("closed readiness pipe"),
            "unexpected unreleased-child error: {early_msg}"
        );
        drop(die_guard);

        // 3. Valid readiness report followed immediately by child exit must be rejected.
        let (z_ready_r, z_ready_w_low) = create_cloexec_pipe().unwrap();
        let (z_rel_r_low, z_rel_w) = create_cloexec_pipe().unwrap();
        let z_ready_w = dup_fd_above_12(z_ready_w_low);
        let z_rel_r = dup_fd_above_12(z_rel_r_low);
        let mut z_cmd = build_fixture_cmd(&z_ready_w, &z_rel_r, "exit_after_ready");
        let mut z_guard = spawn_detached_worker_with_inherited_fds(
            &mut z_cmd,
            &log_path,
            &[z_ready_w.as_raw_fd(), z_rel_r.as_raw_fd()],
        )
        .expect("spawn short-lived readiness child");
        drop(z_ready_w);
        drop(z_rel_r);
        let z_tok = z_guard.start_token();
        write_all_fd(z_rel_w.as_raw_fd(), &[PROXY_OWNERSHIP_RELEASE_BYTE]).unwrap();
        drop(z_rel_w);
        // Wait (without reaping via `WNOWAIT`) until the child has definitely exited so the
        // post-report `guard.try_wait()` check deterministically observes and reaps its exit.
        let mut siginfo: libc::siginfo_t = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe {
                libc::waitid(
                    libc::P_PID,
                    z_guard.pid() as libc::id_t,
                    &mut siginfo,
                    libc::WEXITED | libc::WNOWAIT,
                )
            },
            0
        );
        let exited_err = wait_for_proxy_ready_fd(
            &z_ready_r,
            Some(z_guard.pid()),
            Some(z_tok),
            None,
            Some(&mut z_guard),
            Duration::from_secs(5),
        )
        .expect_err("proxy exiting immediately after sending valid JSON must be rejected");
        assert!(
            exited_err
                .to_string()
                .contains("immediately after reporting readiness"),
            "unexpected post-readiness exit error: {exited_err}"
        );
        drop(z_guard);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stack_wait_for_exit_uses_container_wait_zero_ps_retries_full_with_generation_and_falls_back_on_legacy()
     {
        use std::sync::atomic::AtomicUsize;

        struct CountingWaitContainers {
            start_calls: AtomicUsize,
            start_gen_calls: AtomicUsize,
            wait_calls: AtomicUsize,
            ps_calls: AtomicUsize,
            full_responses_left: AtomicUsize,
            replace_on_full: AtomicBool,
            active_gen: AtomicU64,
            next_gen: AtomicU64,
        }
        impl Default for CountingWaitContainers {
            fn default() -> Self {
                Self {
                    start_calls: AtomicUsize::new(0),
                    start_gen_calls: AtomicUsize::new(0),
                    wait_calls: AtomicUsize::new(0),
                    ps_calls: AtomicUsize::new(0),
                    full_responses_left: AtomicUsize::new(0),
                    replace_on_full: AtomicBool::new(false),
                    active_gen: AtomicU64::new(0),
                    next_gen: AtomicU64::new(1),
                }
            }
        }
        impl ContainerOps for CountingWaitContainers {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                _input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                self.start_calls.fetch_add(1, Ordering::SeqCst);
                Ok(ContainerStartOutcome {
                    pid: 301,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn start_container_gen(
                &self,
                _input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                self.start_gen_calls.fetch_add(1, Ordering::SeqCst);
                let generation = self.next_gen.fetch_add(1, Ordering::SeqCst);
                self.active_gen.store(generation, Ordering::SeqCst);
                Ok(ContainerStartGenOutcome {
                    pid: 301,
                    generation,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn wait_container(
                &self,
                _id: &str,
                generation: u64,
                _timeout_ms: u32,
            ) -> io::Result<AgentContainerWaitOutcome> {
                self.wait_calls.fetch_add(1, Ordering::SeqCst);
                let prev = self.full_responses_left.load(Ordering::SeqCst);
                if prev > 0 {
                    self.full_responses_left.fetch_sub(1, Ordering::SeqCst);
                    if self.replace_on_full.load(Ordering::SeqCst) {
                        // Simulate stop + restart into a newer generation that then exits 0.
                        self.active_gen.fetch_add(1, Ordering::SeqCst);
                    }
                    return Err(io::Error::from(io::ErrorKind::OutOfMemory));
                }
                if self.active_gen.load(Ordering::SeqCst) != generation {
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                }
                Ok(AgentContainerWaitOutcome {
                    exited: true,
                    exit_code: 0,
                    wait_us: 120,
                })
            }
            fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
                self.ps_calls.fetch_add(1, Ordering::SeqCst);
                // Legacy ContainerPs would report exited=0 for any replacement generation!
                Ok(vec![ContainerSummary {
                    id: "migrate".to_owned(),
                    pid: 301,
                    state: "exited".to_owned(),
                    exit_code: 0,
                    memory_current_bytes: 0,
                }])
            }
        }

        let manifest = StackManifest {
            name: "wait-cap-demo".to_owned(),
            internet: false,
            cpus: 2,
            memory_mib: 512,
            rootfs: None,
            agent: None,
            owner_token: None,
            disks: Vec::new(),
            shares: Vec::new(),
            services: vec![
                StackServiceSpec {
                    id: "migrate".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["/bin/migrate".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: None,
                    depends_on: Vec::new(),
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: true,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
                StackServiceSpec {
                    id: "web".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["/bin/web".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: None,
                    depends_on: vec!["migrate".to_owned()],
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
            ],
        };

        // Case 1: CAP_CONTAINER_WAIT completes init wait with ZERO ContainerPs polls.
        let dir1 = short_temp_dir("hvm-cw-ok");
        let sock1 = dir1.join("agent.sock");
        let c1 = Arc::new(CountingWaitContainers::default());
        let c1_srv = Arc::clone(&c1);
        let dir1_srv = dir1.clone();
        let l1 = UnixListener::bind(&sock1).unwrap();
        let s1 = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000991".to_owned(),
                    "00000000-0000-4000-8000-000000000992".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir1_srv)),
                )
                .with_containers(c1_srv),
            );
            let _ = serve_listener(l1, agent);
        });
        let st1 = connect_ready_agent(&sock1, Duration::from_secs(2)).unwrap();
        let mut sess1 = Session::ready(&st1, Duration::from_secs(2)).unwrap();
        let boot1 = bootstrap_stack_session(&mut sess1, &manifest, &[], Duration::from_secs(5))
            .expect("CAP_CONTAINER_WAIT bootstrap succeeds");
        assert_eq!(boot1.service_order, vec!["migrate", "web"]);
        assert_eq!(c1.start_gen_calls.load(Ordering::SeqCst), 2);
        assert_eq!(c1.wait_calls.load(Ordering::SeqCst), 1);
        assert_eq!(c1.ps_calls.load(Ordering::SeqCst), 0);
        // Both services use ContainerStartV2 (generation-returning) when CAP_CONTAINER_CONFIG is negotiated.
        assert_eq!(c1.start_calls.load(Ordering::SeqCst), 0);

        // Case 2: Transient `Full` retries generation-bound ContainerWait (zero ContainerPs) and succeeds.
        c1.full_responses_left.store(2, Ordering::SeqCst);
        let boot2 = bootstrap_stack_session(&mut sess1, &manifest, &[], Duration::from_secs(5))
            .expect("transient Full retry with same generation succeeds");
        assert_eq!(boot2.service_order, vec!["migrate", "web"]);
        assert_eq!(c1.wait_calls.load(Ordering::SeqCst), 4);
        assert_eq!(c1.ps_calls.load(Ordering::SeqCst), 0);

        // Case 3: `Full -> replacement generation -> successful replacement exit` MUST NOT fall
        // back to generation-less ContainerPs; retry sees Conflict and never starts `web`.
        let web_starts_before = c1.start_calls.load(Ordering::SeqCst);
        c1.full_responses_left.store(1, Ordering::SeqCst);
        c1.replace_on_full.store(true, Ordering::SeqCst);
        let full_replace_err =
            bootstrap_stack_session(&mut sess1, &manifest, &[], Duration::from_secs(5))
                .expect_err("Full followed by replacement generation must fail closed");
        assert!(
            full_replace_err
                .to_string()
                .contains("changed or conflicted"),
            "expected generation conflict, got: {full_replace_err}"
        );
        assert_eq!(c1.ps_calls.load(Ordering::SeqCst), 0);
        assert_eq!(c1.start_calls.load(Ordering::SeqCst), web_starts_before);

        let _ = sess1.shutdown(false);
        drop(sess1);
        drop(st1);
        s1.join().unwrap();
        let _ = fs::remove_dir_all(&dir1);

        // Case 4: Older guest without CAP_CONTAINER_WAIT uses ContainerStart + ContainerPs.
        let dir2 = short_temp_dir("hvm-cw-leg");
        let sock2 = dir2.join("agent.sock");
        let c2 = Arc::new(CountingWaitContainers::default());
        let c2_srv = Arc::clone(&c2);
        let dir2_srv = dir2.clone();
        let l2 = UnixListener::bind(&sock2).unwrap();
        let s2 = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000993".to_owned(),
                    "00000000-0000-4000-8000-000000000994".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir2_srv)),
                )
                .with_containers(c2_srv),
            );
            let _ = serve_listener(l2, agent);
        });
        let st2 = connect_ready_agent(&sock2, Duration::from_secs(2)).unwrap();
        let mut sess2 = Session::offer(
            &st2,
            Duration::from_secs(2),
            (1, hack_vm_protocol::VERSION),
            CAP_CONTAINER | CAP_POWER,
        )
        .unwrap();
        assert!(!sess2.has_capability(CAP_CONTAINER_WAIT));
        let boot3 = bootstrap_stack_session(&mut sess2, &manifest, &[], Duration::from_secs(5))
            .expect("legacy agent without CAP_CONTAINER_WAIT falls back cleanly");
        assert_eq!(boot3.service_order, vec!["migrate", "web"]);
        assert_eq!(c2.start_gen_calls.load(Ordering::SeqCst), 0);
        assert_eq!(c2.wait_calls.load(Ordering::SeqCst), 0);
        assert_eq!(c2.start_calls.load(Ordering::SeqCst), 2);
        assert!(c2.ps_calls.load(Ordering::SeqCst) >= 1);
        let _ = sess2.shutdown(false);
        drop(sess2);
        drop(st2);
        s2.join().unwrap();
        let _ = fs::remove_dir_all(&dir2);
    }

    #[test]
    fn stack_wait_for_exit_fails_closed_on_generation_conflict_and_nonzero_exit() {
        use std::sync::atomic::AtomicUsize;

        struct FailingWaitContainers {
            conflict: AtomicBool,
            started_web: AtomicBool,
            ps_calls: AtomicUsize,
        }
        impl ContainerOps for FailingWaitContainers {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                if input.id == "web" {
                    self.started_web.store(true, Ordering::SeqCst);
                }
                Ok(ContainerStartOutcome {
                    pid: 401,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn start_container_gen(
                &self,
                _input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                Ok(ContainerStartGenOutcome {
                    pid: 400,
                    generation: 7,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn wait_container(
                &self,
                _id: &str,
                generation: u64,
                _timeout_ms: u32,
            ) -> io::Result<AgentContainerWaitOutcome> {
                assert_eq!(generation, 7);
                if self.conflict.load(Ordering::SeqCst) {
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                }
                Ok(AgentContainerWaitOutcome {
                    exited: true,
                    exit_code: 17,
                    wait_us: 50,
                })
            }
            fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
                self.ps_calls.fetch_add(1, Ordering::SeqCst);
                Ok(Vec::new())
            }
        }

        let manifest = StackManifest {
            name: "wait-fail-demo".to_owned(),
            internet: false,
            cpus: 2,
            memory_mib: 512,
            rootfs: None,
            agent: None,
            owner_token: None,
            disks: Vec::new(),
            shares: Vec::new(),
            services: vec![
                StackServiceSpec {
                    id: "migrate".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["/bin/migrate".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: None,
                    depends_on: Vec::new(),
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: true,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
                StackServiceSpec {
                    id: "web".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["/bin/web".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: None,
                    depends_on: vec!["migrate".to_owned()],
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
            ],
        };

        let dir = short_temp_dir("hvm-cw-fail");
        let sock = dir.join("agent.sock");
        let c = Arc::new(FailingWaitContainers {
            conflict: AtomicBool::new(true),
            started_web: AtomicBool::new(false),
            ps_calls: AtomicUsize::new(0),
        });
        let c_srv = Arc::clone(&c);
        let dir_srv = dir.clone();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000995".to_owned(),
                    "00000000-0000-4000-8000-000000000996".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_srv)),
                )
                .with_containers(c_srv),
            );
            let _ = serve_listener(listener, agent);
        });

        let st = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut sess = Session::ready(&st, Duration::from_secs(2)).unwrap();

        // Generation conflict must fail closed without falling back to ContainerPs or starting `web`.
        let conflict_err =
            bootstrap_stack_session(&mut sess, &manifest, &[], Duration::from_secs(5))
                .expect_err("generation conflict must fail closed");
        assert!(conflict_err.to_string().contains("generation 7"));
        assert!(!c.started_web.load(Ordering::SeqCst));
        assert_eq!(c.ps_calls.load(Ordering::SeqCst), 0);

        // Non-zero exit code must fail closed without falling back to ContainerPs or starting `web`.
        c.conflict.store(false, Ordering::SeqCst);
        let exit_err = bootstrap_stack_session(&mut sess, &manifest, &[], Duration::from_secs(5))
            .expect_err("non-zero exit must fail closed");
        assert!(exit_err.to_string().contains("non-zero code 17"));
        assert!(!c.started_web.load(Ordering::SeqCst));
        assert_eq!(c.ps_calls.load(Ordering::SeqCst), 0);

        let _ = sess.shutdown(false);
        drop(sess);
        drop(st);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stack_wait_for_exit_enforces_aggregate_deadline_on_delayed_final_wave_and_retires_timed_out_session()
     {
        struct DelayedWaitContainers {
            delay_ms: AtomicU64,
            return_exited: AtomicBool,
            last_slice_ms: AtomicU64,
        }
        impl ContainerOps for DelayedWaitContainers {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container_gen(
                &self,
                _input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                Ok(ContainerStartGenOutcome {
                    pid: 450,
                    generation: 1,
                    erofs_mount_us: 5,
                    overlay_mount_us: 5,
                    start_us: 10,
                })
            }
            fn wait_container(
                &self,
                _id: &str,
                _generation: u64,
                timeout_ms: u32,
            ) -> io::Result<AgentContainerWaitOutcome> {
                self.last_slice_ms
                    .store(u64::from(timeout_ms), Ordering::SeqCst);
                let delay = self.delay_ms.load(Ordering::SeqCst);
                if delay > 0 {
                    thread::sleep(Duration::from_millis(delay));
                }
                Ok(AgentContainerWaitOutcome {
                    exited: self.return_exited.load(Ordering::SeqCst),
                    exit_code: 0,
                    wait_us: delay * 1_000,
                })
            }
        }

        // Single final-wave init service so no subsequent wave could hide an expired deadline.
        let final_wave_manifest = StackManifest {
            name: "final-wave-init".to_owned(),
            internet: false,
            cpus: 2,
            memory_mib: 512,
            rootfs: None,
            agent: None,
            owner_token: None,
            disks: Vec::new(),
            shares: Vec::new(),
            services: vec![StackServiceSpec {
                id: "final-init".to_owned(),
                erofs_devices: vec!["/dev/vda".to_owned()],
                argv: vec!["/bin/init".to_owned()],
                env: Vec::new(),
                workdir: "/".to_owned(),
                memory_max_mib: None,
                depends_on: Vec::new(),
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: None,
                health_timing: None,
                wait_for_exit: true,
                stop_signal: None,
                stop_grace_ms: None,
                init: false,
                mounts: Vec::new(),
                user: None,
                hosts: Vec::new(),
            }],
        };

        let dir = short_temp_dir("hvm-cw-tmo");
        let sock = dir.join("agent.sock");
        let c = Arc::new(DelayedWaitContainers {
            delay_ms: AtomicU64::new(140),
            return_exited: AtomicBool::new(true),
            last_slice_ms: AtomicU64::new(0),
        });
        let c_srv = Arc::clone(&c);
        let dir_srv = dir.clone();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000997".to_owned(),
                    "00000000-0000-4000-8000-000000000998".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_srv)),
                )
                .with_containers(c_srv),
            );
            let _ = serve_listener(listener, agent);
        });

        // Case 1: Delayed Exited(0) exceeding the aggregate 70ms deadline is rejected within budget
        // (transport times out at ~70ms instead of blocking for 1_000ms+ headroom), and the
        // timed-out session is retired so subsequent RPCs on it fail closed with Error::Closed.
        let st1 = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut sess1 = Session::ready(&st1, Duration::from_secs(2)).unwrap();
        let start1 = Instant::now();
        let err1 = bootstrap_stack_session(
            &mut sess1,
            &final_wave_manifest,
            &[],
            Duration::from_millis(70),
        )
        .expect_err("delayed Exited(0) past aggregate deadline must fail");
        let elapsed1 = start1.elapsed();
        assert!(
            elapsed1 < Duration::from_millis(500),
            "wait must not block for extra 1s transport headroom, took {elapsed1:?}"
        );
        let msg1 = err1.to_string();
        assert!(
            msg1.contains("timed out") || msg1.contains("Deadline"),
            "expected timeout/deadline error, got: {msg1}"
        );
        // Verify guest wait slice reserved transport headroom inside the 70ms budget.
        assert!(
            c.last_slice_ms.load(Ordering::SeqCst) <= 25,
            "expected slice_ms to reserve headroom inside 70ms budget, got {}",
            c.last_slice_ms.load(Ordering::SeqCst)
        );
        // Timed-out session must be retired and refuse further RPCs.
        assert_eq!(
            sess1.execute(&hack_vm_protocol::Request::Facts {}),
            Err(hack_vm_protocol::Error::Closed)
        );
        drop(sess1);
        drop(st1);

        // Case 2: Delayed TimedOut reply past the aggregate deadline fails closed within budget.
        c.return_exited.store(false, Ordering::SeqCst);
        c.delay_ms.store(90, Ordering::SeqCst);
        let st2 = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut sess2 = Session::ready(&st2, Duration::from_secs(2)).unwrap();
        let start2 = Instant::now();
        let err2 = bootstrap_stack_session(
            &mut sess2,
            &final_wave_manifest,
            &[],
            Duration::from_millis(80),
        )
        .expect_err("delayed TimedOut past aggregate deadline must fail");
        assert!(start2.elapsed() < Duration::from_millis(500));
        let msg2 = err2.to_string();
        assert!(
            msg2.contains("timed out") || msg2.contains("Deadline"),
            "expected timeout/deadline error, got: {msg2}"
        );
        drop(sess2);
        drop(st2);

        // Clean shutdown on a fresh connection.
        let st3 = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut sess3 = Session::ready(&st3, Duration::from_secs(2)).unwrap();
        let _ = sess3.shutdown(false);
        drop(sess3);
        drop(st3);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stack_stop_signal_validates_persists_canonical_name_and_falls_back_on_legacy_agent() {
        use std::sync::Mutex;

        struct RecordingStopContainers {
            stops: Mutex<Vec<(String, Option<ContainerStopSignal>, bool)>>,
        }
        impl ContainerOps for RecordingStopContainers {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                unreachable!()
            }
            fn start_container(
                &self,
                _input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                Ok(ContainerStartOutcome {
                    pid: 101,
                    erofs_mount_us: 10,
                    overlay_mount_us: 5,
                    start_us: 20,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                let out = self.start_container(input)?;
                Ok(ContainerStartGenOutcome {
                    pid: out.pid,
                    generation: 1,
                    erofs_mount_us: out.erofs_mount_us,
                    overlay_mount_us: out.overlay_mount_us,
                    start_us: out.start_us,
                })
            }
            fn stop_container(&self, id: &str, _grace_ms: u32) -> io::Result<ContainerStopOutcome> {
                self.stops
                    .lock()
                    .unwrap()
                    .push((id.to_owned(), None, false));
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 10,
                })
            }
            fn stop_container_with_signal(
                &self,
                id: &str,
                _grace_ms: u32,
                signal: ContainerStopSignal,
            ) -> io::Result<ContainerStopOutcome> {
                self.stops
                    .lock()
                    .unwrap()
                    .push((id.to_owned(), Some(signal), false));
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 10,
                })
            }
            fn stop_container_keep_state(
                &self,
                id: &str,
                _grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                self.stops.lock().unwrap().push((id.to_owned(), None, true));
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 10,
                })
            }
            fn stop_container_keep_state_with_signal(
                &self,
                id: &str,
                _grace_ms: u32,
                signal: ContainerStopSignal,
            ) -> io::Result<ContainerStopOutcome> {
                self.stops
                    .lock()
                    .unwrap()
                    .push((id.to_owned(), Some(signal), true));
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 10,
                })
            }
        }

        let dir = short_temp_dir("hvm-stopsig");
        let make_manifest = |pg_sig: Option<&str>| StackManifest {
            name: "stop-sig".into(),
            internet: false,
            cpus: 2,
            memory_mib: 256,
            rootfs: Some(dir.join("rootfs")),
            agent: None,
            owner_token: None,
            disks: vec![],
            shares: vec![],
            services: vec![
                StackServiceSpec {
                    id: "postgres".into(),
                    erofs_devices: vec!["/dev/vdb".into()],
                    argv: vec!["/usr/bin/postgres".into()],
                    env: vec![],
                    workdir: "/".into(),
                    memory_max_mib: None,
                    depends_on: vec![],
                    ports: vec![],
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: pg_sig.map(str::to_owned),
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
                StackServiceSpec {
                    id: "web".into(),
                    erofs_devices: vec!["/dev/vdc".into()],
                    argv: vec!["/usr/bin/web".into()],
                    env: vec![],
                    workdir: "/".into(),
                    memory_max_mib: None,
                    depends_on: vec!["postgres".into()],
                    ports: vec![],
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
            ],
        };

        // 1. Validation accepts allowlisted OCI stop signals and rejects unsafe/invalid values.
        for good in [
            "SIGINT", "INT", "SIGQUIT", "SIGHUP", "SIGUSR1", "SIGUSR2", "SIGTERM",
        ] {
            make_manifest(Some(good))
                .validate(&dir)
                .unwrap_or_else(|e| panic!("expected valid stop_signal {good}: {e}"));
        }
        for bad in ["SIGKILL", "KILL", "SIGSTOP", "9", "", "SIGFOO"] {
            assert!(
                make_manifest(Some(bad)).validate(&dir).is_err(),
                "expected invalid stop_signal {bad:?} to fail validation"
            );
        }

        // 2. Negotiated CAP_CONTAINER_STOP_SIGNAL persists canonical "SIGINT" and dispatches
        //    ContainerStopKeepStateWithSignal / ContainerStopWithSignal for non-SIGTERM services,
        //    while default SIGTERM services keep legacy stop RPCs.
        let manifest = make_manifest(Some("INT"));
        let containers = Arc::new(RecordingStopContainers {
            stops: Mutex::new(Vec::new()),
        });
        let sock = dir.join("agent.sock");
        let agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-a000-000000000088".into(),
                "00000000-0000-4000-a000-00000000008a".into(),
                "6.18.60".into(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_containers(containers.clone()),
        );
        let listener = UnixListener::bind(&sock).unwrap();
        let server_agent = Arc::clone(&agent);
        let server = thread::spawn(move || {
            let _ = serve_listener(listener, server_agent);
        });

        let stream = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(2)).unwrap();
        let report =
            bootstrap_stack_session(&mut session, &manifest, &[], Duration::from_secs(2)).unwrap();
        let pg_state = report
            .services
            .iter()
            .find(|s| s.id == "postgres")
            .expect("postgres state");
        assert_eq!(pg_state.stop_signal.as_deref(), Some("SIGINT"));
        let web_state = report
            .services
            .iter()
            .find(|s| s.id == "web")
            .expect("web state");
        assert_eq!(web_state.stop_signal, None);

        let mut restarted = Vec::new();
        restart_stack_session_until(
            &mut session,
            None,
            &manifest,
            &[],
            None,
            Duration::from_secs(2),
            None,
            &mut |_| Ok(()),
            &mut restarted,
        )
        .unwrap();
        assert!(stop_container_for_down(
            &mut session,
            "postgres",
            ContainerStopSignal::Int,
            1_000,
        ));
        assert!(stop_container_for_down(
            &mut session,
            "web",
            ContainerStopSignal::Term,
            1_000,
        ));
        assert_eq!(
            *containers.stops.lock().unwrap(),
            vec![
                ("web".to_owned(), None, true),
                ("postgres".to_owned(), Some(ContainerStopSignal::Int), true),
                ("postgres".to_owned(), Some(ContainerStopSignal::Int), false),
                ("web".to_owned(), None, false),
            ]
        );
        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        server.join().unwrap();

        // 3. Legacy agent without CAP_CONTAINER_STOP_SIGNAL falls back cleanly to legacy stop RPCs.
        containers.stops.lock().unwrap().clear();
        let legacy_sock = dir.join("legacy.sock");
        let legacy_caps = hack_vm_protocol::ALL_CAPABILITIES & !CAP_CONTAINER_STOP_SIGNAL;
        let legacy_agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-a000-000000000089".into(),
                "00000000-0000-4000-a000-00000000008b".into(),
                "6.18.60".into(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_containers(containers.clone()),
        );
        let legacy_listener = UnixListener::bind(&legacy_sock).unwrap();
        let legacy_srv_agent = Arc::clone(&legacy_agent);
        let legacy_server = thread::spawn(move || {
            let _ = serve_listener(legacy_listener, legacy_srv_agent);
        });

        let legacy_stream = connect_ready_agent(&legacy_sock, Duration::from_secs(2)).unwrap();
        let mut legacy_session = Session::offer(
            &legacy_stream,
            Duration::from_secs(2),
            (1, hack_vm_protocol::VERSION),
            legacy_caps,
        )
        .unwrap();
        assert!(!legacy_session.has_capability(CAP_CONTAINER_STOP_SIGNAL));
        let mut legacy_restarted = Vec::new();
        restart_stack_session_until(
            &mut legacy_session,
            None,
            &manifest,
            &[],
            Some("postgres"),
            Duration::from_secs(2),
            None,
            &mut |_| Ok(()),
            &mut legacy_restarted,
        )
        .unwrap();
        assert!(stop_container_for_down(
            &mut legacy_session,
            "postgres",
            ContainerStopSignal::Int,
            1_000,
        ));
        assert_eq!(
            *containers.stops.lock().unwrap(),
            vec![
                ("postgres".to_owned(), None, true),
                ("postgres".to_owned(), None, false),
            ]
        );
        let _ = legacy_session.shutdown(false);
        drop(legacy_session);
        drop(legacy_stream);
        legacy_server.join().unwrap();

        // 4. P2-2 regression: direct bootstrap/restart session calls prevalidate every targeted
        //    service's stop_signal before issuing ANY start or stop RPC.
        {
            struct ZeroRpcContainers {
                starts: std::sync::atomic::AtomicUsize,
                stops: std::sync::atomic::AtomicUsize,
            }
            impl ContainerOps for ZeroRpcContainers {
                fn run_container(
                    &self,
                    _input: &ContainerRunInput,
                ) -> io::Result<ContainerRunOutcome> {
                    unreachable!()
                }
                fn start_container(
                    &self,
                    _input: &ContainerStartInput,
                ) -> io::Result<ContainerStartOutcome> {
                    self.starts.fetch_add(1, Ordering::SeqCst);
                    unreachable!("prevalidation must reject before start_container")
                }
                fn stop_container(
                    &self,
                    _id: &str,
                    _grace_ms: u32,
                ) -> io::Result<ContainerStopOutcome> {
                    self.stops.fetch_add(1, Ordering::SeqCst);
                    unreachable!("prevalidation must reject before stop_container")
                }
                fn stop_container_keep_state(
                    &self,
                    _id: &str,
                    _grace_ms: u32,
                ) -> io::Result<ContainerStopOutcome> {
                    self.stops.fetch_add(1, Ordering::SeqCst);
                    unreachable!("prevalidation must reject before stop_container_keep_state")
                }
            }

            let zero_ops = Arc::new(ZeroRpcContainers {
                starts: std::sync::atomic::AtomicUsize::new(0),
                stops: std::sync::atomic::AtomicUsize::new(0),
            });
            let z_sock = dir.join("preval.sock");
            let z_agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-a000-000000000090".into(),
                    "00000000-0000-4000-a000-000000000091".into(),
                    "6.18.60".into(),
                    Arc::new(FakeSystem::new(&dir)),
                )
                .with_containers(zero_ops.clone()),
            );
            let z_listener = UnixListener::bind(&z_sock).unwrap();
            let z_srv = thread::spawn(move || {
                let _ = serve_listener(z_listener, z_agent);
            });
            let z_stream = connect_ready_agent(&z_sock, Duration::from_secs(2)).unwrap();
            let mut z_sess = Session::ready(&z_stream, Duration::from_secs(2)).unwrap();

            // `web` (stopped first in reverse wave order) is valid, `postgres` (later) is invalid.
            let bad_manifest = make_manifest(Some("SIGKILL"));
            assert!(
                bootstrap_stack_session(&mut z_sess, &bad_manifest, &[], Duration::from_secs(2))
                    .is_err()
            );
            let mut out = Vec::new();
            assert!(
                restart_stack_session_until(
                    &mut z_sess,
                    None,
                    &bad_manifest,
                    &[],
                    None,
                    Duration::from_secs(2),
                    None,
                    &mut |_| Ok(()),
                    &mut out,
                )
                .is_err()
            );
            assert_eq!(zero_ops.starts.load(Ordering::SeqCst), 0);
            assert_eq!(zero_ops.stops.load(Ordering::SeqCst), 0);
            let _ = z_sess.shutdown(false);
            drop(z_sess);
            drop(z_stream);
            z_srv.join().unwrap();
        }

        // 5. P2-1 & provisional-recovery regression: partial restart (postgres omitted from
        //    `state.services`) AND provisional startup (`service_order: []`) both recover reverse
        //    topological order and SIGINT from the digest-verified admitted manifest, while a
        //    tampered digest is rejected.
        {
            let admitted_dir = dir.join("partial-down");
            fs::create_dir_all(&admitted_dir).unwrap();
            let digest = write_admitted_manifest(&admitted_dir, &manifest).unwrap();
            let partial_state = StackState {
                schema_version: 1,
                name: manifest.name.clone(),
                worker_pid: 1,
                worker_start_token: 1,
                proxy_pid: None,
                proxy_start_token: None,
                boot_uuid: "00000000-0000-4000-a000-000000000001".into(),
                incarnation_uuid: "00000000-0000-4000-a000-000000000002".into(),
                started_unix_ms: 0,
                agent_sock: admitted_dir.join("agent.sock"),
                control_sock: admitted_dir.join("control.sock"),
                libkrun_path: PathBuf::from("/usr/lib/libkrun.dylib"),
                admitted_manifest_sha256: Some(digest.clone()),
                host_boot_id: host_boot_id().unwrap(),
                service_order: vec!["postgres".into(), "web".into()],
                services: vec![], // postgres omitted after failed readiness during restart
                forwards: vec![],
                provisional: false,
            };
            let DownStopPlan {
                order,
                signals: recovered,
                ..
            } = resolve_down_stop_plan(&admitted_dir, &partial_state);
            assert_eq!(order, vec!["postgres", "web"]);
            assert_eq!(recovered.get("postgres"), Some(&ContainerStopSignal::Int));
            assert_eq!(recovered.get("web"), None);

            // Provisional startup state (empty `service_order` and `services`) recovers reverse
            // topological order and dispatches SIGINT to `postgres` during down.
            let provisional_state = StackState {
                service_order: vec![],
                provisional: true,
                ..partial_state.clone()
            };
            containers.stops.lock().unwrap().clear();
            let prov_sock = dir.join("prov.sock");
            let prov_agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-a000-000000000092".into(),
                    "00000000-0000-4000-a000-000000000093".into(),
                    "6.18.60".into(),
                    Arc::new(FakeSystem::new(&dir)),
                )
                .with_containers(containers.clone()),
            );
            let prov_listener = UnixListener::bind(&prov_sock).unwrap();
            let prov_srv = thread::spawn(move || {
                let _ = serve_listener(prov_listener, prov_agent);
            });
            let prov_stream = connect_ready_agent(&prov_sock, Duration::from_secs(2)).unwrap();
            let mut prov_sess = Session::ready(&prov_stream, Duration::from_secs(2)).unwrap();
            let plan = resolve_down_stop_plan(&admitted_dir, &provisional_state);
            assert_eq!(plan.dag().unwrap().1.len(), 2);
            let stopped = stop_services_for_down(
                &mut prov_sess,
                &plan,
                Duration::from_secs(1),
                DownPurpose::Recovery,
            );
            assert_eq!(stopped.containers_stopped, vec!["web", "postgres"]);
            assert!(stopped.kill_timeouts.is_empty());
            assert_eq!(
                *containers.stops.lock().unwrap(),
                vec![
                    ("web".to_owned(), None, false),
                    ("postgres".to_owned(), Some(ContainerStopSignal::Int), false),
                ]
            );
            let _ = prov_sess.shutdown(false);
            drop(prov_sess);
            drop(prov_stream);
            prov_srv.join().unwrap();

            // Tampered admitted manifest digest must NOT be trusted.
            let mut tampered_state = provisional_state;
            tampered_state.admitted_manifest_sha256 = Some("0".repeat(64));
            let tampered = resolve_down_stop_plan(&admitted_dir, &tampered_state);
            assert!(tampered.order.is_empty());
            assert!(tampered.signals.is_empty());
            assert!(tampered.dag().is_none());
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stack_wait_ready_eliminates_exec_ps_polls_preserves_generation_and_falls_back_on_legacy() {
        use std::sync::atomic::AtomicUsize;

        struct CountingReadyContainers {
            start_calls: AtomicUsize,
            start_gen_calls: AtomicUsize,
            wait_ready_calls: AtomicUsize,
            exec_calls: AtomicUsize,
            ps_calls: AtomicUsize,
            full_left: AtomicUsize,
            replace_on_full: AtomicBool,
            return_exited: AtomicBool,
            return_unknown: AtomicBool,
            require_probe_budget_ms: AtomicU64,
            delay_ms: AtomicU64,
            active_gen: AtomicU64,
        }
        impl Default for CountingReadyContainers {
            fn default() -> Self {
                Self {
                    start_calls: AtomicUsize::new(0),
                    start_gen_calls: AtomicUsize::new(0),
                    wait_ready_calls: AtomicUsize::new(0),
                    exec_calls: AtomicUsize::new(0),
                    ps_calls: AtomicUsize::new(0),
                    full_left: AtomicUsize::new(0),
                    replace_on_full: AtomicBool::new(false),
                    return_exited: AtomicBool::new(false),
                    return_unknown: AtomicBool::new(false),
                    require_probe_budget_ms: AtomicU64::new(0),
                    delay_ms: AtomicU64::new(0),
                    active_gen: AtomicU64::new(0),
                }
            }
        }
        impl ContainerOps for CountingReadyContainers {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                unreachable!()
            }
            fn start_container(
                &self,
                _input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                self.start_calls.fetch_add(1, Ordering::SeqCst);
                Ok(ContainerStartOutcome {
                    pid: 300,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn start_container_gen(
                &self,
                _input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                self.start_gen_calls.fetch_add(1, Ordering::SeqCst);
                let g = self.active_gen.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(ContainerStartGenOutcome {
                    pid: 301,
                    generation: g,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn wait_container_ready(
                &self,
                input: &ContainerWaitReadyInput,
            ) -> io::Result<AgentContainerWaitReadyOutcome> {
                self.wait_ready_calls.fetch_add(1, Ordering::SeqCst);
                let delay = self.delay_ms.load(Ordering::SeqCst);
                if delay > 0 {
                    thread::sleep(Duration::from_millis(delay));
                }
                if self.full_left.load(Ordering::SeqCst) > 0 {
                    self.full_left.fetch_sub(1, Ordering::SeqCst);
                    if self.replace_on_full.load(Ordering::SeqCst) {
                        self.active_gen.fetch_add(1, Ordering::SeqCst);
                    }
                    return Err(io::Error::from(io::ErrorKind::OutOfMemory));
                }
                if input.generation != self.active_gen.load(Ordering::SeqCst) {
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                }
                if self.return_unknown.load(Ordering::SeqCst) {
                    return Err(io::Error::other("unknown monitor status"));
                }
                if self.return_exited.load(Ordering::SeqCst) {
                    return Ok(AgentContainerWaitReadyOutcome {
                        ready: false,
                        container_exited: true,
                        exit_code: 13,
                        attempts: 1,
                        wait_us: 100,
                    });
                }
                let min_budget = self.require_probe_budget_ms.load(Ordering::SeqCst);
                if min_budget > 0
                    && (u64::from(input.timeout_ms) < min_budget
                        || u64::from(input.probe_timeout_ms) < min_budget)
                {
                    // Simulate probe killed by insufficient slice/probe budget before completing.
                    return Ok(AgentContainerWaitReadyOutcome {
                        ready: false,
                        container_exited: false,
                        exit_code: 124,
                        attempts: 1,
                        wait_us: 1_000,
                    });
                }
                Ok(AgentContainerWaitReadyOutcome {
                    ready: true,
                    container_exited: false,
                    exit_code: 0,
                    attempts: 2,
                    wait_us: 500,
                })
            }
            fn exec_container(
                &self,
                input: &ContainerExecInput,
            ) -> io::Result<ContainerExecOutcome> {
                self.exec_calls.fetch_add(1, Ordering::SeqCst);
                let min_budget = self.require_probe_budget_ms.load(Ordering::SeqCst);
                let exit_code = if min_budget > 0 && u64::from(input.timeout_ms) < min_budget {
                    124
                } else {
                    0
                };
                Ok(ContainerExecOutcome {
                    exit_code,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    exec_us: 100,
                })
            }
            fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
                self.ps_calls.fetch_add(1, Ordering::SeqCst);
                Ok(vec![ContainerSummary {
                    id: "db".into(),
                    pid: 300,
                    state: "running".into(),
                    exit_code: 0,
                    memory_current_bytes: 1024,
                }])
            }
        }

        let dir = short_temp_dir("hvm-cwr");
        let manifest = StackManifest {
            name: "wait-ready".into(),
            internet: false,
            cpus: 2,
            memory_mib: 256,
            rootfs: Some(dir.join("rootfs")),
            agent: None,
            owner_token: None,
            disks: vec![],
            shares: vec![],
            services: vec![
                StackServiceSpec {
                    id: "db".into(),
                    erofs_devices: vec!["/dev/vdb".into()],
                    argv: vec!["/usr/bin/postgres".into()],
                    env: vec![],
                    workdir: "/".into(),
                    memory_max_mib: None,
                    depends_on: vec![],
                    ports: vec![],
                    health_http_path: None,
                    health_exec_argv: Some(vec!["pg_isready".into()]),
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
                StackServiceSpec {
                    id: "web".into(),
                    erofs_devices: vec!["/dev/vdc".into()],
                    argv: vec!["/usr/bin/web".into()],
                    env: vec![],
                    workdir: "/".into(),
                    memory_max_mib: None,
                    depends_on: vec!["db".into()],
                    ports: vec![],
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
            ],
        };

        let c = Arc::new(CountingReadyContainers::default());
        let sock = dir.join("agent.sock");
        let agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-a000-0000000000a1".into(),
                "00000000-0000-4000-a000-0000000000a2".into(),
                "6.18.60".into(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_containers(c.clone()),
        );
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let _ = serve_listener(listener, agent);
        });

        // 1. Negotiated CAP_CONTAINER_WAIT_READY completes with ZERO exec & ZERO ps RPCs.
        let st = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut sess = Session::ready(&st, Duration::from_secs(2)).unwrap();
        bootstrap_stack_session(&mut sess, &manifest, &[], Duration::from_secs(5))
            .expect("ContainerWaitReady bootstrap succeeds");
        assert_eq!(c.start_gen_calls.load(Ordering::SeqCst), 2);
        assert_eq!(c.wait_ready_calls.load(Ordering::SeqCst), 1);
        assert_eq!(c.exec_calls.load(Ordering::SeqCst), 0);
        assert_eq!(c.ps_calls.load(Ordering::SeqCst), 0);

        // 2. Transient Full retries with same generation (zero exec/ps fallback).
        c.full_left.store(2, Ordering::SeqCst);
        bootstrap_stack_session(&mut sess, &manifest, &[], Duration::from_secs(5))
            .expect("transient Full retry succeeds");
        assert_eq!(c.wait_ready_calls.load(Ordering::SeqCst), 4);
        assert_eq!(c.exec_calls.load(Ordering::SeqCst), 0);
        assert_eq!(c.ps_calls.load(Ordering::SeqCst), 0);

        // 3. Full -> replacement generation -> Conflict fails closed, never starts web.
        let web_starts_before = c.start_calls.load(Ordering::SeqCst);
        c.full_left.store(1, Ordering::SeqCst);
        c.replace_on_full.store(true, Ordering::SeqCst);
        let conflict_err =
            bootstrap_stack_session(&mut sess, &manifest, &[], Duration::from_secs(5))
                .expect_err("replacement generation after Full must fail closed");
        assert!(conflict_err.to_string().contains("changed or conflicted"));
        assert_eq!(c.start_calls.load(Ordering::SeqCst), web_starts_before);
        assert_eq!(c.exec_calls.load(Ordering::SeqCst), 0);
        c.replace_on_full.store(false, Ordering::SeqCst);

        // 4. ContainerExited fails fast with exact exit code; Unknown fails closed.
        c.return_exited.store(true, Ordering::SeqCst);
        let exit_err = bootstrap_stack_session(&mut sess, &manifest, &[], Duration::from_secs(5))
            .expect_err("exited db must fail fast");
        assert!(exit_err.to_string().contains("exited with code 13"));
        c.return_exited.store(false, Ordering::SeqCst);

        c.return_unknown.store(true, Ordering::SeqCst);
        let unk_err = bootstrap_stack_session(&mut sess, &manifest, &[], Duration::from_secs(5))
            .expect_err("unknown monitor state must fail closed");
        assert!(unk_err.to_string().contains("unknown"));
        c.return_unknown.store(false, Ordering::SeqCst);

        // 5. Delayed Ready past aggregate deadline is rejected.
        c.delay_ms.store(120, Ordering::SeqCst);
        let late_err =
            bootstrap_stack_session(&mut sess, &manifest, &[], Duration::from_millis(70))
                .expect_err("late Ready past aggregate deadline must fail");
        let late_msg = late_err.to_string();
        assert!(
            late_msg.contains("timed out") || late_msg.contains("Deadline"),
            "expected timeout/deadline, got: {late_msg}"
        );
        c.delay_ms.store(0, Ordering::SeqCst);
        drop(sess);
        drop(st);

        // 5b. P1-1 regression: a probe requiring 1,200 ms succeeds on BOTH negotiated
        //     CAP_CONTAINER_WAIT_READY and legacy ContainerExec paths when aggregate budget permits.
        c.require_probe_budget_ms.store(1_200, Ordering::SeqCst);
        let st_slow = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut sess_slow = Session::ready(&st_slow, Duration::from_secs(2)).unwrap();
        bootstrap_stack_session(&mut sess_slow, &manifest, &[], Duration::from_secs(5))
            .expect("1,200 ms health probe must succeed on negotiated ContainerWaitReady path");
        drop(sess_slow);
        drop(st_slow);

        // 6. Legacy agent without CAP_CONTAINER_WAIT_READY falls back cleanly to ContainerExec
        //    (and also permits the 1,200 ms probe).
        let legacy_st = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let legacy_caps = hack_vm_protocol::ALL_CAPABILITIES & !CAP_CONTAINER_WAIT_READY;
        let mut legacy_sess = Session::offer(
            &legacy_st,
            Duration::from_secs(2),
            (1, hack_vm_protocol::VERSION),
            legacy_caps,
        )
        .unwrap();
        assert!(!legacy_sess.has_capability(CAP_CONTAINER_WAIT_READY));
        let wait_ready_before = c.wait_ready_calls.load(Ordering::SeqCst);
        bootstrap_stack_session(&mut legacy_sess, &manifest, &[], Duration::from_secs(5))
            .expect("legacy agent without CAP_CONTAINER_WAIT_READY falls back to ContainerExec");
        assert_eq!(c.wait_ready_calls.load(Ordering::SeqCst), wait_ready_before);
        assert_eq!(c.exec_calls.load(Ordering::SeqCst), 1);
        c.require_probe_budget_ms.store(0, Ordering::SeqCst);

        let _ = legacy_sess.shutdown(false);
        drop(legacy_sess);
        drop(legacy_st);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn port_proxy_preserves_space_for_every_stalled_direction() {
        let mut scratch = ProxyScratch::new();
        scratch.bytes.fill(0x5a);
        let mut tails = Vec::new();
        for i in 0..2 * MAX_PROXY_CONNS {
            let size = scratch.read_limit();
            assert!((PROXY_MIN_READ..=PROXY_RELAY_BUF_SIZE).contains(&size));
            let sent = if i == 0 { 37 } else { 0 };
            let tail = scratch.save_tail(sent, size);
            assert_eq!(tail.len(), size - sent);
            tails.push(tail);
        }
        assert_eq!(
            tails.iter().map(|v| v.len()).sum::<usize>(),
            PROXY_PENDING_LIMIT
        );
        assert_eq!(scratch.spare, 0);
        tails.swap_remove(0);
        scratch.spare = PROXY_SPARE_BYTES;
        for tail in &tails {
            scratch.account(tail.len());
        }
        assert_eq!(scratch.read_limit(), PROXY_RELAY_BUF_SIZE - 37);
    }

    #[test]
    fn port_proxy_keeps_only_a_stalled_writers_tail_until_half_close() {
        let (mut sender, src) = UnixStream::pair().unwrap();
        let (mut dst, mut reader) = UnixStream::pair().unwrap();
        dst.set_nonblocking(true).unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();

        let mut scratch = ProxyScratch::new();
        let mut queued = 0;
        for fill in [&scratch.bytes[..], &scratch.bytes[..1]] {
            loop {
                match dst.write(fill) {
                    Ok(n) if n > 0 => queued += n,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    other => panic!("unexpected send queue result {other:?}"),
                }
            }
        }
        let mut half = ProxyHalf::default();
        let payload = b"waiting on a slow reader";
        sender.write_all(payload).unwrap();
        sender.shutdown(Shutdown::Write).unwrap();
        let step = |half: &mut ProxyHalf, buf: &mut ProxyScratch| {
            half.step(src.as_raw_fd(), dst.as_raw_fd(), buf)
        };
        assert!(step(&mut half, &mut scratch));
        assert_eq!(&*half.pending, payload);
        scratch.bytes.fill(0x55);
        assert!(step(&mut half, &mut scratch));
        assert!(half.end.is_none());
        reader.read_exact(&mut vec![0; queued]).unwrap();
        assert!(step(&mut half, &mut scratch));
        assert!(!half.has_data());
        assert!(half.end.is_none());
        assert!(step(&mut half, &mut scratch));
        assert!(half.end == Some(ProxyEnd::SourceClosed));
        let mut reply = Vec::new();
        reader.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, payload);
    }

    #[test]
    fn port_proxy_multiplexes_concurrent_large_streams_and_half_close() {
        let dir = short_temp_dir("hvm-pxm");
        let uds_path = dir.join("f6000.sock");
        let ready_path = dir.join("proxy-ready.json");
        let uds_listener = UnixListener::bind(&uds_path).unwrap();

        const CONNS: usize = 12;
        const PAYLOAD_LEN: usize = 192 * 1024;
        const IO_TIMEOUT: Duration = Duration::from_secs(5);
        let backend = thread::spawn(move || {
            let mut workers = Vec::with_capacity(CONNS);
            for _ in 0..CONNS {
                let (mut stream, _) = uds_listener.accept().unwrap();
                workers.push(thread::spawn(move || {
                    let mut received = Vec::with_capacity(PAYLOAD_LEN);
                    // On macOS a blocking Unix read can time out after the last
                    // bytes even when the next read returns EOF. Keep partial
                    // reads and require an actual EOF before echoing anything.
                    stream
                        .set_read_timeout(Some(Duration::from_millis(200)))
                        .unwrap();
                    stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
                    let deadline = Instant::now() + IO_TIMEOUT;
                    loop {
                        match stream.read_to_end(&mut received) {
                            Ok(_) => break,
                            Err(err)
                                if matches!(
                                    err.kind(),
                                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                                ) && Instant::now() < deadline => {}
                            Err(err) => panic!(
                                "waiting for proxy EOF after {} bytes: {err}",
                                received.len()
                            ),
                        }
                    }
                    stream.write_all(&received).unwrap();
                    let _ = stream.shutdown(Shutdown::Write);
                }));
            }
            for w in workers {
                w.join().unwrap();
            }
        });

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let ready_clone = ready_path.clone();
        let spec = ProxySpec {
            bindings: vec![ProxyBindingSpec {
                service_id: "api".to_owned(),
                host_port: 0,
                guest_port: 8080,
                vsock_port: 6000,
                host_socket_path: uds_path,
            }],
        };
        let proxy_thread =
            thread::spawn(move || run_port_proxy_loop(&spec, &ready_clone, &stop_clone));

        let deadline = Instant::now() + Duration::from_secs(3);
        while !ready_path.is_file() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let ready: ProxyReadyReport =
            read_bounded_json_file(&ready_path, MAX_PERSISTED_JSON_BYTES, "read ready").unwrap();
        let bound_port = ready.bindings[0].host_port;

        let mut clients = Vec::with_capacity(CONNS);
        for i in 0..CONNS {
            clients.push(thread::spawn(move || {
                let mut stream = TcpStream::connect(("127.0.0.1", bound_port)).unwrap();
                stream.set_read_timeout(Some(2 * IO_TIMEOUT)).unwrap();
                stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
                let len = PAYLOAD_LEN + i * (PROXY_RELAY_BUF_SIZE + 1);
                let payload: Vec<u8> = (0..len).map(|j| ((j + i * 31) % 251) as u8).collect();
                let mut writer = stream.try_clone().unwrap();
                let expected = payload.clone();
                let send_thread = thread::spawn(move || {
                    writer.write_all(&payload).unwrap();
                    writer.shutdown(Shutdown::Write).unwrap();
                });
                let mut echoed = Vec::with_capacity(PAYLOAD_LEN);
                stream.read_to_end(&mut echoed).unwrap();
                send_thread.join().unwrap();
                assert_eq!(echoed.len(), expected.len());
                assert_eq!(echoed, expected);
            }));
        }
        for c in clients {
            c.join().unwrap();
        }

        stop_flag.store(true, Ordering::SeqCst);
        proxy_thread.join().unwrap().expect("proxy exits cleanly");
        backend.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn port_proxy_isolates_refused_backend_and_stops_cleanly_with_idle_peer() {
        let dir = short_temp_dir("hvm-pxr");
        let missing_uds = dir.join("missing.sock");
        let live_uds = dir.join("live.sock");
        let ready_path = dir.join("proxy-ready.json");
        let uds_listener = UnixListener::bind(&live_uds).unwrap();

        let backend = thread::spawn(move || {
            let (mut stream, _) = uds_listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            stream.write_all(b"ready").unwrap();
            assert_eq!(stream.read(&mut [0; 1]).unwrap(), 0);
        });

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let ready_clone = ready_path.clone();
        let spec = ProxySpec {
            bindings: vec![
                ProxyBindingSpec {
                    service_id: "missing".to_owned(),
                    host_port: 0,
                    guest_port: 8081,
                    vsock_port: 6001,
                    host_socket_path: missing_uds,
                },
                ProxyBindingSpec {
                    service_id: "live".to_owned(),
                    host_port: 0,
                    guest_port: 8080,
                    vsock_port: 6000,
                    host_socket_path: live_uds,
                },
            ],
        };
        let proxy_thread =
            thread::spawn(move || run_port_proxy_loop(&spec, &ready_clone, &stop_clone));

        let deadline = Instant::now() + Duration::from_secs(3);
        while !ready_path.is_file() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let ready: ProxyReadyReport =
            read_bounded_json_file(&ready_path, MAX_PERSISTED_JSON_BYTES, "read ready").unwrap();
        let missing_port = ready.bindings[0].host_port;
        let live_port = ready.bindings[1].host_port;

        let mut refused_client = TcpStream::connect(("127.0.0.1", missing_port)).unwrap();
        refused_client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut probe = [0u8; 8];
        let read_res = refused_client.read(&mut probe);
        match read_res {
            Ok(0) => {}
            Err(err) if err.kind() == io::ErrorKind::ConnectionReset => {}
            other => panic!("expected refused peer to close, got {other:?}"),
        }

        let mut idle_client = TcpStream::connect(("127.0.0.1", live_port)).unwrap();
        idle_client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut marker = [0; 5];
        idle_client.read_exact(&mut marker).unwrap();
        assert_eq!(&marker, b"ready");
        let stop_started = Instant::now();
        stop_flag.store(true, Ordering::SeqCst);
        proxy_thread.join().unwrap().expect("proxy exits cleanly");
        assert!(stop_started.elapsed() < Duration::from_secs(1));
        backend.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stack_worker_returns_guest_memory_unless_the_caller_turned_it_off() {
        // `-` is the private project launch; a path is the manifest-file launch.
        for manifest in ["-", "/tmp/stack-request-manifest.json"] {
            let options = StackUpOptions {
                manifest_path: manifest.into(),
                state_dir: "/tmp/stack".into(),
                libkrun_path: "/tmp/libkrun.dylib".into(),
                timeout: Duration::from_secs(1),
            };
            for (caller, sent) in [
                (None, "1"),
                (Some(""), "1"),
                (Some("1"), "1"),
                (Some("true"), "1"),
                (Some("on"), "1"),
                (Some("0"), "0"),
                (Some("false"), "0"),
                (Some("off"), "0"),
                (Some("OFF"), "0"),
                (Some(" no "), "0"),
            ] {
                let command = stack_worker_command(
                    Path::new("/tmp/hack-vmm"),
                    &options,
                    caller.map(OsStr::new),
                );
                assert_eq!(
                    command.get_envs().collect::<Vec<_>>(),
                    [(OsStr::new("SMOLVM_BALLOON_RECLAIM"), Some(OsStr::new(sent)))],
                    "{manifest} {caller:?}"
                );
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hint_free_does_not_wait_for_a_full_unix_accept_queue() {
        let dir = short_temp_dir("hvm-queue");
        let sock = dir.join("control.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        // SAFETY: listener owns a live AF_UNIX socket. On Linux a backlog
        // of zero admits one client before the next connect would block.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        let queued = UnixStream::connect(&sock).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let client = thread::spawn(move || {
            let result = hint_free_pages_on_control_socket(&sock, Duration::from_millis(50));
            let _ = tx.send(result);
        });
        let result = rx.recv_timeout(Duration::from_millis(600));
        drop(listener);
        drop(queued);
        client.join().unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(result, Ok(None));
    }

    #[test]
    fn hint_free_accepts_a_reply_terminated_by_eof() {
        let dir = short_temp_dir("hvm-eof");
        let sock = dir.join("control.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut cmd = [0; 14];
            stream.read_exact(&mut cmd).unwrap();
            assert_eq!(&cmd, b"HINT_FREE 200\n");
            stream.write_all(b"OK hinted 4096 bytes in 3 ms").unwrap();
        });
        let result = hint_free_pages_on_control_socket(&sock, Duration::from_millis(200));
        server.join().unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(result, Some(4096));
    }

    #[test]
    fn hint_free_does_not_reset_its_budget_for_an_incomplete_reply() {
        let dir = short_temp_dir("hvm-slow");
        let sock = dir.join("control.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut cmd = [0; 13];
            stream.read_exact(&mut cmd).unwrap();
            assert_eq!(&cmd, b"HINT_FREE 50\n");
            let _ = stream.write_all(b"OK hinted ");
            thread::sleep(Duration::from_millis(120));
            let _ = stream.write_all(b"1024 bytes in 120 ms\n");
        });
        let result = hint_free_pages_on_control_socket(&sock, Duration::from_millis(50));
        server.join().unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(result, None);
    }

    #[test]
    fn hint_free_pages_on_control_socket_parses_ok_and_fails_open_safely() {
        assert_eq!(
            parse_hint_free_reply("OK hinted 67108864 bytes in 4 ms\n"),
            Some(67_108_864)
        );
        assert_eq!(
            parse_hint_free_reply("OK hinted 0 bytes in 1 ms\n"),
            Some(0)
        );
        assert_eq!(
            parse_hint_free_reply("ERR ENOTSUP the guest did not negotiate free page hinting\n"),
            None
        );
        assert_eq!(
            parse_hint_free_reply("ERR ENODEV no balloon device\n"),
            None
        );
        assert_eq!(parse_hint_free_reply("OK hinted nope bytes\n"), None);

        let dir = short_temp_dir("hvm-hf");
        let absent = dir.join("absent.sock");
        assert_eq!(
            hint_free_pages_on_control_socket(&absent, Duration::from_millis(200)),
            None
        );

        let sock = dir.join("control.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let (mut s1, _) = listener.accept().unwrap();
            let mut req1 = [0u8; 64];
            let n1 = s1.read(&mut req1).unwrap();
            assert_eq!(std::str::from_utf8(&req1[..n1]).unwrap(), "HINT_FREE 200\n");
            s1.write_all(b"OK hinted 50331648 bytes in 6 ms\n").unwrap();

            let (mut s2, _) = listener.accept().unwrap();
            let mut req2 = [0u8; 64];
            let _ = s2.read(&mut req2);
            s2.write_all(b"ERR ENOTSUP the guest did not negotiate free page hinting\n")
                .unwrap();

            let (mut s3, _) = listener.accept().unwrap();
            let mut req3 = [0u8; 64];
            let _ = s3.read(&mut req3);
            thread::sleep(Duration::from_millis(450));
            drop(s3);
        });

        assert_eq!(
            hint_free_pages_on_control_socket(&sock, Duration::from_millis(200)),
            Some(50_331_648)
        );
        assert_eq!(
            hint_free_pages_on_control_socket(&sock, Duration::from_millis(200)),
            None
        );
        let stall_start = Instant::now();
        assert_eq!(
            hint_free_pages_on_control_socket(&sock, Duration::from_millis(50)),
            None
        );
        assert!(stall_start.elapsed() < Duration::from_millis(400));

        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn port_proxy_limits_the_drain_to_rejected_uploads_after_reply_completion() {
        let (mut client, tcp) = UnixStream::pair().unwrap();
        let (unix, _backend) = UnixStream::pair().unwrap();
        let mut conn = ProxyConn {
            tcp_fd: tcp.into(),
            unix_fd: unix.into(),
            unix_connecting: false,
            tcp_to_unix: ProxyHalf::default(),
            unix_to_tcp: ProxyHalf::default(),
            drain_until: None,
        };
        conn.tcp_to_unix.end = Some(ProxyEnd::WriteFailed);
        assert!(conn.keep_after_relay());
        assert!(conn.drain_until.is_none(), "reply still in flight");
        conn.unix_to_tcp.end = Some(ProxyEnd::WriteFailed);
        assert!(!conn.keep_after_relay(), "no response channel");
        conn.unix_to_tcp.end = Some(ProxyEnd::SourceClosed);
        conn.tcp_to_unix.end = Some(ProxyEnd::SourceClosed);
        assert!(!conn.keep_after_relay(), "ordinary half-close");

        conn.tcp_to_unix.end = Some(ProxyEnd::WriteFailed);
        assert!(conn.keep_after_relay());
        let deadline = conn.drain_until.unwrap();
        let mut scratch = ProxyScratch::new();
        assert!(conn.drain_upload(deadline, 0, &mut scratch));
        client.write_all(b"x").unwrap();
        assert!(conn.drain_upload(deadline, libc::POLLIN, &mut scratch));
        assert_eq!(scratch.bytes[0], b'x');
        assert_eq!(
            conn.drain_until,
            Some(deadline),
            "input cannot renew the deadline"
        );
        let expired = Instant::now();
        assert!(!conn.drain_upload(expired, 0, &mut scratch));
        assert!(!conn.drain_upload(expired, libc::POLLIN, &mut scratch));
        client.shutdown(Shutdown::Write).unwrap();
        assert!(!conn.drain_upload(deadline, libc::POLLIN, &mut scratch));
    }

    #[test]
    fn port_proxy_preserves_early_backend_response_when_upload_hits_epipe() {
        assert_early_backend_response(512 * 1024);
    }

    #[test]
    fn port_proxy_drains_a_rejected_upload_larger_than_the_tcp_send_queue() {
        assert_early_backend_response(4 * 1024 * 1024);
    }

    fn assert_early_backend_response(upload_bytes: usize) {
        let dir = short_temp_dir("hvm-px-413");
        let uds_path = dir.join("backend.sock");
        let ready_path = dir.join("proxy-ready.json");
        let uds_listener = UnixListener::bind(&uds_path).unwrap();

        let expected_response = format!(
            "HTTP/1.1 413 Payload Too Large\r\nContent-Length: 256\r\nConnection: close\r\n\r\n{}",
            "R".repeat(256)
        );
        let resp_for_backend = expected_response.clone();

        let backend = thread::spawn(move || {
            let (mut stream, _) = uds_listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut req_head = [0u8; 16];
            stream.read_exact(&mut req_head).unwrap();
            // Reject the large upload immediately: send the complete HTTP error response
            // and close both sides while the client still has hundreds of KiB to upload.
            stream.write_all(resp_for_backend.as_bytes()).unwrap();
            let _ = stream.shutdown(Shutdown::Both);
        });

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let ready_clone = ready_path.clone();
        let spec = ProxySpec {
            bindings: vec![ProxyBindingSpec {
                service_id: "upload".to_owned(),
                host_port: 0,
                guest_port: 8080,
                vsock_port: 6000,
                host_socket_path: uds_path,
            }],
        };
        let proxy_thread =
            thread::spawn(move || run_port_proxy_loop(&spec, &ready_clone, &stop_clone));

        let deadline = Instant::now() + Duration::from_secs(3);
        while !ready_path.is_file() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let ready: ProxyReadyReport =
            read_bounded_json_file(&ready_path, MAX_PERSISTED_JSON_BYTES, "read ready").unwrap();
        let port = ready.bindings[0].host_port;

        let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut writer = client.try_clone().unwrap();
        let uploader = thread::spawn(move || {
            let payload = vec![b'U'; upload_bytes];
            let sent = writer.write_all(&payload);
            let _ = writer.shutdown(Shutdown::Write);
            sent
        });

        let mut received = Vec::new();
        client.read_to_end(&mut received).unwrap();
        let sent = uploader.join().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&received),
            expected_response,
            "EPIPE on upload forwarding must never discard the backend's queued reverse response"
        );
        sent.expect("closing the proxy with unread upload bytes can reset the client");

        stop_flag.store(true, Ordering::SeqCst);
        proxy_thread.join().unwrap().expect("proxy exits cleanly");
        backend.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn port_proxy_bounds_accept_burst_against_refused_backend_without_starving_relays_or_shutdown()
    {
        let dir = short_temp_dir("hvm-px-flood");
        let missing_uds = dir.join("missing.sock");
        let live_uds = dir.join("live.sock");
        let ready_path = dir.join("proxy-ready.json");
        let uds_listener = UnixListener::bind(&live_uds).unwrap();

        let backend = thread::spawn(move || {
            let (mut stream, _) = uds_listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut buf = [0u8; 32];
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if stream.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
        });

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let ready_clone = ready_path.clone();
        let spec = ProxySpec {
            bindings: vec![
                ProxyBindingSpec {
                    service_id: "missing".to_owned(),
                    host_port: 0,
                    guest_port: 8081,
                    vsock_port: 6001,
                    host_socket_path: missing_uds,
                },
                ProxyBindingSpec {
                    service_id: "live".to_owned(),
                    host_port: 0,
                    guest_port: 8080,
                    vsock_port: 6000,
                    host_socket_path: live_uds,
                },
            ],
        };
        let proxy_thread =
            thread::spawn(move || run_port_proxy_loop(&spec, &ready_clone, &stop_clone));

        let deadline = Instant::now() + Duration::from_secs(3);
        while !ready_path.is_file() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let ready: ProxyReadyReport =
            read_bounded_json_file(&ready_path, MAX_PERSISTED_JSON_BYTES, "read ready").unwrap();
        let missing_port = ready.bindings[0].host_port;
        let live_port = ready.bindings[1].host_port;

        let mut live_client = TcpStream::connect(("127.0.0.1", live_port)).unwrap();
        live_client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();

        let flood_stop = Arc::new(AtomicBool::new(false));
        let flood_stop_clone = Arc::clone(&flood_stop);
        let flooder = thread::spawn(move || {
            while !flood_stop_clone.load(Ordering::Relaxed) {
                if let Ok(stream) = TcpStream::connect(("127.0.0.1", missing_port)) {
                    drop(stream);
                }
            }
        });

        // Established relay must remain responsive under sustained refused-backend arrivals.
        for i in 0..10u8 {
            let msg = [b'A' + i; 16];
            let t0 = Instant::now();
            live_client.write_all(&msg).unwrap();
            let mut reply = [0u8; 16];
            live_client.read_exact(&mut reply).unwrap();
            assert_eq!(reply, msg);
            assert!(
                t0.elapsed() < Duration::from_secs(1),
                "established relay starved during refused-backend accept burst ({:?})",
                t0.elapsed()
            );
        }

        // Shutdown must also complete promptly while the refused-backend flood is still active.
        let stop_started = Instant::now();
        stop_flag.store(true, Ordering::SeqCst);
        proxy_thread.join().unwrap().expect("proxy exits cleanly");
        assert!(
            stop_started.elapsed() < Duration::from_secs(1),
            "shutdown starved during refused-backend accept burst ({:?})",
            stop_started.elapsed()
        );

        flood_stop.store(true, Ordering::Relaxed);
        flooder.join().unwrap();
        drop(live_client);
        backend.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn port_proxy_respects_low_nofile_limit_and_avoids_emfile_cpu_spin() {
        use std::os::unix::process::CommandExt;

        assert_eq!(effective_proxy_max_conns_for_nofile(256, 4), 118);
        assert_eq!(effective_proxy_max_conns_for_nofile(40, 1), 11);
        assert_eq!(effective_proxy_max_conns_for_nofile(16, 2), 1);
        assert_eq!(
            effective_proxy_max_conns_for_nofile(4096, 2),
            MAX_PROXY_CONNS
        );

        let exe = env::current_exe().unwrap();
        let mut cmd = Command::new(exe);
        cmd.arg("--exact")
            .arg("stack_runner::tests::port_proxy_low_nofile_child_helper")
            .arg("--ignored")
            .arg("--nocapture")
            .env("HACK_VMM_TEST_LOW_NOFILE", "1");
        // SAFETY: `getrlimit` and `setrlimit` are async-signal-safe syscalls.
        unsafe {
            cmd.pre_exec(|| {
                let mut rlim = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rlim) != 0 {
                    return Err(io::Error::last_os_error());
                }
                rlim.rlim_cur = rlim.rlim_cur.min(40);
                if libc::setrlimit(libc::RLIMIT_NOFILE, &rlim) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "low-RLIMIT_NOFILE subprocess failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    #[ignore = "invoked by port_proxy_respects_low_nofile_limit_and_avoids_emfile_cpu_spin"]
    fn port_proxy_low_nofile_child_helper() {
        if env::var_os("HACK_VMM_TEST_LOW_NOFILE").is_none() {
            return;
        }
        fn self_cpu_ms() -> u64 {
            let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
            assert_eq!(unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) }, 0);
            let user_ms =
                (usage.ru_utime.tv_sec as u64) * 1000 + (usage.ru_utime.tv_usec as u64) / 1000;
            let sys_ms =
                (usage.ru_stime.tv_sec as u64) * 1000 + (usage.ru_stime.tv_usec as u64) / 1000;
            user_ms + sys_ms
        }

        let dir = short_temp_dir("hvm-px-fd");
        let uds_path = dir.join("echo.sock");
        let ready_path = dir.join("proxy-ready.json");
        let uds_listener = UnixListener::bind(&uds_path).unwrap();

        let backend_done = Arc::new(AtomicBool::new(false));
        let backend_done_clone = Arc::clone(&backend_done);
        let backend = thread::spawn(move || {
            uds_listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !backend_done_clone.load(Ordering::Relaxed) && Instant::now() < deadline {
                match uds_listener.accept() {
                    Ok((mut s, _)) => {
                        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = [0u8; 16];
                        if let Ok(n) = s.read(&mut buf)
                            && n > 0
                        {
                            let _ = s.write_all(&buf[..n]);
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock || is_fd_exhaustion(&e) => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let ready_clone = ready_path.clone();
        let spec = ProxySpec {
            bindings: vec![ProxyBindingSpec {
                service_id: "echo".to_owned(),
                host_port: 0,
                guest_port: 8080,
                vsock_port: 6000,
                host_socket_path: uds_path,
            }],
        };
        let proxy_thread =
            thread::spawn(move || run_port_proxy_loop(&spec, &ready_clone, &stop_clone));

        let deadline = Instant::now() + Duration::from_secs(3);
        while !ready_path.is_file() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let ready: ProxyReadyReport =
            read_bounded_json_file(&ready_path, MAX_PERSISTED_JSON_BYTES, "read ready").unwrap();
        let port = ready.bindings[0].host_port;

        // Exhaust almost every descriptor in this low-NOFILE process so `accept()` or `socket()`
        // hits real `EMFILE` while pending TCP connects arrive.
        let mut held_files = Vec::new();
        while let Ok(f) = fs::File::open("/dev/null") {
            held_files.push(f);
        }
        // Release 1 FD so a client socket can connect and queue on the proxy listener while
        // the proxy itself has 0 FDs left for accept+UDS connect (triggering EMFILE).
        let _ = held_files.pop();
        let pending_client = TcpStream::connect(("127.0.0.1", port)).ok();

        let cpu_before = self_cpu_ms();
        thread::sleep(Duration::from_millis(250));
        let cpu_delta = self_cpu_ms().saturating_sub(cpu_before);
        assert!(
            cpu_delta < 120,
            "proxy spun under EMFILE descriptor exhaustion (consumed {cpu_delta}ms CPU in 250ms)"
        );

        // Release held descriptors and verify the proxy recovers cleanly after EMFILE backoff.
        drop(pending_client);
        held_files.clear();
        let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client.write_all(b"ok-after-fd").unwrap();
        let mut reply = [0u8; 11];
        client.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"ok-after-fd");
        drop(client);

        stop_flag.store(true, Ordering::SeqCst);
        proxy_thread.join().unwrap().expect("proxy exits cleanly");
        backend_done.store(true, Ordering::Relaxed);
        backend.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_persists_restarted_state_and_propagates_interruption_during_reclaim() {
        let dir = short_temp_dir("hvm-rst-int");
        let control_sock = dir.join("control.sock");
        let state_path = dir.join("stack-state.json");
        let listener = UnixListener::bind(&control_sock).unwrap();

        let interrupted = Arc::new(AtomicBool::new(false));
        let interrupted_srv = Arc::clone(&interrupted);
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req = [0u8; 64];
            let _ = stream.read(&mut req);
            thread::sleep(Duration::from_millis(60));
            // Simulate SIGINT/SIGTERM arriving while synchronous reclaim is in flight.
            interrupted_srv.store(true, Ordering::SeqCst);
            let _ = stream.write_all(b"OK hinted 4096 bytes in 60 ms\n");
        });

        let mut state = StackState {
            schema_version: 1,
            name: "demo".to_owned(),
            worker_pid: 100,
            worker_start_token: 1,
            proxy_pid: None,
            proxy_start_token: None,
            boot_uuid: "00000000-0000-4000-a000-000000000001".to_owned(),
            incarnation_uuid: "00000000-0000-4000-a000-000000000002".to_owned(),
            started_unix_ms: 0,
            agent_sock: dir.join("agent.sock"),
            control_sock,
            libkrun_path: PathBuf::from("/usr/lib/libkrun.dylib"),
            admitted_manifest_sha256: None,
            host_boot_id: host_boot_id().unwrap(),
            service_order: vec!["db".to_owned()],
            services: vec![StackServiceState {
                id: "db".to_owned(),
                pid: 10,
                erofs_mount_us: 1,
                overlay_mount_us: 1,
                start_us: 1,
                health_checked: true,
                completed_init: false,
                stop_signal: None,
            }],
            forwards: Vec::new(),
            provisional: false,
        };
        let restarted = vec![StackServiceState {
            id: "db".to_owned(),
            pid: 99,
            erofs_mount_us: 2,
            overlay_mount_us: 2,
            start_us: 2,
            health_checked: true,
            completed_init: false,
            stop_signal: None,
        }];

        let err = finish_restart_persistence_and_reclaim(
            &mut state,
            &state_path,
            &restarted,
            true,
            Ok(()),
            Instant::now() + Duration::from_secs(2),
            &interrupted,
        )
        .expect_err("interruption during synchronous reclaim must be propagated");
        assert!(
            err.to_string()
                .contains("interrupted while reclaiming free guest pages after stack restart"),
            "unexpected error: {err}"
        );

        // Actual restarted state must already be persisted on disk despite the reclaim interrupt.
        let persisted: StackState =
            read_bounded_json_file(&state_path, MAX_PERSISTED_JSON_BYTES, "read state").unwrap();
        assert_eq!(persisted.services.len(), 1);
        assert_eq!(persisted.services[0].pid, 99);
        assert_eq!(persisted.service_order, vec!["db"]);

        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parallel_wave_readiness_and_reverse_wave_stops_preserve_order_and_partial_failure() {
        use std::sync::atomic::AtomicUsize;

        struct ParallelWaveContainers {
            in_flight_exec: AtomicUsize,
            max_concurrent_exec: AtomicUsize,
            in_flight_stop: AtomicUsize,
            max_concurrent_stop: AtomicUsize,
            fail_stop_id: Mutex<Option<String>>,
            started: Mutex<Vec<String>>,
            stopped: Mutex<Vec<String>>,
        }

        impl Default for ParallelWaveContainers {
            fn default() -> Self {
                Self {
                    in_flight_exec: AtomicUsize::new(0),
                    max_concurrent_exec: AtomicUsize::new(0),
                    in_flight_stop: AtomicUsize::new(0),
                    max_concurrent_stop: AtomicUsize::new(0),
                    fail_stop_id: Mutex::new(None),
                    started: Mutex::new(Vec::new()),
                    stopped: Mutex::new(Vec::new()),
                }
            }
        }

        impl ContainerOps for ParallelWaveContainers {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                self.started.lock().unwrap().push(input.id.clone());
                Ok(ContainerStartOutcome {
                    pid: 500 + self.started.lock().unwrap().len() as u32,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 100,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                let s = self.start_container(input)?;
                Ok(ContainerStartGenOutcome {
                    pid: s.pid,
                    generation: 1,
                    erofs_mount_us: s.erofs_mount_us,
                    overlay_mount_us: s.overlay_mount_us,
                    start_us: s.start_us,
                })
            }
            fn exec_container(
                &self,
                _input: &ContainerExecInput,
            ) -> io::Result<ContainerExecOutcome> {
                let cur = self.in_flight_exec.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_concurrent_exec.fetch_max(cur, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(60));
                self.in_flight_exec.fetch_sub(1, Ordering::SeqCst);
                Ok(ContainerExecOutcome {
                    exit_code: 0,
                    stdout: b"ok\n".to_vec(),
                    stderr: Vec::new(),
                    exec_us: 60_000,
                })
            }
            fn wait_container_ready(
                &self,
                input: &ContainerWaitReadyInput,
            ) -> io::Result<AgentContainerWaitReadyOutcome> {
                let outcome = self.exec_container(&ContainerExecInput {
                    id: input.id.clone(),
                    argv: input.argv.clone(),
                    env: input.env.clone(),
                    workdir: input.workdir.clone(),
                    timeout_ms: input.probe_timeout_ms,
                    max_output_bytes: 0,
                })?;
                Ok(AgentContainerWaitReadyOutcome {
                    ready: outcome.exit_code == 0,
                    container_exited: false,
                    exit_code: outcome.exit_code,
                    attempts: 1,
                    wait_us: outcome.exec_us,
                })
            }
            fn stop_container_keep_state(
                &self,
                id: &str,
                _grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                let cur = self.in_flight_stop.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_concurrent_stop.fetch_max(cur, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(60));
                self.in_flight_stop.fetch_sub(1, Ordering::SeqCst);
                if self.fail_stop_id.lock().unwrap().as_deref() == Some(id) {
                    return Err(io::Error::from(io::ErrorKind::WouldBlock));
                }
                self.stopped.lock().unwrap().push(id.to_owned());
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 60_000,
                })
            }
        }

        let dir = short_temp_dir("hvm-pwave");
        let sock = dir.join("agent.sock");
        let dir_srv = dir.clone();
        let containers = Arc::new(ParallelWaveContainers::default());
        let containers_srv = containers.clone();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000991".to_owned(),
                    "00000000-0000-4000-8000-000000000992".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_srv)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(containers_srv)
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(listener, agent);
        });

        // Wave 0 = [db, cache] (siblings with exec healthchecks), Wave 1 = [api] depending on both.
        let mut manifest = sample_manifest();
        manifest.name = "pwave".to_owned();
        manifest.shares.clear();
        manifest.services = vec![
            StackServiceSpec {
                id: "db".to_owned(),
                erofs_devices: vec!["/dev/vda".to_owned()],
                argv: vec!["/bin/db".to_owned()],
                env: Vec::new(),
                workdir: "/".to_owned(),
                memory_max_mib: None,
                depends_on: Vec::new(),
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: Some(vec!["/bin/true".to_owned()]),
                health_timing: None,
                wait_for_exit: false,
                stop_signal: None,
                stop_grace_ms: None,
                init: false,
                mounts: Vec::new(),
                user: None,
                hosts: Vec::new(),
            },
            StackServiceSpec {
                id: "cache".to_owned(),
                erofs_devices: vec!["/dev/vda".to_owned()],
                argv: vec!["/bin/cache".to_owned()],
                env: Vec::new(),
                workdir: "/".to_owned(),
                memory_max_mib: None,
                depends_on: Vec::new(),
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: Some(vec!["/bin/true".to_owned()]),
                health_timing: None,
                wait_for_exit: false,
                stop_signal: None,
                stop_grace_ms: None,
                init: false,
                mounts: Vec::new(),
                user: None,
                hosts: Vec::new(),
            },
            StackServiceSpec {
                id: "api".to_owned(),
                erofs_devices: vec!["/dev/vda".to_owned()],
                argv: vec!["/bin/api".to_owned()],
                env: Vec::new(),
                workdir: "/".to_owned(),
                memory_max_mib: None,
                depends_on: vec!["db".to_owned(), "cache".to_owned()],
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: None,
                health_timing: None,
                wait_for_exit: false,
                stop_signal: None,
                stop_grace_ms: None,
                init: false,
                mounts: Vec::new(),
                user: None,
                hosts: Vec::new(),
            },
        ];

        let stream = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(2)).unwrap();

        // 1. Bootstrap verifies Wave 0 siblings concurrently before Wave 1 starts.
        let boot = bootstrap_stack_session_until(
            &mut session,
            Some(&sock),
            &manifest,
            &[],
            Duration::from_secs(5),
            None,
        )
        .unwrap();
        assert_eq!(boot.service_order, vec!["db", "cache", "api"]);
        assert_eq!(
            containers.max_concurrent_exec.load(Ordering::SeqCst),
            2,
            "Wave 0 sibling readiness probes must run concurrently"
        );

        // 2. Restart stops Wave 1 (api) first, then Wave 0 siblings (cache + db) concurrently.
        let mut persisted_stopped = Vec::new();
        let mut restarted = Vec::new();
        restart_stack_session_until(
            &mut session,
            Some(&sock),
            &manifest,
            &[],
            None,
            Duration::from_secs(5),
            None,
            &mut |ids| {
                persisted_stopped = ids.to_vec();
                Ok(())
            },
            &mut restarted,
        )
        .unwrap();
        assert_eq!(persisted_stopped, vec!["api", "cache", "db"]);
        assert_eq!(
            containers.max_concurrent_stop.load(Ordering::SeqCst),
            2,
            "Wave 0 sibling stops must run concurrently"
        );
        assert_eq!(restarted.len(), 3);

        // 3. A dependency chain must use the primary session even with a peer path.
        // A missing path makes any extra handshake observable without timing assertions.
        let missing = dir.join("missing.sock");
        let mut chain = manifest.clone();
        chain.services[1].depends_on = vec!["db".to_owned()];
        containers.started.lock().unwrap().clear();
        containers.stopped.lock().unwrap().clear();
        let boot = bootstrap_stack_session_until(
            &mut session,
            Some(&missing),
            &chain,
            &[],
            Duration::from_secs(2),
            None,
        )
        .unwrap();
        assert_eq!(boot.service_order, ["db", "cache", "api"]);
        assert_eq!(*containers.started.lock().unwrap(), ["db", "cache", "api"]);
        containers.started.lock().unwrap().clear();
        persisted_stopped.clear();
        restarted.clear();
        restart_stack_session_until(
            &mut session,
            Some(&missing),
            &chain,
            &[],
            None,
            Duration::from_secs(2),
            None,
            &mut |ids| {
                persisted_stopped = ids.to_vec();
                Ok(())
            },
            &mut restarted,
        )
        .unwrap();
        assert_eq!(persisted_stopped, ["api", "cache", "db"]);
        assert_eq!(*containers.stopped.lock().unwrap(), persisted_stopped);
        assert_eq!(*containers.started.lock().unwrap(), ["db", "cache", "api"]);
        assert_eq!(restarted.len(), 3);

        // A failed stop records the confirmed prefix, with no restart or further stops.
        *containers.fail_stop_id.lock().unwrap() = Some("cache".to_owned());
        containers.started.lock().unwrap().clear();
        containers.stopped.lock().unwrap().clear();
        persisted_stopped.clear();
        restarted.clear();
        let err = restart_stack_session_until(
            &mut session,
            Some(&missing),
            &chain,
            &[],
            None,
            Duration::from_secs(2),
            None,
            &mut |ids| {
                persisted_stopped = ids.to_vec();
                Ok(())
            },
            &mut restarted,
        )
        .expect_err("a chain must stop at the first conflict");
        assert!(err.to_string().contains("cache"));
        assert_eq!(persisted_stopped, ["api"]);
        assert_eq!(*containers.stopped.lock().unwrap(), persisted_stopped);
        assert!(containers.started.lock().unwrap().is_empty());
        assert!(restarted.is_empty());

        // 4. Partial stop failure in a parallel wave still records every sibling that stopped.
        *containers.fail_stop_id.lock().unwrap() = Some("db".to_owned());
        let mut partial_stopped = Vec::new();
        let mut partial_restarted = Vec::new();
        let err = restart_stack_session_until(
            &mut session,
            Some(&sock),
            &manifest,
            &[],
            None,
            Duration::from_secs(5),
            None,
            &mut |ids| {
                partial_stopped = ids.to_vec();
                Ok(())
            },
            &mut partial_restarted,
        )
        .expect_err("conflict on db stop must fail closed");
        assert!(err.to_string().contains("db"));
        assert!(
            partial_stopped.contains(&"api".to_owned())
                && partial_stopped.contains(&"cache".to_owned())
                && !partial_stopped.contains(&"db".to_owned()),
            "partial stop must persist api and cache while omitting failed db, got: {partial_stopped:?}"
        );
        assert!(partial_restarted.is_empty());

        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dag_scheduler_starts_and_stops_dependents_without_wave_barriers() {
        use std::sync::atomic::AtomicUsize;

        // Observe calls in order. A slow sibling waits for a particular
        // independent call, so scheduler latency cannot decide the result.
        #[derive(Default)]
        struct Order {
            begins: HashMap<String, usize>,
            ends: HashMap<String, usize>,
        }

        #[derive(Default)]
        struct Phase {
            order: Mutex<Order>,
            changed: Condvar,
        }

        impl Phase {
            fn run(&self, id: &str, wait_for: Option<&str>) -> io::Result<()> {
                let mut order = self.order.lock().unwrap();
                let index = order.begins.len() + order.ends.len();
                assert!(order.begins.insert(id.to_owned(), index).is_none());
                self.changed.notify_all();
                if let Some(peer) = wait_for {
                    // A scheduler that waits for an entire wave will stall
                    // here. Fail within the session deadline in that case.
                    (order, _) = self
                        .changed
                        .wait_timeout_while(order, Duration::from_secs(3), |log| {
                            !log.begins.contains_key(peer)
                        })
                        .unwrap();
                    if !order.begins.contains_key(peer) {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("{id} was still waiting for {peer} to begin"),
                        ));
                    }
                }
                let index = order.begins.len() + order.ends.len();
                order.ends.insert(id.to_owned(), index);
                Ok(())
            }
        }

        #[derive(Default)]
        struct DagMock {
            start: Phase,
            stop: Phase,
            stop_signals: Mutex<Vec<(String, Option<ContainerStopSignal>)>>,
            active: AtomicUsize,
            peak_active: AtomicUsize,
        }

        impl DagMock {
            fn record_stop(
                &self,
                id: &str,
                signal: Option<ContainerStopSignal>,
            ) -> io::Result<ContainerStopOutcome> {
                self.stop_signals
                    .lock()
                    .unwrap()
                    .push((id.to_owned(), signal));
                self.stop.run(
                    id,
                    match id {
                        "web" => Some("worker"),
                        "worker" => Some("api"),
                        _ => None,
                    },
                )?;
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 50,
                })
            }
        }

        impl ContainerOps for DagMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                self.peak_active.fetch_max(active, Ordering::SeqCst);
                let result = self.start.run(
                    &input.id,
                    match input.id.as_str() {
                        "db" => Some("build-api"),
                        "build-api" => Some("migrate"),
                        "api" => Some("worker"),
                        "worker" => Some("web"),
                        _ => None,
                    },
                );
                self.active.fetch_sub(1, Ordering::SeqCst);
                result?;
                Ok(ContainerStartOutcome {
                    pid: 500,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 100,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                let out = self.start_container(input)?;
                Ok(ContainerStartGenOutcome {
                    pid: out.pid,
                    generation: 1,
                    erofs_mount_us: out.erofs_mount_us,
                    overlay_mount_us: out.overlay_mount_us,
                    start_us: out.start_us,
                })
            }
            fn stop_container_keep_state(
                &self,
                id: &str,
                _grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                self.record_stop(id, None)
            }
            fn stop_container_keep_state_with_signal(
                &self,
                id: &str,
                _grace_ms: u32,
                signal: ContainerStopSignal,
            ) -> io::Result<ContainerStopOutcome> {
                self.record_stop(id, Some(signal))
            }
        }

        let dir = short_temp_dir("hvm-dag-nobar");
        let sock = dir.join("agent.sock");
        let mock = Arc::new(DagMock::default());
        let mock_srv = Arc::clone(&mock);
        let dir_srv = dir.clone();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000991".to_owned(),
                    "00000000-0000-4000-8000-000000000992".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_srv)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(mock_srv)
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(listener, agent);
        });

        let mk_svc = |id: &str, deps: &[&str], stop_signal: Option<&str>| StackServiceSpec {
            init: false,
            mounts: Vec::new(),
            user: None,
            hosts: Vec::new(),
            id: id.to_owned(),
            erofs_devices: vec!["/dev/vda".to_owned()],
            argv: vec!["/bin/true".to_owned()],
            env: Vec::new(),
            workdir: "/".to_owned(),
            memory_max_mib: None,
            depends_on: deps.iter().map(|s| (*s).to_owned()).collect(),
            ports: Vec::new(),
            health_http_path: None,
            health_exec_argv: None,
            health_timing: None,
            wait_for_exit: false,
            stop_signal: stop_signal.map(ToOwned::to_owned),
            stop_grace_ms: None,
        };
        let mut manifest = sample_manifest();
        manifest.shares.clear();
        manifest.services = vec![
            mk_svc("db", &[], Some("SIGINT")),
            mk_svc("build-api", &[], None),
            mk_svc("migrate", &["db"], None),
            mk_svc("worker", &["db", "migrate"], None),
            mk_svc("api", &["db", "migrate", "build-api"], None),
            mk_svc("web", &["api"], None),
        ];

        let stream = connect_ready_agent(&sock, Duration::from_secs(5)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(5)).unwrap();

        let boot = bootstrap_stack_session_until(
            &mut session,
            Some(&sock),
            &manifest,
            &[],
            Duration::from_secs(5),
            None,
        )
        .unwrap();
        assert_eq!(boot.services.len(), 6);
        assert!(mock.peak_active.load(Ordering::SeqCst) >= 2);

        {
            // The restart below must observe a fresh set of starts.
            let Order {
                begins: sb,
                ends: se,
            } = std::mem::take(&mut *mock.start.order.lock().unwrap());
            // Event-driven DAG proof 1: `migrate` starts as soon as `db` finishes, BEFORE slow `build-api` finishes!
            assert!(
                sb["migrate"] < se["build-api"],
                "expected migrate ({:?}) to start before build-api finished ({:?})",
                sb["migrate"],
                se["build-api"]
            );
            // Event-driven DAG proof 2: `web` starts as soon as `api` finishes, BEFORE slow `worker` finishes!
            assert!(
                sb["web"] < se["worker"],
                "expected web ({:?}) to start before worker finished ({:?})",
                sb["web"],
                se["worker"]
            );
            // Dependency invariants: every parent finished before its child started.
            assert!(se["db"] < sb["migrate"]);
            assert!(se["db"] < sb["api"]);
            assert!(se["migrate"] < sb["api"]);
            assert!(se["build-api"] < sb["api"]);
            assert!(se["api"] < sb["web"]);
            assert!(se["migrate"] < sb["worker"]);
            assert!(sb["worker"] < sb["web"]);
        }

        // Now verify reverse-DAG keep-state stop: `api` starts stopping as soon as `web` stops,
        // BEFORE slow unrelated leaf `worker` finishes stopping; `db` waits for BOTH `api` and
        // `worker`, and receives its configured OCI `SIGINT`.
        let mut stopped = Vec::new();
        let mut restarted = Vec::new();
        restart_stack_session_until(
            &mut session,
            Some(&sock),
            &manifest,
            &[],
            None,
            Duration::from_secs(5),
            None,
            &mut |ids| {
                stopped.extend(ids.iter().cloned());
                Ok(())
            },
            &mut restarted,
        )
        .unwrap();
        assert_eq!(stopped.len(), 6);
        assert_eq!(restarted.len(), 6);
        assert!(
            mock.stop_signals
                .lock()
                .unwrap()
                .contains(&("db".to_owned(), Some(ContainerStopSignal::Int))),
            "parallel reverse-DAG stop must propagate configured OCI SIGINT to db"
        );
        {
            let Order {
                begins: stb,
                ends: ste,
            } = &*mock.stop.order.lock().unwrap();
            assert!(
                stb["api"] < ste["worker"],
                "expected api stop ({:?}) to begin before slow worker stop finished ({:?})",
                stb["api"],
                ste["worker"]
            );
            assert!(ste["web"] < stb["api"]);
            assert!(ste["api"] < stb["db"]);
            assert!(ste["worker"] < stb["db"]);
            assert!(ste["migrate"] < stb["db"]);
            assert!(ste["api"] < stb["build-api"]);
            assert!(ste["api"] < stb["migrate"]);
            assert!(ste["worker"] < stb["migrate"]);
        }

        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dag_scheduler_cancels_siblings_and_skips_dependents_on_failure() {
        struct FailFastDagMock {
            started: Mutex<Vec<String>>,
        }
        impl ContainerOps for FailFastDagMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                self.started.lock().unwrap().push(input.id.clone());
                if input.id == "db" {
                    return Err(io::Error::other("injected db startup failure"));
                }
                Ok(ContainerStartOutcome {
                    pid: 510,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 50,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                let s = self.start_container(input)?;
                Ok(ContainerStartGenOutcome {
                    pid: s.pid,
                    generation: 1,
                    erofs_mount_us: s.erofs_mount_us,
                    overlay_mount_us: s.overlay_mount_us,
                    start_us: s.start_us,
                })
            }
            fn wait_container(
                &self,
                _id: &str,
                _generation: u64,
                timeout_ms: u32,
            ) -> io::Result<AgentContainerWaitOutcome> {
                // Simulate a long-running init container that times out each wait slice.
                thread::sleep(Duration::from_millis(u64::from(timeout_ms).min(1_000)));
                Ok(AgentContainerWaitOutcome {
                    exited: false,
                    exit_code: 0,
                    wait_us: u64::from(timeout_ms) * 1_000,
                })
            }
            fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
                Ok(vec![ContainerSummary {
                    id: "slow-init".to_owned(),
                    pid: 510,
                    state: "running".to_owned(),
                    exit_code: 0,
                    memory_current_bytes: 0,
                }])
            }
        }

        let dir = short_temp_dir("hvm-dag-fail");
        let sock = dir.join("agent.sock");
        let mock = Arc::new(FailFastDagMock {
            started: Mutex::new(Vec::new()),
        });
        let mock_srv = Arc::clone(&mock);
        let dir_srv = dir.clone();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000993".to_owned(),
                    "00000000-0000-4000-8000-000000000994".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_srv)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(mock_srv)
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(listener, agent);
        });

        let mut manifest = sample_manifest();
        manifest.shares.clear();
        manifest.services = vec![
            StackServiceSpec {
                id: "db".to_owned(),
                erofs_devices: vec!["/dev/vda".to_owned()],
                argv: vec!["/bin/true".to_owned()],
                env: Vec::new(),
                workdir: "/".to_owned(),
                memory_max_mib: None,
                depends_on: Vec::new(),
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: None,
                health_timing: None,
                wait_for_exit: false,
                stop_signal: None,
                stop_grace_ms: None,
                init: false,
                mounts: Vec::new(),
                user: None,
                hosts: Vec::new(),
            },
            StackServiceSpec {
                id: "slow-init".to_owned(),
                erofs_devices: vec!["/dev/vda".to_owned()],
                argv: vec!["/bin/sleep".to_owned(), "60".to_owned()],
                env: Vec::new(),
                workdir: "/".to_owned(),
                memory_max_mib: None,
                depends_on: Vec::new(),
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: None,
                health_timing: None,
                wait_for_exit: true,
                stop_signal: None,
                stop_grace_ms: None,
                init: false,
                mounts: Vec::new(),
                user: None,
                hosts: Vec::new(),
            },
            StackServiceSpec {
                id: "web".to_owned(),
                erofs_devices: vec!["/dev/vda".to_owned()],
                argv: vec!["/bin/true".to_owned()],
                env: Vec::new(),
                workdir: "/".to_owned(),
                memory_max_mib: None,
                depends_on: vec!["db".to_owned(), "slow-init".to_owned()],
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: None,
                health_timing: None,
                wait_for_exit: false,
                stop_signal: None,
                stop_grace_ms: None,
                init: false,
                mounts: Vec::new(),
                user: None,
                hosts: Vec::new(),
            },
        ];

        let stream = connect_ready_agent(&sock, Duration::from_secs(5)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(5)).unwrap();
        let t0 = Instant::now();
        let err = bootstrap_stack_session_until(
            &mut session,
            Some(&sock),
            &manifest,
            &[],
            Duration::from_secs(6),
            None,
        )
        .expect_err("db startup failure must fail fast");
        assert!(
            t0.elapsed() < Duration::from_millis(2_500),
            "sibling wait_for_exit must cancel on next 1s wait slice instead of waiting out 6s timeout (took {:?})",
            t0.elapsed()
        );
        assert!(
            !err.to_string().contains("cancelled") && !err.to_string().contains("interrupted"),
            "root-cause db error must win over sibling cancel error, got: {err}"
        );
        assert!(
            !mock.started.lock().unwrap().iter().any(|id| id == "web"),
            "dependent web must never start after db failure"
        );

        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dag_scheduler_caps_concurrency_below_agent_peer_limit() {
        use std::sync::atomic::AtomicUsize;

        struct FanoutMock {
            active: AtomicUsize,
            peak: AtomicUsize,
        }
        impl ContainerOps for FanoutMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                _input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                let cur = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                self.peak.fetch_max(cur, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(35));
                self.active.fetch_sub(1, Ordering::SeqCst);
                Ok(ContainerStartOutcome {
                    pid: 520,
                    erofs_mount_us: 5,
                    overlay_mount_us: 5,
                    start_us: 35_000,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                let out = self.start_container(input)?;
                Ok(ContainerStartGenOutcome {
                    pid: out.pid,
                    generation: 1,
                    erofs_mount_us: out.erofs_mount_us,
                    overlay_mount_us: out.overlay_mount_us,
                    start_us: out.start_us,
                })
            }
        }

        let dir = short_temp_dir("hvm-dag-cap");
        let sock = dir.join("agent.sock");
        let mock = Arc::new(FanoutMock {
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        });
        let mock_srv = Arc::clone(&mock);
        let dir_srv = dir.clone();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000995".to_owned(),
                    "00000000-0000-4000-8000-000000000996".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_srv)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(mock_srv)
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(listener, agent);
        });

        let mut manifest = sample_manifest();
        manifest.shares.clear();
        manifest.services = (0..12)
            .map(|i| StackServiceSpec {
                id: format!("svc-{i}"),
                erofs_devices: vec!["/dev/vda".to_owned()],
                argv: vec!["/bin/true".to_owned()],
                env: Vec::new(),
                workdir: "/".to_owned(),
                memory_max_mib: None,
                depends_on: Vec::new(),
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: None,
                health_timing: None,
                wait_for_exit: false,
                stop_signal: None,
                stop_grace_ms: None,
                init: false,
                mounts: Vec::new(),
                user: None,
                hosts: Vec::new(),
            })
            .collect();

        let stream = connect_ready_agent(&sock, Duration::from_secs(5)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(5)).unwrap();
        let boot = bootstrap_stack_session_until(
            &mut session,
            Some(&sock),
            &manifest,
            &[],
            Duration::from_secs(5),
            None,
        )
        .unwrap();
        assert_eq!(boot.services.len(), 12);
        let peak = mock.peak.load(Ordering::SeqCst);
        assert!(
            (2..=MAX_DAG_CONCURRENCY).contains(&peak),
            "expected bounded parallelism in 2..={MAX_DAG_CONCURRENCY}, observed peak={peak}"
        );

        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    fn with_injected_dag_spawn_fail_at<R>(fail_at: usize, f: impl FnOnce() -> R) -> R {
        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                TEST_DAG_SPAWN_FAIL_AT.with(|c| c.set(None));
                TEST_DAG_SPAWN_COUNT.with(|c| c.set(0));
            }
        }
        TEST_DAG_SPAWN_COUNT.with(|c| c.set(0));
        TEST_DAG_SPAWN_FAIL_AT.with(|c| c.set(Some(fail_at)));
        let _guard = ResetGuard;
        f()
    }

    #[test]
    fn dag_start_handles_spawn_refusal_after_started_sibling_and_preserves_partial_success() {
        struct PartialStartMock {
            started: Mutex<Vec<String>>,
        }
        impl ContainerOps for PartialStartMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                thread::sleep(Duration::from_millis(25));
                self.started.lock().unwrap().push(input.id.clone());
                Ok(ContainerStartOutcome {
                    pid: 601,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 25_000,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                let out = self.start_container(input)?;
                Ok(ContainerStartGenOutcome {
                    pid: out.pid,
                    generation: 1,
                    erofs_mount_us: out.erofs_mount_us,
                    overlay_mount_us: out.overlay_mount_us,
                    start_us: out.start_us,
                })
            }
        }

        let dir = short_temp_dir("hvm-dag-spst");
        let sock = dir.join("agent.sock");
        let mock = Arc::new(PartialStartMock {
            started: Mutex::new(Vec::new()),
        });
        let mock_srv = Arc::clone(&mock);
        let dir_srv = dir.clone();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000001001".to_owned(),
                    "00000000-0000-4000-8000-000000001002".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_srv)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(mock_srv)
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(listener, agent);
        });

        let mk_svc = |id: &str, deps: &[&str]| StackServiceSpec {
            id: id.to_owned(),
            erofs_devices: vec!["/dev/vda".to_owned()],
            argv: vec!["/bin/true".to_owned()],
            env: Vec::new(),
            workdir: "/".to_owned(),
            memory_max_mib: None,
            depends_on: deps.iter().map(|s| (*s).to_owned()).collect(),
            ports: Vec::new(),
            health_http_path: None,
            health_exec_argv: None,
            health_timing: None,
            wait_for_exit: false,
            stop_signal: None,
            stop_grace_ms: None,
            init: false,
            mounts: Vec::new(),
            user: None,
            hosts: Vec::new(),
        };
        let mut manifest = sample_manifest();
        manifest.shares.clear();
        // `db` runs as worker 0 and completes cleanly before unlocking `api` (worker 1) and
        // `worker` (worker 2, where OS spawn refusal is deterministically injected).
        manifest.services = vec![
            mk_svc("db", &[]),
            mk_svc("api", &["db"]),
            mk_svc("worker", &["db"]),
            mk_svc("web", &["api", "worker"]),
        ];

        let stream = connect_ready_agent(&sock, Duration::from_secs(5)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(5)).unwrap();
        let mut started_out = Vec::new();
        let err = with_injected_dag_spawn_fail_at(2, || {
            run_dag_start(
                &mut session,
                Some(&DagPeers::new(&sock)),
                &manifest,
                &[0, 1, 2, 3],
                &[],
                false,
                "stack_up",
                "starting stack service container",
                Instant::now() + Duration::from_secs(5),
                None,
                &mut started_out,
            )
        })
        .expect_err("injected OS thread spawn refusal must return structured error");
        assert!(
            err.to_string().contains("injected OS thread spawn refusal"),
            "unexpected error: {err}"
        );
        // `db` completed BEFORE worker 2 failed spawn, so `started_out` MUST preserve `db`,
        // while `worker` and dependent `web` must never start.
        let started_ids: Vec<String> = mock.started.lock().unwrap().clone();
        assert!(
            started_ids.iter().any(|id| id == "db"),
            "db must have started before spawn refusal: {started_ids:?}"
        );
        assert!(
            !started_ids.iter().any(|id| id == "worker" || id == "web"),
            "worker/web must not start after spawn refusal: {started_ids:?}"
        );
        assert!(
            started_out.iter().any(|s| s.id == "db"),
            "started_out must preserve completed sibling db: {started_out:?}"
        );
        assert_eq!(
            started_out.iter().map(|s| s.id.clone()).collect::<Vec<_>>(),
            started_ids
        );

        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dag_stop_keep_state_and_down_handle_spawn_refusal_after_started_sibling() {
        struct PartialStopMock {
            keep_stopped: Mutex<Vec<String>>,
            down_stopped: Mutex<Vec<String>>,
        }
        impl ContainerOps for PartialStopMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn stop_container(&self, id: &str, grace_ms: u32) -> io::Result<ContainerStopOutcome> {
                assert_eq!(grace_ms, if id == "db" { 0 } else { 175 });
                thread::sleep(Duration::from_millis(15));
                self.down_stopped.lock().unwrap().push(id.to_owned());
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 15_000,
                })
            }
            fn stop_container_keep_state(
                &self,
                id: &str,
                grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                assert_eq!(grace_ms, if id == "db" { 0 } else { 175 });
                thread::sleep(Duration::from_millis(15));
                self.keep_stopped.lock().unwrap().push(id.to_owned());
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 15_000,
                })
            }
        }

        let dir = short_temp_dir("hvm-dag-spdn");
        let sock = dir.join("agent.sock");
        let mock = Arc::new(PartialStopMock {
            keep_stopped: Mutex::new(Vec::new()),
            down_stopped: Mutex::new(Vec::new()),
        });
        let mock_srv = Arc::clone(&mock);
        let dir_srv = dir.clone();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000001003".to_owned(),
                    "00000000-0000-4000-8000-000000001004".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_srv)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(mock_srv)
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(listener, agent);
        });

        let mk_svc = |id: &str, deps: &[&str]| StackServiceSpec {
            id: id.to_owned(),
            erofs_devices: vec!["/dev/vda".to_owned()],
            argv: vec!["/bin/true".to_owned()],
            env: Vec::new(),
            workdir: "/".to_owned(),
            memory_max_mib: None,
            depends_on: deps.iter().map(|s| (*s).to_owned()).collect(),
            ports: Vec::new(),
            health_http_path: None,
            health_exec_argv: None,
            health_timing: None,
            wait_for_exit: false,
            stop_signal: None,
            stop_grace_ms: Some(if id == "db" { 0 } else { 175 }),
            init: false,
            mounts: Vec::new(),
            user: None,
            hosts: Vec::new(),
        };
        let mut manifest = sample_manifest();
        manifest.shares.clear();
        // `web` stops first as worker 0 and unlocks `worker` (worker 1) and `api` (worker 2,
        // where OS spawn refusal is deterministically injected).
        manifest.services = vec![
            mk_svc("db", &[]),
            mk_svc("api", &["db"]),
            mk_svc("worker", &["db"]),
            mk_svc("web", &["api", "worker"]),
        ];

        let stream = connect_ready_agent(&sock, Duration::from_secs(5)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(5)).unwrap();

        // 1. Keep-state stop: `web` completes as worker 0, then worker 2 (`api`) fails spawn.
        let mut partial_stopped = Vec::new();
        let mut restarted = Vec::new();
        let err = with_injected_dag_spawn_fail_at(2, || {
            restart_stack_session_until(
                &mut session,
                Some(&sock),
                &manifest,
                &[],
                None,
                Duration::from_secs(5),
                None,
                &mut |ids| {
                    partial_stopped.extend(ids.iter().cloned());
                    Ok(())
                },
                &mut restarted,
            )
        })
        .expect_err("spawn refusal during keep-state stop must fail closed");
        assert!(
            err.to_string().contains("injected OS thread spawn refusal"),
            "unexpected error: {err}"
        );
        assert!(restarted.is_empty());
        let actual_keep = mock.keep_stopped.lock().unwrap().clone();
        assert!(
            actual_keep.iter().any(|id| id == "web"),
            "web must have stopped before spawn refusal: {actual_keep:?}"
        );
        assert!(
            !actual_keep.iter().any(|id| id == "worker" || id == "db"),
            "worker/db must not be stopped after spawn refusal: {actual_keep:?}"
        );
        assert!(
            partial_stopped.iter().any(|id| id == "web"),
            "partial_stopped must persist web: {partial_stopped:?}"
        );
        assert_eq!(partial_stopped.len(), actual_keep.len());

        // 2. Best-effort `run_dag_stop_down`: after `web` stops (worker 0) and worker 2 fails
        //    spawn, must drain worker 1 cleanly and finish stopping all remaining services on
        //    the primary `session`.
        let stop_signals = BTreeMap::new();
        let down_outcome = with_injected_dag_spawn_fail_at(2, || {
            run_dag_stop_down(
                &mut session,
                &sock,
                &manifest,
                &[0, 1, 2, 3],
                &stop_signals,
                Duration::from_secs(5),
                Duration::from_secs(5),
                DownPurpose::Recovery,
            )
        });
        assert_eq!(down_outcome.spawn_fallbacks, 1);
        assert!(!down_outcome.identity_mismatch);
        assert!(!down_outcome.timed_out);
        let down_stopped = down_outcome.containers_stopped;
        assert_eq!(down_stopped.len(), 4);
        assert!(down_outcome.kill_timeouts.is_empty());
        assert!(
            down_stopped.contains(&"web".to_owned())
                && down_stopped.contains(&"worker".to_owned())
                && down_stopped.contains(&"api".to_owned())
                && down_stopped.contains(&"db".to_owned()),
            "all 4 services must stop cleanly via primary session fallback: {down_stopped:?}"
        );

        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dag_worker_guard_delivers_unwind_completion_without_hanging() {
        let (tx, rx) = mpsc::channel::<(usize, Result<(), &'static str>)>();
        let started = Instant::now();
        thread::scope(|scope| {
            let tx_worker = tx.clone();
            let handle = thread::Builder::new()
                .name("dag-unwind-test".to_owned())
                .spawn_scoped(scope, move || {
                    let _guard = DagWorkerGuard::new(7, tx_worker, || Err("worker panicked"));
                    panic!("simulated worker panic before send");
                })
                .unwrap();
            // Original `tx` is STILL alive in coordinator scope (matching DAG loops), yet
            // `rx.recv_timeout` receives the structured unwind outcome promptly.
            let (pos, res) = rx
                .recv_timeout(Duration::from_secs(1))
                .expect("guard must deliver unwind outcome even while original tx lives");
            assert_eq!(pos, 7);
            assert_eq!(res, Err("worker panicked"));
            assert!(handle.join().is_err());
        });
        drop(tx);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn dag_reuses_only_recent_idle_peers_across_restart_phases() {
        let dir = short_temp_dir("hvm-dag-reuse");
        let mock = Arc::new(MockContainers::default());
        let agent = Agent::new(
            "00000000-0000-4000-8000-000000002101".to_owned(),
            "00000000-0000-4000-8000-000000002102".to_owned(),
            "6.18.60".to_owned(),
            Arc::new(FakeSystem::new(&dir)),
        )
        .with_bootstrap(Arc::new(MockBootstrap::default()))
        .with_containers(mock.clone())
        .with_port_forwards(Arc::new(MockPortForwards::default()));
        let mut manifest = sample_manifest();
        manifest.services[0].health_http_path = None;
        let mut cache = manifest.services[1].clone();
        cache.id = "cache".to_owned();
        manifest.services.push(cache);
        let targets = [1, 2, 0]; // db and cache are independent, api depends on db.
        let missing = dir.join("no-listener.sock");
        thread::scope(|scope| {
            let open = || {
                let (host, guest) = UnixStream::pair().unwrap();
                scope.spawn(|| hack_vm_agent::serve_connection(guest, &agent));
                Session::ready_owned(host, Duration::from_secs(5)).unwrap()
            };
            let mut primary = open();
            let peers = DagPeers::new(&missing);
            peers.recycle(Instant::now(), open());
            assert!(peers.take().is_none());

            // Only two real verified connections. Opening a third or using a
            // fresh pool after stop would try the missing listener.
            peers.recycle(Instant::now() + DAG_REUSE_WINDOW, open());
            peers.recycle(Instant::now() + DAG_REUSE_WINDOW, open());
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stopped = Vec::new();
            run_dag_stop_keep_state(
                &mut primary,
                Some(&peers),
                &manifest,
                &targets,
                deadline,
                None,
                &mut stopped,
            )
            .unwrap();
            assert_eq!(stopped, ["api", "cache", "db"]);
            let mut started = Vec::new();
            run_dag_start(
                &mut primary,
                Some(&peers),
                &manifest,
                &targets,
                &[],
                false,
                "stack_restart",
                "restarting stack service container",
                deadline,
                None,
                &mut started,
            )
            .unwrap();
            let ids: Vec<_> = started.iter().map(|s| s.id.as_str()).collect();
            assert_eq!(ids, ["db", "cache", "api"]);
            assert_eq!(mock.started_order.lock().unwrap().len(), 3);
            assert_eq!(mock.stopped_order.lock().unwrap().len(), 3);
            assert!(peers.take().is_some());
            assert!(peers.take().is_some());
            assert!(peers.take().is_none());
        });
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dag_scheduler_fails_closed_on_peer_boot_or_incarnation_mismatch() {
        struct CountingMock {
            starts: Mutex<Vec<String>>,
            stops: Mutex<Vec<String>>,
        }
        impl ContainerOps for CountingMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                self.starts.lock().unwrap().push(input.id.clone());
                Ok(ContainerStartOutcome {
                    pid: 700,
                    erofs_mount_us: 1,
                    overlay_mount_us: 1,
                    start_us: 1,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                let out = self.start_container(input)?;
                Ok(ContainerStartGenOutcome {
                    pid: out.pid,
                    generation: 1,
                    erofs_mount_us: out.erofs_mount_us,
                    overlay_mount_us: out.overlay_mount_us,
                    start_us: out.start_us,
                })
            }
            fn stop_container(&self, id: &str, _grace_ms: u32) -> io::Result<ContainerStopOutcome> {
                self.stops.lock().unwrap().push(id.to_owned());
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 1,
                })
            }
            fn stop_container_keep_state(
                &self,
                id: &str,
                grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                self.stop_container(id, grace_ms)
            }
        }

        let dir = short_temp_dir("hvm-dag-id");
        let sock_a = dir.join("agent-a.sock");
        let sock_b = dir.join("agent-b.sock");
        let mock_a = Arc::new(CountingMock {
            starts: Mutex::new(Vec::new()),
            stops: Mutex::new(Vec::new()),
        });
        let mock_b = Arc::new(CountingMock {
            starts: Mutex::new(Vec::new()),
            stops: Mutex::new(Vec::new()),
        });

        let dir_a = dir.clone();
        let mock_a_srv = Arc::clone(&mock_a);
        let listener_a = UnixListener::bind(&sock_a).unwrap();
        let server_a = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000002001".to_owned(),
                    "00000000-0000-4000-8000-000000002002".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_a)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(mock_a_srv)
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(listener_a, agent);
        });

        let dir_b = dir.clone();
        let mock_b_srv = Arc::clone(&mock_b);
        let listener_b = UnixListener::bind(&sock_b).unwrap();
        let server_b = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000003001".to_owned(),
                    "00000000-0000-4000-8000-000000003002".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_b)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(mock_b_srv)
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(listener_b, agent);
        });

        let mk_svc = |id: &str, deps: &[&str]| StackServiceSpec {
            id: id.to_owned(),
            erofs_devices: vec!["/dev/vda".to_owned()],
            argv: vec!["/bin/true".to_owned()],
            env: Vec::new(),
            workdir: "/".to_owned(),
            memory_max_mib: None,
            depends_on: deps.iter().map(|s| (*s).to_owned()).collect(),
            ports: Vec::new(),
            health_http_path: None,
            health_exec_argv: None,
            health_timing: None,
            wait_for_exit: false,
            stop_signal: None,
            stop_grace_ms: None,
            init: false,
            mounts: Vec::new(),
            user: None,
            hosts: Vec::new(),
        };
        let mut manifest = sample_manifest();
        manifest.shares.clear();
        // Keep an independent sibling. A strict chain reuses the primary session
        // and never opens a worker connection to the mismatched agent.
        manifest.services = vec![
            mk_svc("db", &[]),
            mk_svc("cache", &[]),
            mk_svc("web", &["db"]),
        ];

        // Primary session is bound to agent A, while parallel workers dial `sock_b` (agent B).
        let stream_a = connect_ready_agent(&sock_a, Duration::from_secs(5)).unwrap();
        let mut session_a = Session::ready(&stream_a, Duration::from_secs(5)).unwrap();

        let mut started_out = Vec::new();
        let err = run_dag_start(
            &mut session_a,
            Some(&DagPeers::new(&sock_b)),
            &manifest,
            &[0, 1, 2],
            &[],
            false,
            "stack_up",
            "starting stack service container",
            Instant::now() + Duration::from_secs(5),
            None,
            &mut started_out,
        )
        .expect_err("mismatched peer boot/incarnation must fail closed on start");
        assert!(
            err.to_string().contains("guest agent identity changed"),
            "unexpected error: {err}"
        );
        assert!(started_out.is_empty());
        assert!(mock_a.starts.lock().unwrap().is_empty());
        assert!(mock_b.starts.lock().unwrap().is_empty());

        let mut restart_stopped = Vec::new();
        let err = run_dag_stop_keep_state(
            &mut session_a,
            Some(&DagPeers::new(&sock_b)),
            &manifest,
            &[0, 1, 2],
            Instant::now() + Duration::from_secs(5),
            None,
            &mut restart_stopped,
        )
        .expect_err("mismatched peer boot/incarnation must fail closed on restart");
        assert!(
            err.to_string().contains("guest agent identity changed"),
            "unexpected error: {err}"
        );
        assert!(restart_stopped.is_empty());
        assert!(mock_a.stops.lock().unwrap().is_empty());
        assert!(mock_b.stops.lock().unwrap().is_empty());

        let stop_signals = BTreeMap::new();
        let down_outcome = run_dag_stop_down(
            &mut session_a,
            &sock_b,
            &manifest,
            &[0, 1, 2],
            &stop_signals,
            Duration::from_secs(5),
            Duration::from_secs(5),
            DownPurpose::Recovery,
        );
        assert!(down_outcome.identity_mismatch);
        assert!(down_outcome.containers_stopped.is_empty());
        assert!(down_outcome.kill_timeouts.is_empty());
        assert!(mock_a.stops.lock().unwrap().is_empty());
        assert!(mock_b.stops.lock().unwrap().is_empty());

        // Check identity again on checkout. A cached session from B must
        // never be used for A, even if new connections would reach A.
        let peers = DagPeers::new(&sock_a);
        for _ in 0..2 {
            let stream = connect_ready_agent(&sock_b, Duration::from_secs(5)).unwrap();
            let peer = Session::ready_owned(stream, Duration::from_secs(5)).unwrap();
            peers.recycle(Instant::now() + DAG_REUSE_WINDOW, peer);
        }
        let err = run_dag_stop_keep_state(
            &mut session_a,
            Some(&peers),
            &manifest,
            &[0, 1, 2],
            Instant::now() + Duration::from_secs(5),
            None,
            &mut restart_stopped,
        )
        .expect_err("reject a mismatched cached peer");
        assert!(err.to_string().contains("guest agent identity changed"));
        assert!(restart_stopped.is_empty());
        assert!(mock_a.stops.lock().unwrap().is_empty());
        assert!(mock_b.stops.lock().unwrap().is_empty());
        drop(peers);

        // Strict chain on `run_dag_stop_down` must reuse primary `session_a` without dialing `sock_b`.
        let chain_outcome = run_dag_stop_down(
            &mut session_a,
            &sock_b,
            &manifest,
            &[0, 2],
            &stop_signals,
            Duration::from_secs(5),
            Duration::from_secs(5),
            DownPurpose::Recovery,
        );
        assert!(!chain_outcome.identity_mismatch);
        assert_eq!(chain_outcome.containers_stopped, ["web", "db"]);
        assert_eq!(*mock_a.stops.lock().unwrap(), ["web", "db"]);
        assert!(mock_b.stops.lock().unwrap().is_empty());

        let _ = session_a.shutdown(false);
        drop(session_a);
        drop(stream_a);
        let stream_b = connect_ready_agent(&sock_b, Duration::from_secs(5)).unwrap();
        let mut session_b = Session::ready(&stream_b, Duration::from_secs(5)).unwrap();
        let _ = session_b.shutdown(false);
        drop(session_b);
        drop(stream_b);
        server_a.join().unwrap();
        server_b.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn down_routes_guest_reports_by_service_across_peers_and_primary() {
        use ContainerStopSignal::{Int, Quit, Term};

        #[derive(Default)]
        struct Stops(Mutex<Vec<(String, u32, ContainerStopSignal)>>);
        impl ContainerOps for Stops {
            fn run_container(&self, _: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                unreachable!()
            }
            fn stop_container_report(
                &self,
                id: &str,
                grace_ms: u32,
                signal: ContainerStopSignal,
            ) -> io::Result<(ContainerStopOutcome, Option<u64>)> {
                self.0
                    .lock()
                    .unwrap()
                    .push((id.to_owned(), grace_ms, signal));
                let wait = match id {
                    "api" => Some(137),
                    "worker" => Some(298),
                    "db" => None,
                    "early" => Some(1), // less than the requested grace, so discard only the wait
                    _ => return Err(io::Error::from(io::ErrorKind::NotFound)),
                };
                // A long cleanup alone must not imply the guest escalated.
                Ok((
                    ContainerStopOutcome {
                        exit_code: if wait.is_some() { 137 } else { 0 },
                        stop_us: 450_000,
                    },
                    wait,
                ))
            }
        }

        let dir = short_temp_dir("hvm-down-report");
        let sock = dir.join("agent.sock");
        let stops = Arc::new(Stops::default());
        let agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-8000-000000005011".into(),
                "00000000-0000-4000-8000-000000005012".into(),
                "6.18.60".into(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_containers(stops.clone()),
        );
        let listener = UnixListener::bind(&sock).unwrap();
        let peer = agent.clone();
        let server = thread::spawn(move || serve_listener(listener, peer).unwrap());
        let budget = Duration::from_secs(10);
        let stream = connect_ready_agent(&sock, budget).unwrap();
        let mut session = Session::ready(&stream, budget).unwrap();

        let mut manifest = sample_manifest();
        manifest.services[0].stop_grace_ms = Some(125);
        manifest.services[1].stop_grace_ms = Some(250);
        let mut worker = manifest.services[0].clone();
        worker.id = "worker".into();
        worker.ports.clear();
        worker.stop_grace_ms = Some(275);
        worker.stop_signal = Some("SIGQUIT".into());
        manifest.services.push(worker);
        let signals = BTreeMap::from([("api".to_owned(), Int)]);
        let mut run = |indices: &[usize]| {
            run_dag_stop_down(
                &mut session,
                &sock,
                &manifest,
                indices,
                &signals,
                budget,
                budget,
                DownPurpose::Project,
            )
        };
        let calls = || std::mem::take(&mut *stops.0.lock().unwrap());
        let api = ("api".to_owned(), 125, Int);
        let db = ("db".to_owned(), 250, Term);
        let api_wait = StackKillTimeout {
            service: "api".into(),
            wait_ms: 137,
        };

        // Both dependents use peer sessions. Completion order cannot swap the waits.
        assert!(!targets_form_chain(&manifest.services, &[1, 0, 2]));
        let parallel = run(&[1, 0, 2]);
        assert_eq!(parallel.spawn_fallbacks, 0);
        assert_eq!(parallel.containers_stopped, ["worker", "api", "db"]);
        assert_eq!(
            parallel.kill_timeouts,
            [
                StackKillTimeout {
                    service: "worker".into(),
                    wait_ms: 298
                },
                api_wait.clone(),
            ]
        );
        let mut observed = calls();
        assert_eq!(observed.pop(), Some(db.clone()));
        observed.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(observed, [api.clone(), ("worker".to_owned(), 275, Quit)]);

        // A strict chain stays on the primary. A later clean stop has no stale wait.
        assert!(targets_form_chain(&manifest.services, &[1, 0]));
        let chain = run(&[1, 0]);
        assert_eq!(chain.containers_stopped, ["api", "db"]);
        assert_eq!(
            chain.kill_timeouts.as_slice(),
            std::slice::from_ref(&api_wait)
        );
        assert_eq!(calls(), [api.clone(), db.clone()]);
        let clean = run(&[1]);
        assert_eq!(clean.containers_stopped, ["db"]);
        assert!(clean.kill_timeouts.is_empty());
        assert_eq!(calls(), [db]);

        // Incomplete manifest coverage selects the sequential fallback. A duplicate
        // record and a failed request must not result in a second attempt.
        let plan = DownStopPlan {
            order: vec![
                "gone".into(),
                "api".into(),
                "gone".into(),
                "early".into(),
                "api".into(),
            ],
            manifest: Some(manifest),
            signals,
        };
        assert!(plan.dag().is_none());
        let fallback = stop_services_for_down(&mut session, &plan, budget, DownPurpose::Project);
        assert_eq!(fallback.containers_stopped, ["api", "early"]);
        assert_eq!(fallback.kill_timeouts, [api_wait]);
        assert_eq!(
            calls(),
            [
                api,
                ("early".to_owned(), DEFAULT_CONTAINER_STOP_GRACE_MS, Term),
                ("gone".to_owned(), DEFAULT_CONTAINER_STOP_GRACE_MS, Term)
            ]
        );

        drop(session);
        drop(stream);
        agent.trigger_shutdown();
        server.join().unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn down_omits_invalid_waits_without_losing_confirmed_stops() {
        let mut down = DownOutcome::default();
        for (id, grace, wait) in [
            ("api", 100, Some(109)),
            ("db", 100, None),
            ("zero", 0, Some(1)),
            ("early", 100, Some(99)),
            ("overflow", 100, Some(u64::MAX)),
            ("bad name", 100, Some(100)),
        ] {
            down.record(
                id,
                StopReceipt::reported(wait, grace, Duration::from_secs(1)),
            );
        }
        assert_eq!(down.containers_stopped.len(), 6);
        assert_eq!(
            serde_json::to_value(&down.kill_timeouts).unwrap(),
            serde_json::json!([{"service":"api", "waitMs":109}])
        );
    }

    #[test]
    fn down_selects_one_rpc_before_dispatch_even_if_reply_fails() {
        use hack_vm_protocol::{MAX_FRAME, Request, Response, VERSION, read_frame, write_frame};
        let signal = CAP_CONTAINER | CAP_CONTAINER_STOP_SIGNAL;
        let report = signal | CAP_CONTAINER_STOP_REPORT;
        for (purpose, caps, expected) in [
            (DownPurpose::Project, report, report),
            (DownPurpose::Project, signal, signal),
            (
                DownPurpose::Project,
                CAP_CONTAINER | CAP_CONTAINER_STOP_REPORT,
                CAP_CONTAINER,
            ),
            (DownPurpose::Recovery, report, signal),
        ] {
            let (client, mut guest) = UnixStream::pair().unwrap();
            let limit = Duration::from_secs(2);
            guest.set_read_timeout(Some(limit)).unwrap();
            let peer = thread::spawn(move || {
                assert!(matches!(
                    read_frame::<Request>(&mut guest).unwrap().message,
                    Request::Hello { .. }
                ));
                let welcome = Response::Welcome {
                    version: VERSION,
                    max_frame: MAX_FRAME as u32,
                    capabilities: caps,
                    max_jobs: 16,
                    output_retention: 65_536,
                    boot: "00000000-0000-4000-8000-000000005001".to_owned(),
                    incarnation: "00000000-0000-4000-8000-000000005002".to_owned(),
                };
                write_frame(&mut guest, 0, true, &welcome).unwrap();
                let frame = read_frame::<Request>(&mut guest).unwrap();
                assert_eq!(frame.message.required_capability(), expected);
                write_frame(&mut guest, frame.channel, true, &Response::Invalid {}).unwrap();
                // A failed request is not permission to issue any other stop.
                assert_eq!(guest.read(&mut [0; 1]).unwrap(), 0);
            });
            let mut session = Session::negotiate(&client, limit).unwrap();
            assert!(
                purpose
                    .stop(&mut session, "api", ContainerStopSignal::Int, 125, limit)
                    .is_none()
            );
            drop(session);
            drop(client);
            peer.join().unwrap();
        }
    }

    #[test]
    fn stop_grace_reserves_time_for_escalation_and_reply() {
        for (requested, budget_ms, expected) in [
            (10_000, 5_000, 3_333),
            (10_000, 10_000, 8_000),
            (10_000, 12_000, 10_000),
            (3_000, 5_000, 3_000),
            (3_000, 900, 600),
            (0, 5_000, 0),
            (3_000, 1, 0),
            (3_000, 0, 0),
        ] {
            assert_eq!(
                bounded_stop_grace(requested, Duration::from_millis(budget_ms)),
                expected
            );
        }
    }

    #[test]
    fn dag_stop_down_uses_caller_total_timeout_beyond_single_rpc_cap_and_delivers_stop_signals() {
        const RPC: Duration = Duration::from_secs(1);
        const DELAY: Duration = Duration::from_millis(600);
        struct SlowStopMock {
            stops: Mutex<Vec<(String, Option<ContainerStopSignal>)>>,
        }
        impl SlowStopMock {
            fn record(
                &self,
                id: &str,
                grace_ms: u32,
                signal: Option<ContainerStopSignal>,
            ) -> io::Result<ContainerStopOutcome> {
                // A caller that silently uses the whole operation budget for
                // each RPC must also fail this test.
                assert_eq!(u128::from(grace_ms), if id == "db" { 275 } else { 666 });
                thread::sleep(DELAY);
                self.stops.lock().unwrap().push((id.to_owned(), signal));
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: DELAY.as_micros() as u64,
                })
            }
        }
        impl ContainerOps for SlowStopMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn stop_container(&self, id: &str, grace_ms: u32) -> io::Result<ContainerStopOutcome> {
                self.record(id, grace_ms, None)
            }
            fn stop_container_with_signal(
                &self,
                id: &str,
                grace_ms: u32,
                signal: ContainerStopSignal,
            ) -> io::Result<ContainerStopOutcome> {
                self.record(id, grace_ms, Some(signal))
            }
        }

        let dir = short_temp_dir("hvm-dag-down-t");
        let sock = dir.join("agent.sock");
        let mock = Arc::new(SlowStopMock {
            stops: Mutex::new(Vec::new()),
        });
        let mock_srv = Arc::clone(&mock);
        let dir_srv = dir.clone();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000004001".to_owned(),
                    "00000000-0000-4000-8000-000000004002".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_srv)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(mock_srv)
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(listener, agent);
        });

        let mk_svc = |id: &str, deps: &[&str], sig: Option<&str>| StackServiceSpec {
            id: id.to_owned(),
            erofs_devices: vec!["/dev/vda".to_owned()],
            argv: vec!["/bin/true".to_owned()],
            env: Vec::new(),
            workdir: "/".to_owned(),
            memory_max_mib: None,
            depends_on: deps.iter().map(|s| (*s).to_owned()).collect(),
            ports: Vec::new(),
            health_http_path: None,
            health_exec_argv: None,
            health_timing: None,
            wait_for_exit: false,
            stop_signal: sig.map(ToOwned::to_owned),
            stop_grace_ms: Some(if id == "db" { 275 } else { 3_500 }),
            init: false,
            mounts: Vec::new(),
            user: None,
            hosts: Vec::new(),
        };
        let mut manifest = sample_manifest();
        manifest.shares.clear();
        manifest.services = vec![
            mk_svc("db", &[], Some("SIGINT")),
            mk_svc("api", &["db"], None),
            mk_svc("web", &["api"], None),
        ];

        let stream = connect_ready_agent(&sock, Duration::from_secs(5)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(5)).unwrap();
        let mut stop_signals = BTreeMap::new();
        stop_signals.insert("db".to_owned(), ContainerStopSignal::Int);

        // Two stops still exceed one RPC budget. Leave 400 ms per call
        // for the test runner to schedule both sides of the real socket.
        let started = Instant::now();
        let outcome = run_dag_stop_down(
            &mut session,
            &sock,
            &manifest,
            &[0, 1, 2],
            &stop_signals,
            Duration::from_secs(5),
            RPC,
            DownPurpose::Recovery,
        );
        assert!(started.elapsed() > RPC);
        assert!(!outcome.timed_out);
        assert_eq!(outcome.containers_stopped, ["web", "api", "db"]);
        assert_eq!(
            *mock.stops.lock().unwrap(),
            vec![
                ("web".to_owned(), None),
                ("api".to_owned(), None),
                ("db".to_owned(), Some(ContainerStopSignal::Int)),
            ]
        );

        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn connect_ready_agent_bounds_saturated_backlog_and_honors_cancellation() {
        let dir = short_temp_dir("hvm-conn-bnd");
        let sock = dir.join("agent.sock");

        // 1. Pre-cancelled connect fails closed immediately.
        let cancelled = AtomicBool::new(true);
        let err = connect_ready_agent_until(
            &sock,
            Instant::now() + Duration::from_secs(5),
            Some(&cancelled),
        )
        .expect_err("pre-cancelled connect must fail immediately");
        assert!(err.to_string().contains("cancelled"), "got: {err}");

        // 2. Expired deadline fails immediately.
        let err = connect_ready_agent_until(&sock, Instant::now(), None)
            .expect_err("expired deadline must fail immediately");
        assert!(err.to_string().contains("timed out"), "got: {err}");

        // 3. Saturated AF_UNIX accept backlog on Linux never blocks indefinitely and honors
        //    both bounded deadline expiry and mid-connect cooperative cancellation.
        #[cfg(target_os = "linux")]
        {
            let listener = UnixListener::bind(&sock).unwrap();
            // SAFETY: `listener` owns a live AF_UNIX socket; backlog 0 admits one pending peer.
            assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
            let _queued = UnixStream::connect(&sock).unwrap();

            let t0 = Instant::now();
            let err = connect_ready_agent(&sock, Duration::from_millis(80))
                .expect_err("saturated backlog must time out instead of blocking");
            assert!(
                t0.elapsed() < Duration::from_millis(500),
                "connect_ready_agent blocked past deadline: {:?} ({err})",
                t0.elapsed()
            );

            let cancel = Arc::new(AtomicBool::new(false));
            let cancel_setter = Arc::clone(&cancel);
            let trigger = thread::spawn(move || {
                thread::sleep(Duration::from_millis(50));
                cancel_setter.store(true, Ordering::SeqCst);
            });
            let t1 = Instant::now();
            let err = connect_ready_agent_until(
                &sock,
                Instant::now() + Duration::from_secs(5),
                Some(&cancel),
            )
            .expect_err("cooperative cancellation must abort saturated connect");
            trigger.join().unwrap();
            assert!(
                t1.elapsed() < Duration::from_millis(500),
                "cancelled connect blocked too long: {:?} ({err})",
                t1.elapsed()
            );
            assert!(err.to_string().contains("cancelled"), "got: {err}");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dag_stop_down_keeps_primary_session_alive_past_agent_idle_deadline() {
        use hack_vm_protocol::{
            ALL_CAPABILITIES, Frame, MAX_FRAME, Request, Response, VERSION, read_frame, write_frame,
        };
        use std::sync::atomic::AtomicUsize;

        struct SlowDownMock;
        impl ContainerOps for SlowDownMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn stop_container(
                &self,
                _id: &str,
                _grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                thread::sleep(Duration::from_millis(260));
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 260_000,
                })
            }
        }

        /// Serve one primary session enforcing a short per-frame idle deadline (mirroring
        /// `hack-vm-agent/src/lib.rs`'s 10s idle read deadline without sleeping 10s in tests).
        fn serve_idle_bounded_primary(
            stream: UnixStream,
            agent: Arc<Agent>,
            idle_deadline: Duration,
            facts_seen: Arc<AtomicUsize>,
        ) {
            let _ = stream.set_read_timeout(Some(idle_deadline));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            let mut r = stream.try_clone().unwrap();
            let mut w = stream;
            let Ok(Frame {
                channel: 0,
                end: true,
                message: Request::Hello { .. },
            }) = read_frame::<Request>(&mut r)
            else {
                return;
            };
            let welcome = Response::Welcome {
                version: VERSION,
                max_frame: MAX_FRAME as u32,
                capabilities: ALL_CAPABILITIES,
                max_jobs: 16,
                output_retention: 65_536,
                boot: "00000000-0000-4000-8000-000000005001".to_owned(),
                incarnation: "00000000-0000-4000-8000-000000005002".to_owned(),
            };
            if write_frame(&mut w, 0, true, &welcome).is_err() {
                return;
            }
            while let Ok(Frame {
                channel,
                end: true,
                message,
            }) = read_frame::<Request>(&mut r)
            {
                if matches!(message, Request::Facts {}) {
                    facts_seen.fetch_add(1, Ordering::SeqCst);
                }
                let reply = agent.dispatch(message);
                let shutting_down = matches!(reply, Response::ShuttingDown {});
                if write_frame(&mut w, channel, true, &reply).is_err() || shutting_down {
                    return;
                }
            }
        }

        let dir = short_temp_dir("hvm-dag-idle");
        let sock = dir.join("agent.sock");
        let agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-8000-000000005001".to_owned(),
                "00000000-0000-4000-8000-000000005002".to_owned(),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_bootstrap(Arc::new(MockBootstrap::default()))
            .with_containers(Arc::new(SlowDownMock))
            .with_port_forwards(Arc::new(MockPortForwards::default())),
        );
        let listener = UnixListener::bind(&sock).unwrap();
        let peer_agent = Arc::clone(&agent);
        let peer_server = thread::spawn(move || {
            let _ = serve_listener(listener, peer_agent);
        });

        let mk_svc = |id: &str, deps: &[&str]| StackServiceSpec {
            id: id.to_owned(),
            erofs_devices: vec!["/dev/vda".to_owned()],
            argv: vec!["/bin/true".to_owned()],
            env: Vec::new(),
            workdir: "/".to_owned(),
            memory_max_mib: None,
            depends_on: deps.iter().map(|s| (*s).to_owned()).collect(),
            ports: Vec::new(),
            health_http_path: None,
            health_exec_argv: None,
            health_timing: None,
            wait_for_exit: false,
            stop_signal: None,
            stop_grace_ms: None,
            init: false,
            mounts: Vec::new(),
            user: None,
            hosts: Vec::new(),
        };
        let mut manifest = sample_manifest();
        manifest.shares.clear();
        // Parallel DAG (`web -> db` plus independent `cache`) taking ~520ms (> 200ms idle cap).
        manifest.services = vec![
            mk_svc("db", &[]),
            mk_svc("cache", &[]),
            mk_svc("web", &["db"]),
        ];
        let stop_signals = BTreeMap::new();

        // 1. With keepalive (50ms) < primary idle deadline (200ms), primary session stays alive
        //    across the ~520ms parallel teardown and completes `tcp_forward_stop` + `shutdown`.
        let (p_host, p_guest) = UnixStream::pair().unwrap();
        let facts_seen = Arc::new(AtomicUsize::new(0));
        let facts_srv = Arc::clone(&facts_seen);
        let primary_agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-8000-000000005001".to_owned(),
                "00000000-0000-4000-8000-000000005002".to_owned(),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_bootstrap(Arc::new(MockBootstrap::default()))
            .with_containers(Arc::new(SlowDownMock))
            .with_port_forwards(Arc::new(MockPortForwards::default())),
        );
        let primary_srv = thread::spawn(move || {
            serve_idle_bounded_primary(
                p_guest,
                primary_agent,
                Duration::from_millis(200),
                facts_srv,
            );
        });
        let mut primary = Session::ready(&p_host, Duration::from_secs(2)).unwrap();
        let outcome = run_dag_stop_down_with_keepalive(
            &mut primary,
            &sock,
            &manifest,
            &[0, 1, 2],
            &stop_signals,
            Duration::from_secs(5),
            Duration::from_secs(2),
            Duration::from_millis(50),
            DownPurpose::Recovery,
        );
        assert_eq!(outcome.containers_stopped.len(), 3);
        assert!(!outcome.timed_out);
        assert!(
            facts_seen.load(Ordering::SeqCst) >= 3,
            "expected keepalive Facts frames during parallel teardown, got {}",
            facts_seen.load(Ordering::SeqCst)
        );
        primary.set_timeout(Duration::from_secs(2));
        primary
            .tcp_forward_stop(6000)
            .expect("primary session must remain alive for forward teardown");
        primary
            .shutdown(true)
            .expect("primary session must remain alive for graceful guest shutdown");
        drop(primary);
        drop(p_host);
        primary_srv.join().unwrap();

        // 2. Control: disabling keepalive (>520ms) causes the 200ms idle deadline to drop the
        //    primary session before follow-up shutdown runs.
        let (c_host, c_guest) = UnixStream::pair().unwrap();
        let ctrl_facts = Arc::new(AtomicUsize::new(0));
        let ctrl_facts_srv = Arc::clone(&ctrl_facts);
        let ctrl_agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-8000-000000005001".to_owned(),
                "00000000-0000-4000-8000-000000005002".to_owned(),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_bootstrap(Arc::new(MockBootstrap::default()))
            .with_containers(Arc::new(SlowDownMock))
            .with_port_forwards(Arc::new(MockPortForwards::default())),
        );
        let ctrl_srv = thread::spawn(move || {
            serve_idle_bounded_primary(
                c_guest,
                ctrl_agent,
                Duration::from_millis(200),
                ctrl_facts_srv,
            );
        });
        let mut ctrl_primary = Session::ready(&c_host, Duration::from_secs(2)).unwrap();
        let ctrl_outcome = run_dag_stop_down_with_keepalive(
            &mut ctrl_primary,
            &sock,
            &manifest,
            &[0, 1, 2],
            &stop_signals,
            Duration::from_secs(5),
            Duration::from_secs(2),
            Duration::from_secs(60),
            DownPurpose::Recovery,
        );
        assert_eq!(ctrl_outcome.containers_stopped.len(), 3);
        ctrl_primary.set_timeout(Duration::from_secs(2));
        assert!(
            ctrl_primary.shutdown(true).is_err(),
            "control without keepalive must lose the idle-timed-out primary session"
        );
        drop(ctrl_primary);
        drop(c_host);
        ctrl_srv.join().unwrap();

        // 3. Low remaining budget (< MIN_KEEPALIVE_BUDGET) skips keepalive `Facts` so a tiny
        //    deadline cannot retire the primary session, and `recover_down_session_if_needed`
        //    recovers a retired session only when `(boot, incarnation)` matches.
        let (low_host, low_guest) = UnixStream::pair().unwrap();
        let low_facts = Arc::new(AtomicUsize::new(0));
        let low_facts_srv = Arc::clone(&low_facts);
        let low_agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-8000-000000005001".to_owned(),
                "00000000-0000-4000-8000-000000005002".to_owned(),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_bootstrap(Arc::new(MockBootstrap::default()))
            .with_containers(Arc::new(SlowDownMock))
            .with_port_forwards(Arc::new(MockPortForwards::default())),
        );
        let low_srv = thread::spawn(move || {
            serve_idle_bounded_primary(low_guest, low_agent, Duration::from_secs(2), low_facts_srv);
        });
        let mut low_primary = Session::ready_owned(low_host, Duration::from_secs(2)).unwrap();
        let facts_before = low_facts.load(Ordering::SeqCst);
        let _ = run_dag_stop_down_with_keepalive(
            &mut low_primary,
            &sock,
            &manifest,
            &[0, 1, 2],
            &stop_signals,
            Duration::from_millis(120),
            Duration::from_secs(2),
            Duration::from_millis(20),
            DownPurpose::Recovery,
        );
        assert_eq!(
            low_facts.load(Ordering::SeqCst),
            facts_before,
            "keepalive must be skipped when remaining budget is below MIN_KEEPALIVE_BUDGET"
        );
        assert!(
            low_primary.is_idle(),
            "skipping low-budget keepalive must leave primary session idle and usable"
        );
        drop(low_primary);
        low_srv.join().unwrap();

        // Force a retired/closed primary session (after idle drop on `ctrl_primary`), then verify
        // identity-checked recovery succeeds against matching `sock` and fails closed against a
        // foreign `(boot, incarnation)` agent.
        let (r_host, r_guest) = UnixStream::pair().unwrap();
        let r_facts = Arc::new(AtomicUsize::new(0));
        let r_agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-8000-000000005001".to_owned(),
                "00000000-0000-4000-8000-000000005002".to_owned(),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_bootstrap(Arc::new(MockBootstrap::default()))
            .with_containers(Arc::new(SlowDownMock))
            .with_port_forwards(Arc::new(MockPortForwards::default())),
        );
        let r_srv = thread::spawn(move || {
            serve_idle_bounded_primary(r_guest, r_agent, Duration::from_millis(80), r_facts);
        });
        let mut retired = Session::ready_owned(r_host, Duration::from_secs(2)).unwrap();
        r_srv.join().unwrap();
        assert!(
            !retired.is_idle(),
            "closed primary session must not be idle"
        );

        let foreign_sock = dir.join("foreign.sock");
        let foreign_listener = UnixListener::bind(&foreign_sock).unwrap();
        let dir_foreign = dir.clone();
        let foreign_srv = thread::spawn(move || {
            let foreign_agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000009991".to_owned(),
                    "00000000-0000-4000-8000-000000009992".to_owned(),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&dir_foreign)),
                )
                .with_bootstrap(Arc::new(MockBootstrap::default()))
                .with_containers(Arc::new(SlowDownMock))
                .with_port_forwards(Arc::new(MockPortForwards::default())),
            );
            let _ = serve_listener(foreign_listener, foreign_agent);
        });
        assert!(
            recover_down_session_if_needed(&mut retired, &foreign_sock, Duration::from_secs(2))
                .is_err(),
            "recovery must refuse a foreign (boot, incarnation) agent"
        );
        assert!(
            recover_down_session_if_needed(&mut retired, &sock, Duration::from_secs(2)).unwrap(),
            "recovery must reconnect against matching (boot, incarnation) agent"
        );
        retired
            .tcp_forward_stop(6000)
            .expect("recovered session must execute forward teardown");
        retired
            .shutdown(true)
            .expect("recovered session must execute graceful shutdown");
        drop(retired);
        peer_server.join().unwrap();

        let f_stream = connect_ready_agent(&foreign_sock, Duration::from_secs(2)).unwrap();
        let mut f_sess = Session::ready(&f_stream, Duration::from_secs(2)).unwrap();
        let _ = f_sess.shutdown(false);
        drop(f_sess);
        drop(f_stream);
        foreign_srv.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stack_service_init_dispatches_container_start_init_and_fails_closed_on_legacy_agent() {
        use std::sync::Mutex;

        #[derive(Default)]
        struct InitCaptureMock {
            started: Mutex<Vec<(String, bool)>>,
            stopped: Mutex<Vec<String>>,
        }
        impl ContainerOps for InitCaptureMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                let mut g = self.started.lock().unwrap();
                g.push((input.id.clone(), input.init));
                Ok(ContainerStartOutcome {
                    pid: 100 + g.len() as u32,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                let mut g = self.started.lock().unwrap();
                g.push((input.id.clone(), input.init));
                Ok(ContainerStartGenOutcome {
                    pid: 200 + g.len() as u32,
                    generation: g.len() as u64,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn stop_container_keep_state(
                &self,
                id: &str,
                _grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                self.stopped.lock().unwrap().push(id.to_owned());
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 10,
                })
            }
        }

        let dir = short_temp_dir("hvm-init");
        let manifest = StackManifest {
            name: "init-demo".to_owned(),
            internet: false,
            cpus: 2,
            memory_mib: 512,
            rootfs: Some(dir.join("rootfs")),
            agent: None,
            owner_token: None,
            disks: Vec::new(),
            shares: Vec::new(),
            services: vec![
                StackServiceSpec {
                    id: "db".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["postgres".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: None,
                    depends_on: Vec::new(),
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
                StackServiceSpec {
                    id: "web".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["/usr/local/bin/bun".to_owned(), "server.ts".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: None,
                    depends_on: vec!["db".to_owned()],
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: true,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
            ],
        };

        // 1. JSON serialization omits `init` when false and preserves `init: true`.
        let json = serde_json::to_value(&manifest).unwrap();
        assert!(json["services"][0].get("init").is_none());
        assert_eq!(json["services"][1]["init"], serde_json::json!(true));
        let roundtrip: StackManifest = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, manifest);

        // 2. Agent with CAP_CONTAINER_INIT dispatches init=true for `web` and init=false for `db`
        //    on both bootstrap and restart.
        let mock = Arc::new(InitCaptureMock::default());
        let sock = dir.join("agent.sock");
        let agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-8000-000000008101".to_owned(),
                "00000000-0000-4000-8000-000000008102".to_owned(),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_containers(mock.clone()),
        );
        let listener = UnixListener::bind(&sock).unwrap();
        let server_agent = Arc::clone(&agent);
        let server = thread::spawn(move || {
            let _ = serve_listener(listener, server_agent);
        });
        let stream = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(2)).unwrap();

        let boot = bootstrap_stack_session(&mut session, &manifest, &[], Duration::from_secs(5))
            .expect("bootstrap with init:true succeeds");
        assert_eq!(boot.services.len(), 2);
        assert_eq!(
            *mock.started.lock().unwrap(),
            vec![("db".to_owned(), false), ("web".to_owned(), true)]
        );

        let mut restarted = Vec::new();
        restart_stack_session_until(
            &mut session,
            None,
            &manifest,
            &[],
            Some("web"),
            Duration::from_secs(5),
            None,
            &mut |_| Ok(()),
            &mut restarted,
        )
        .expect("restart of init:true service succeeds");
        assert_eq!(
            *mock.started.lock().unwrap(),
            vec![
                ("db".to_owned(), false),
                ("web".to_owned(), true),
                ("web".to_owned(), true),
            ]
        );
        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        server.join().unwrap();

        // 3. Legacy agent without CAP_CONTAINER_INIT fails closed with ZERO RPCs on bootstrap and
        //    on restart targeting `web`, while restarting `init: false` sibling `db` still succeeds.
        let legacy_caps = hack_vm_protocol::ALL_CAPABILITIES & !CAP_CONTAINER_INIT;
        let legacy_mock = Arc::new(InitCaptureMock::default());
        let legacy_sock = dir.join("legacy.sock");
        let legacy_agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-8000-000000008103".to_owned(),
                "00000000-0000-4000-8000-000000008104".to_owned(),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_containers(legacy_mock.clone()),
        );
        let legacy_listener = UnixListener::bind(&legacy_sock).unwrap();
        let l_agent_srv = Arc::clone(&legacy_agent);
        let l_server = thread::spawn(move || {
            let _ = serve_listener(legacy_listener, l_agent_srv);
        });
        let legacy_stream = connect_ready_agent(&legacy_sock, Duration::from_secs(2)).unwrap();
        let mut legacy_session = Session::offer(
            &legacy_stream,
            Duration::from_secs(2),
            (1, hack_vm_protocol::VERSION),
            legacy_caps,
        )
        .unwrap();
        assert!(!legacy_session.has_capability(CAP_CONTAINER_INIT));

        let err =
            bootstrap_stack_session(&mut legacy_session, &manifest, &[], Duration::from_secs(5))
                .expect_err("bootstrap must fail closed when agent lacks CAP_CONTAINER_INIT");
        assert!(matches!(err, VmmError::MissingCapability { .. }));
        assert!(legacy_mock.started.lock().unwrap().is_empty());

        let mut stopped_cb = Vec::new();
        let mut restarted = Vec::new();
        let err = restart_stack_session_until(
            &mut legacy_session,
            None,
            &manifest,
            &[],
            None,
            Duration::from_secs(5),
            None,
            &mut |ids| {
                stopped_cb.extend_from_slice(ids);
                Ok(())
            },
            &mut restarted,
        )
        .expect_err("full restart must fail closed before stopping any container");
        assert!(matches!(err, VmmError::MissingCapability { .. }));
        assert!(legacy_mock.stopped.lock().unwrap().is_empty());
        assert!(stopped_cb.is_empty());

        // Restarting only `db` (init: false) on the legacy agent still succeeds.
        restart_stack_session_until(
            &mut legacy_session,
            None,
            &manifest,
            &[],
            Some("db"),
            Duration::from_secs(5),
            None,
            &mut |_| Ok(()),
            &mut restarted,
        )
        .expect("restarting non-init service on legacy agent must succeed");
        assert_eq!(*legacy_mock.stopped.lock().unwrap(), vec!["db".to_owned()]);
        assert_eq!(
            *legacy_mock.started.lock().unwrap(),
            vec![("db".to_owned(), false)]
        );

        let _ = legacy_session.shutdown(false);
        drop(legacy_session);
        drop(legacy_stream);
        l_server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stack_service_mounts_validate_dispatch_and_fail_closed_on_legacy_agent() {
        use hack_vm_agent::container::ContainerBindMountInput;
        use std::sync::Mutex;

        #[derive(Default)]
        struct MountCaptureMock {
            started: Mutex<Vec<(String, bool, Vec<ContainerBindMountInput>)>>,
            stopped: Mutex<Vec<String>>,
        }
        impl ContainerOps for MountCaptureMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                let mut g = self.started.lock().unwrap();
                g.push((input.id.clone(), input.init, input.mounts.clone()));
                Ok(ContainerStartOutcome {
                    pid: 100 + g.len() as u32,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                let mut g = self.started.lock().unwrap();
                g.push((input.id.clone(), input.init, input.mounts.clone()));
                Ok(ContainerStartGenOutcome {
                    pid: 200 + g.len() as u32,
                    generation: g.len() as u64,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn stop_container_keep_state(
                &self,
                id: &str,
                _grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                self.stopped.lock().unwrap().push(id.to_owned());
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 10,
                })
            }
        }

        let dir = short_temp_dir("hvm-mnt");
        let app_host = dir.join("app-src");
        let data_host = dir.join("pg-data");
        fs::create_dir_all(&app_host).unwrap();
        fs::create_dir_all(&data_host).unwrap();
        let make_manifest = |mounts: Vec<StackServiceMount>| StackManifest {
            name: "mount-demo".to_owned(),
            internet: false,
            cpus: 2,
            memory_mib: 512,
            rootfs: Some(dir.join("rootfs")),
            agent: None,
            owner_token: None,
            disks: Vec::new(),
            shares: vec![
                StackShareSpec {
                    tag: "app".to_owned(),
                    host_path: app_host.clone(),
                    guest_path: "/mnt/shares/app".to_owned(),
                    readonly: true,
                    hot_reload_root: None,
                },
                StackShareSpec {
                    tag: "data".to_owned(),
                    host_path: data_host.clone(),
                    guest_path: "/mnt/shares/data".to_owned(),
                    readonly: false,
                    hot_reload_root: None,
                },
            ],
            services: vec![
                StackServiceSpec {
                    id: "cache".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["redis-server".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: None,
                    depends_on: Vec::new(),
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
                StackServiceSpec {
                    id: "web".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["/usr/local/bin/bun".to_owned(), "server.ts".to_owned()],
                    env: Vec::new(),
                    workdir: "/app".to_owned(),
                    memory_max_mib: None,
                    depends_on: vec!["cache".to_owned()],
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: true,
                    mounts,
                    user: None,
                    hosts: Vec::new(),
                },
            ],
        };

        // 1. Validation rejects undeclared share, RW mount on RO share, reserved targets, duplicates.
        let bad_cases = vec![
            vec![StackServiceMount {
                source: "/etc".into(),
                target: "/host-etc".into(),
                readonly: true,
            }],
            vec![StackServiceMount {
                source: "/mnt/shares/app".into(),
                target: "/app".into(),
                readonly: false,
            }],
            vec![StackServiceMount {
                source: "/mnt/shares/app".into(),
                target: "/proc/override".into(),
                readonly: true,
            }],
            vec![
                StackServiceMount {
                    source: "/mnt/shares/app".into(),
                    target: "/app".into(),
                    readonly: true,
                },
                StackServiceMount {
                    source: "/mnt/shares/data".into(),
                    target: "/app".into(),
                    readonly: false,
                },
            ],
        ];
        for bad in bad_cases {
            assert!(
                make_manifest(bad).validate(&dir).is_err(),
                "invalid mount configuration must fail StackManifest::validate"
            );
        }

        let valid_manifest = make_manifest(vec![
            StackServiceMount {
                source: "/mnt/shares/app".into(),
                target: "/app".into(),
                readonly: true,
            },
            StackServiceMount {
                source: "/mnt/shares/data/uploads".into(),
                target: "/var/uploads".into(),
                readonly: false,
            },
        ]);
        valid_manifest
            .validate(&dir)
            .expect("valid manifest with mounts must validate");

        // 2. Full capability agent mounts shares and dispatches ContainerStartWithMounts on bootstrap & restart.
        let mock = Arc::new(MountCaptureMock::default());
        let sock = dir.join("agent.sock");
        let agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-8000-000000008201".to_owned(),
                "00000000-0000-4000-8000-000000008202".to_owned(),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_bootstrap(Arc::new(MockBootstrap::default()))
            .with_containers(mock.clone()),
        );
        let listener = UnixListener::bind(&sock).unwrap();
        let server_agent = Arc::clone(&agent);
        let server = thread::spawn(move || {
            let _ = serve_listener(listener, server_agent);
        });
        let stream = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(2)).unwrap();

        let boot =
            bootstrap_stack_session(&mut session, &valid_manifest, &[], Duration::from_secs(5))
                .expect("bootstrap with mounts succeeds");
        assert_eq!(boot.shares_mounted, 2);
        assert_eq!(boot.services.len(), 2);

        let mut restarted = Vec::new();
        restart_stack_session_until(
            &mut session,
            None,
            &valid_manifest,
            &[],
            Some("web"),
            Duration::from_secs(5),
            None,
            &mut |_| Ok(()),
            &mut restarted,
        )
        .expect("restart with mounts succeeds");
        {
            let seen = mock.started.lock().unwrap();
            assert_eq!(seen.len(), 3);
            assert_eq!(seen[0].0, "cache");
            assert!(seen[0].2.is_empty());
            assert_eq!(seen[1].0, "web");
            assert!(seen[1].1);
            assert_eq!(seen[1].2.len(), 2);
            assert_eq!(seen[1].2[0].allowed_root, PathBuf::from("/mnt/shares/app"));
            assert_eq!(seen[1].2[1].allowed_root, PathBuf::from("/mnt/shares/data"));
            assert_eq!(seen[2], seen[1]);
        }
        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        server.join().unwrap();

        // 3. Legacy agent without CAP_CONTAINER_MOUNTS fails closed with ZERO RPCs on bootstrap
        //    and full restart, while restarting mount-free sibling `cache` still succeeds.
        let legacy_caps = hack_vm_protocol::ALL_CAPABILITIES & !CAP_CONTAINER_MOUNTS;
        let legacy_mock = Arc::new(MountCaptureMock::default());
        let legacy_sock = dir.join("legacy.sock");
        let legacy_agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-8000-000000008203".to_owned(),
                "00000000-0000-4000-8000-000000008204".to_owned(),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_bootstrap(Arc::new(MockBootstrap::default()))
            .with_containers(legacy_mock.clone()),
        );
        let legacy_listener = UnixListener::bind(&legacy_sock).unwrap();
        let l_agent_srv = Arc::clone(&legacy_agent);
        let l_server = thread::spawn(move || {
            let _ = serve_listener(legacy_listener, l_agent_srv);
        });
        let legacy_stream = connect_ready_agent(&legacy_sock, Duration::from_secs(2)).unwrap();
        let mut legacy_session = Session::offer(
            &legacy_stream,
            Duration::from_secs(2),
            (1, hack_vm_protocol::VERSION),
            legacy_caps,
        )
        .unwrap();
        assert!(!legacy_session.has_capability(CAP_CONTAINER_MOUNTS));

        let err = bootstrap_stack_session(
            &mut legacy_session,
            &valid_manifest,
            &[],
            Duration::from_secs(5),
        )
        .expect_err("bootstrap must fail closed without CAP_CONTAINER_MOUNTS");
        assert!(matches!(err, VmmError::MissingCapability { .. }));
        assert!(legacy_mock.started.lock().unwrap().is_empty());

        let mut stopped_cb = Vec::new();
        let mut restarted = Vec::new();
        let err = restart_stack_session_until(
            &mut legacy_session,
            None,
            &valid_manifest,
            &[],
            None,
            Duration::from_secs(5),
            None,
            &mut |ids| {
                stopped_cb.extend_from_slice(ids);
                Ok(())
            },
            &mut restarted,
        )
        .expect_err("restart must fail closed before stopping any container");
        assert!(matches!(err, VmmError::MissingCapability { .. }));
        assert!(legacy_mock.stopped.lock().unwrap().is_empty());
        assert!(stopped_cb.is_empty());

        restart_stack_session_until(
            &mut legacy_session,
            None,
            &valid_manifest,
            &[],
            Some("cache"),
            Duration::from_secs(5),
            None,
            &mut |_| Ok(()),
            &mut restarted,
        )
        .expect("restarting mount-free service on legacy agent succeeds");
        assert_eq!(
            *legacy_mock.stopped.lock().unwrap(),
            vec!["cache".to_owned()]
        );

        let _ = legacy_session.shutdown(false);
        drop(legacy_session);
        drop(legacy_stream);
        l_server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stack_service_user_hosts_and_logs_validate_dispatch_and_fail_closed() {
        use hack_vm_agent::container::ContainerLogsOutcome;
        use std::os::unix::net::UnixListener;

        type RecordedStart = (String, Option<String>, Vec<String>);

        #[derive(Default)]
        struct ConfigAndLogsMock {
            started: Mutex<Vec<RecordedStart>>,
            stopped: Mutex<Vec<String>>,
            exec_workdirs: Mutex<Vec<String>>,
        }
        impl ContainerOps for ConfigAndLogsMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn exec_container(
                &self,
                input: &ContainerExecInput,
            ) -> io::Result<ContainerExecOutcome> {
                self.exec_workdirs
                    .lock()
                    .unwrap()
                    .push(input.workdir.clone());
                Ok(ContainerExecOutcome {
                    exit_code: 0,
                    stdout: input.workdir.as_bytes().to_vec(),
                    stderr: Vec::new(),
                    exec_us: 10,
                })
            }
            fn start_container(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                self.started.lock().unwrap().push((
                    input.id.clone(),
                    input.user.clone(),
                    input.hosts.clone(),
                ));
                Ok(ContainerStartOutcome {
                    pid: 901,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                let mut started = self.started.lock().unwrap();
                started.push((input.id.clone(), input.user.clone(), input.hosts.clone()));
                Ok(ContainerStartGenOutcome {
                    pid: 901 + started.len() as u32,
                    generation: started.len() as u64,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 20,
                })
            }
            fn stop_container_keep_state(
                &self,
                id: &str,
                _grace_ms: u32,
            ) -> io::Result<ContainerStopOutcome> {
                self.stopped.lock().unwrap().push(id.to_owned());
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 5,
                })
            }
            fn logs_container(
                &self,
                id: &str,
                _tail_lines: u32,
                _max_bytes: u32,
            ) -> io::Result<ContainerLogsOutcome> {
                match id {
                    "db" => Ok(ContainerLogsOutcome {
                        stdout: b"database system is ready\n".to_vec(),
                        stderr: Vec::new(),
                        stdout_truncated: false,
                        stderr_truncated: false,
                        stdout_dropped_bytes: 0,
                        stderr_dropped_bytes: 0,
                    }),
                    "migrate" => Ok(ContainerLogsOutcome {
                        stdout: b"applied 2 migrations\n".to_vec(),
                        stderr: b"warn: slow query\n".to_vec(),
                        stdout_truncated: true,
                        stderr_truncated: false,
                        stdout_dropped_bytes: 128,
                        stderr_dropped_bytes: 0,
                    }),
                    _ => Err(io::Error::from(io::ErrorKind::NotFound)),
                }
            }
        }

        let dir = short_temp_dir("hvm-cfg-logs");
        let state_dir = dir.join("state");
        fs::create_dir_all(&state_dir).unwrap();

        let make_manifest = |user: Option<&str>, hosts: Vec<String>| StackManifest {
            name: "cfg-stack".to_owned(),
            internet: false,
            cpus: 2,
            memory_mib: 512,
            rootfs: Some(dir.clone()),
            agent: None,
            owner_token: None,
            disks: vec![StackDiskSpec {
                id: "disk0".to_owned(),
                path: dir.join("img.erofs"),
                format: DiskFormat::Raw,
                read_only: true,
            }],
            shares: Vec::new(),
            services: vec![
                StackServiceSpec {
                    id: "db".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["postgres".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: None,
                    depends_on: Vec::new(),
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: Some("SIGINT".to_owned()),
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: user.map(ToOwned::to_owned),
                    hosts,
                },
                StackServiceSpec {
                    id: "migrate".to_owned(),
                    erofs_devices: vec!["/dev/vda".to_owned()],
                    argv: vec!["/bin/true".to_owned()],
                    env: Vec::new(),
                    workdir: "/".to_owned(),
                    memory_max_mib: None,
                    depends_on: vec!["db".to_owned()],
                    ports: Vec::new(),
                    health_http_path: None,
                    health_exec_argv: None,
                    health_timing: None,
                    wait_for_exit: false,
                    stop_signal: None,
                    stop_grace_ms: None,
                    init: false,
                    mounts: Vec::new(),
                    user: None,
                    hosts: Vec::new(),
                },
            ],
        };

        // 1. Validation rejects root users, u32::MAX sentinel, invalid user specs, invalid/duplicate hosts,
        //    and /etc bind mounts that would shadow synthesized /etc/hosts.
        for bad_user in [
            "",
            "0",
            "0:70",
            "70:0",
            "4294967295",
            "4294967295:70",
            "70:4294967295",
            "root",
            "postgres:root",
            "bad user",
        ] {
            assert!(
                make_manifest(Some(bad_user), Vec::new())
                    .validate(&state_dir)
                    .is_err(),
                "user '{bad_user}' must be rejected"
            );
        }
        // Explicit host aliases conflicting with `/etc` bind mounts are rejected during manifest
        // validation, while manifests without explicit aliases validate cleanly so legacy agents
        // without `CAP_CONTAINER_CONFIG` remain compatible.
        let mut etc_explicit_shadow = make_manifest(None, vec!["db.internal".to_owned()]);
        etc_explicit_shadow.shares.push(StackShareSpec {
            tag: "etcshare".to_owned(),
            host_path: dir.clone(),
            guest_path: "/mnt/shares/etc".to_owned(),
            readonly: true,
            hot_reload_root: None,
        });
        etc_explicit_shadow.services[0]
            .mounts
            .push(StackServiceMount {
                source: "/mnt/shares/etc".to_owned(),
                target: "/etc".to_owned(),
                readonly: true,
            });
        assert!(
            etc_explicit_shadow.validate(&state_dir).is_err(),
            "/etc bind mount shadowing explicit /etc/hosts aliases must be rejected in validate"
        );

        let mut etc_auto_shadow = make_manifest(None, Vec::new());
        etc_auto_shadow.shares.push(StackShareSpec {
            tag: "etcshare".to_owned(),
            host_path: dir.clone(),
            guest_path: "/mnt/shares/etc".to_owned(),
            readonly: true,
            hot_reload_root: None,
        });
        etc_auto_shadow.services[0].mounts.push(StackServiceMount {
            source: "/mnt/shares/etc".to_owned(),
            target: "/etc".to_owned(),
            readonly: true,
        });
        etc_auto_shadow
            .validate(&state_dir)
            .expect("/etc bind mount without explicit aliases must validate for legacy agents");
        assert!(
            make_manifest(Some("postgres"), vec!["bad host".into()])
                .validate(&state_dir)
                .is_err()
        );
        assert!(
            make_manifest(Some("postgres"), vec!["Alias".into(), "alias".into()])
                .validate(&state_dir)
                .is_err()
        );

        let valid_manifest = make_manifest(Some("postgres"), vec!["database.internal".into()]);
        valid_manifest
            .validate(&state_dir)
            .expect("non-root user + extra host must validate");

        // 2. Full capability agent receives automatic sibling hosts + explicit user & hosts.
        let mock = Arc::new(ConfigAndLogsMock::default());
        let sock = state_dir.join("agent.sock");
        let agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-8000-000000008301".to_owned(),
                "00000000-0000-4000-8000-000000008302".to_owned(),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_bootstrap(Arc::new(MockBootstrap::default()))
            .with_containers(mock.clone()),
        );
        let listener = UnixListener::bind(&sock).unwrap();
        let agent_srv = Arc::clone(&agent);
        let server = thread::spawn(move || {
            let _ = serve_listener(listener, agent_srv);
        });
        let stream = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(2)).unwrap();
        let boot =
            bootstrap_stack_session(&mut session, &valid_manifest, &[], Duration::from_secs(5))
                .expect("bootstrap with user+hosts succeeds");
        assert_eq!(boot.service_order, vec!["db", "migrate"]);
        {
            let seen = mock.started.lock().unwrap();
            assert_eq!(seen.len(), 2);
            assert_eq!(seen[0].0, "db");
            assert_eq!(seen[0].1.as_deref(), Some("postgres"));
            assert_eq!(
                seen[0].2,
                vec![
                    "db".to_owned(),
                    "migrate".to_owned(),
                    "database.internal".to_owned()
                ]
            );
            assert_eq!(seen[1].0, "migrate");
            assert_eq!(seen[1].1, None);
            assert_eq!(seen[1].2, vec!["db".to_owned(), "migrate".to_owned()]);
        }

        // 3. `stack_logs` fetches both running `db` and exited `migrate` services cleanly.
        let live_state = StackState {
            schema_version: 1,
            name: valid_manifest.name.clone(),
            worker_pid: std::process::id(),
            worker_start_token: process_start_token(std::process::id()).unwrap_or(0),
            proxy_pid: None,
            proxy_start_token: None,
            boot_uuid: session.boot.clone(),
            incarnation_uuid: session.incarnation.clone(),
            started_unix_ms: now_unix_ms(),
            agent_sock: sock.clone(),
            control_sock: state_dir.join("control.sock"),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            admitted_manifest_sha256: None,
            host_boot_id: host_boot_id().unwrap(),
            provisional: false,
            service_order: vec!["db".to_owned(), "migrate".to_owned()],
            services: boot.services,
            forwards: Vec::new(),
        };
        write_atomic_json_file(&state_dir.join("stack-state.json"), &live_state, 0o600).unwrap();

        let all_logs = stack_logs(&StackLogsOptions {
            state_dir: state_dir.clone(),
            service: None,
            tail_lines: 50,
            max_bytes: 4096,
            timeout_ms: 5_000,
        })
        .expect("stack_logs all services succeeds");
        assert_eq!(all_logs.name, "cfg-stack");
        assert_eq!(all_logs.services.len(), 2);
        assert_eq!(all_logs.services[0].service, "db");
        assert_eq!(all_logs.services[0].stdout, "database system is ready\n");
        assert_eq!(all_logs.services[1].service, "migrate");
        assert_eq!(all_logs.services[1].stdout, "applied 2 migrations\n");
        assert_eq!(all_logs.services[1].stderr, "warn: slow query\n");
        assert!(all_logs.services[1].stdout_truncated);
        assert_eq!(all_logs.services[1].stdout_dropped_bytes, 128);

        let missing_err = stack_logs(&StackLogsOptions {
            state_dir: state_dir.clone(),
            service: Some("unknown".to_owned()),
            tail_lines: 10,
            max_bytes: 1024,
            timeout_ms: 5_000,
        })
        .expect_err("explicit missing service must return an error");
        assert!(missing_err.to_string().contains("not present"));

        // `stack_exec` with empty workdir sends "" to inherit the container's configured workdir
        // on CAP_CONTAINER_CONFIG agents, while explicit "/" still overrides.
        let exec_inherit = stack_exec(&StackExecOptions {
            state_dir: state_dir.clone(),
            service: "db".to_owned(),
            argv: vec!["pwd".to_owned()],
            env: Vec::new(),
            workdir: String::new(),
            timeout_ms: 5_000,
            max_output_bytes: 4096,
        })
        .expect("stack_exec with inherited workdir succeeds");
        assert_eq!(exec_inherit.stdout, "");
        let exec_explicit = stack_exec(&StackExecOptions {
            state_dir: state_dir.clone(),
            service: "db".to_owned(),
            argv: vec!["pwd".to_owned()],
            env: Vec::new(),
            workdir: "/".to_owned(),
            timeout_ms: 5_000,
            max_output_bytes: 4096,
        })
        .expect("stack_exec with explicit workdir succeeds");
        assert_eq!(exec_explicit.stdout, "/");
        assert_eq!(
            *mock.exec_workdirs.lock().unwrap(),
            vec![String::new(), "/".to_owned()]
        );

        // 4. Legacy agent without CAP_CONTAINER_CONFIG fails closed with ZERO RPCs on bootstrap
        //    and full restart, while restarting config-free sibling `migrate` still succeeds.
        let legacy_caps = hack_vm_protocol::ALL_CAPABILITIES & !CAP_CONTAINER_CONFIG;
        let legacy_mock = Arc::new(ConfigAndLogsMock::default());
        let legacy_sock = dir.join("legacy.sock");
        let legacy_agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-8000-000000008303".to_owned(),
                "00000000-0000-4000-8000-000000008304".to_owned(),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_bootstrap(Arc::new(MockBootstrap::default()))
            .with_containers(legacy_mock.clone()),
        );
        let legacy_listener = UnixListener::bind(&legacy_sock).unwrap();
        let l_agent_srv = Arc::clone(&legacy_agent);
        let l_server = thread::spawn(move || {
            let _ = serve_listener(legacy_listener, l_agent_srv);
        });
        let legacy_stream = connect_ready_agent(&legacy_sock, Duration::from_secs(2)).unwrap();
        let mut legacy_session = Session::offer(
            &legacy_stream,
            Duration::from_secs(2),
            (1, hack_vm_protocol::VERSION),
            legacy_caps,
        )
        .unwrap();
        assert!(!legacy_session.has_capability(CAP_CONTAINER_CONFIG));

        let err = bootstrap_stack_session(
            &mut legacy_session,
            &valid_manifest,
            &[],
            Duration::from_secs(5),
        )
        .expect_err("bootstrap must fail closed without CAP_CONTAINER_CONFIG");
        assert!(matches!(err, VmmError::MissingCapability { .. }));
        assert!(legacy_mock.started.lock().unwrap().is_empty());

        let mut restarted = Vec::new();
        let err = restart_stack_session_until(
            &mut legacy_session,
            None,
            &valid_manifest,
            &[],
            None,
            Duration::from_secs(5),
            None,
            &mut |_| Ok(()),
            &mut restarted,
        )
        .expect_err("restart must fail closed before stopping containers");
        assert!(matches!(err, VmmError::MissingCapability { .. }));
        assert!(legacy_mock.stopped.lock().unwrap().is_empty());

        restart_stack_session_until(
            &mut legacy_session,
            None,
            &valid_manifest,
            &[],
            Some("migrate"),
            Duration::from_secs(5),
            None,
            &mut |_| Ok(()),
            &mut restarted,
        )
        .expect("restarting config-free service on legacy agent succeeds");
        assert_eq!(
            *legacy_mock.stopped.lock().unwrap(),
            vec!["migrate".to_owned()]
        );

        // 5. `/etc` bind mounts without explicit aliases succeed on legacy agents (no `/etc/hosts`
        //    synthesis), while failing closed after negotiating `CAP_CONTAINER_CONFIG` before
        //    starting or stopping any container.
        let before_config_starts = mock.started.lock().unwrap().len();
        let before_config_stops = mock.stopped.lock().unwrap().len();
        let err =
            bootstrap_stack_session(&mut session, &etc_auto_shadow, &[], Duration::from_secs(5))
                .expect_err(
                    "CAP_CONTAINER_CONFIG bootstrap must reject /etc mount with automatic hosts",
                );
        assert!(matches!(err, VmmError::InvalidInput { .. }));
        assert_eq!(mock.started.lock().unwrap().len(), before_config_starts);

        let mut restarted_etc = Vec::new();
        let err = restart_stack_session_until(
            &mut session,
            None,
            &etc_auto_shadow,
            &[],
            Some("db"),
            Duration::from_secs(5),
            None,
            &mut |_| Ok(()),
            &mut restarted_etc,
        )
        .expect_err("CAP_CONTAINER_CONFIG restart must reject /etc mount before stopping");
        assert!(matches!(err, VmmError::InvalidInput { .. }));
        assert_eq!(mock.stopped.lock().unwrap().len(), before_config_stops);

        let legacy_etc_boot = bootstrap_stack_session(
            &mut legacy_session,
            &etc_auto_shadow,
            &[],
            Duration::from_secs(5),
        )
        .expect("legacy agent without CAP_CONTAINER_CONFIG must still allow /etc bind mounts");
        assert_eq!(legacy_etc_boot.service_order, vec!["db", "migrate"]);
        assert_eq!(legacy_mock.started.lock().unwrap().len(), 3);

        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        server.join().unwrap();
        let _ = legacy_session.shutdown(false);
        drop(legacy_session);
        drop(legacy_stream);
        l_server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stack_health_timing_honors_7_5s_probe_with_13s_timeout_1s_interval_and_1_retry() {
        use hack_vm_agent::{
            Agent,
            container::{
                ContainerExecInput, ContainerExecOutcome, ContainerHealthProbeInput,
                ContainerHealthProbeOutcome as AgentProbeOutcome, ContainerOps, ContainerRunInput,
                ContainerRunOutcome, ContainerStartGenOutcome, ContainerStartInput,
                ContainerStartOutcome, ContainerStopOutcome,
                ContainerWaitOutcome as AgentWaitOutcome, ContainerWaitReadyInput,
                ContainerWaitReadyOutcome as AgentWaitReadyOutcome,
            },
            serve_listener,
        };
        use hack_vm_protocol::ContainerSummary;
        use std::os::unix::net::UnixListener;
        use std::sync::{Arc, Mutex};
        use std::thread;

        #[derive(Default)]
        struct SlowProbeMock {
            probe_calls: Mutex<Vec<(u64, u32)>>,
            exec_calls: Mutex<usize>,
            wait_ready_calls: Mutex<usize>,
            started_at: Mutex<Option<Instant>>,
            first_probe_delay: Mutex<Option<Duration>>,
        }

        impl ContainerOps for SlowProbeMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                _input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                Ok(ContainerStartOutcome {
                    pid: 801,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 10,
                })
            }
            fn start_container_gen(
                &self,
                _input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                *self.started_at.lock().unwrap() = Some(Instant::now());
                Ok(ContainerStartGenOutcome {
                    pid: 801,
                    generation: 1,
                    erofs_mount_us: 10,
                    overlay_mount_us: 10,
                    start_us: 10,
                })
            }
            fn exec_container(
                &self,
                _input: &ContainerExecInput,
            ) -> io::Result<ContainerExecOutcome> {
                *self.exec_calls.lock().unwrap() += 1;
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "timed probes must use generation-bound ContainerHealthProbe, not ContainerExec",
                ))
            }
            fn health_probe_container(
                &self,
                input: &ContainerHealthProbeInput,
            ) -> io::Result<AgentProbeOutcome> {
                if let Some(started) = *self.started_at.lock().unwrap() {
                    let mut first = self.first_probe_delay.lock().unwrap();
                    if first.is_none() {
                        *first = Some(started.elapsed());
                    }
                }
                self.probe_calls
                    .lock()
                    .unwrap()
                    .push((input.generation, input.timeout_ms));
                assert_eq!(input.generation, 1);
                assert_eq!(input.timeout_ms, 13_000);
                // Real 7.5 s probe must complete inside the 13 s timeout without being cut off
                // at the legacy 2 s probe cap.
                thread::sleep(Duration::from_millis(7_500));
                Ok(AgentProbeOutcome {
                    exit_code: 0,
                    timed_out: false,
                    container_exited: false,
                    exec_us: 7_500_000,
                })
            }
            fn wait_container(
                &self,
                _id: &str,
                generation: u64,
                timeout_ms: u32,
            ) -> io::Result<AgentWaitOutcome> {
                assert_eq!(generation, 1);
                thread::sleep(Duration::from_millis(u64::from(timeout_ms)));
                Ok(AgentWaitOutcome {
                    exited: false,
                    exit_code: 0,
                    wait_us: u64::from(timeout_ms) * 1000,
                })
            }
            fn wait_container_ready(
                &self,
                _input: &ContainerWaitReadyInput,
            ) -> io::Result<AgentWaitReadyOutcome> {
                *self.wait_ready_calls.lock().unwrap() += 1;
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "custom health_timing must not truncate probe to 2s ContainerWaitReady",
                ))
            }
            fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
                Ok(vec![ContainerSummary {
                    id: "slow-svc".to_owned(),
                    pid: 801,
                    state: "running".to_owned(),
                    exit_code: 0,
                    memory_current_bytes: 0,
                }])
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
        }

        let dir = short_temp_dir("hv-ht75");
        let sock = dir.join("agent.sock");
        let mock = Arc::new(SlowProbeMock::default());
        let agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-8000-000000008401".to_owned(),
                "00000000-0000-4000-8000-000000008402".to_owned(),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_containers(mock.clone()),
        );
        let listener = UnixListener::bind(&sock).unwrap();
        let server_agent = Arc::clone(&agent);
        let server = thread::spawn(move || {
            let _ = serve_listener(listener, server_agent);
        });
        let stream = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(2)).unwrap();

        let manifest = StackManifest {
            name: "slow-health".to_owned(),
            internet: false,
            cpus: 2,
            memory_mib: 512,
            rootfs: Some(dir.clone()),
            agent: None,
            owner_token: None,
            disks: Vec::new(),
            shares: Vec::new(),
            services: vec![StackServiceSpec {
                id: "slow-svc".to_owned(),
                erofs_devices: vec!["/dev/vda".to_owned()],
                argv: vec!["/bin/svc".to_owned()],
                env: Vec::new(),
                workdir: "/".to_owned(),
                memory_max_mib: None,
                depends_on: Vec::new(),
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: Some(vec!["/bin/slow-probe".to_owned()]),
                health_timing: Some(StackHealthTiming {
                    timeout_ms: Some(13_000),
                    interval_ms: Some(1_000),
                    retries: Some(1),
                    start_period_ms: None,
                    start_interval_ms: None,
                }),
                wait_for_exit: false,
                stop_signal: None,
                stop_grace_ms: None,
                init: false,
                mounts: Vec::new(),
                user: None,
                hosts: Vec::new(),
            }],
        };
        manifest
            .validate(&dir)
            .expect("13s timeout / 1s interval / 1 retry manifest must validate");

        let started = Instant::now();
        let boot = bootstrap_stack_session(&mut session, &manifest, &[], Duration::from_secs(20))
            .expect("7.5s probe must succeed under 13s timeout / 1s interval / 1 retry");
        let elapsed = started.elapsed();
        let first_delay = mock
            .first_probe_delay
            .lock()
            .unwrap()
            .expect("probe must have executed");
        assert!(
            first_delay >= Duration::from_millis(900),
            "Compose healthcheck must wait initial 1s interval before Probe 1, got {first_delay:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(8_400),
            "expected >= 8.4s elapsed (1s initial interval + 7.5s probe), got {elapsed:?}"
        );
        assert_eq!(boot.services.len(), 1);
        assert!(boot.services[0].health_checked);
        assert_eq!(*mock.probe_calls.lock().unwrap(), vec![(1, 13_000)]);
        assert_eq!(*mock.exec_calls.lock().unwrap(), 0);
        assert_eq!(*mock.wait_ready_calls.lock().unwrap(), 0);

        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stack_health_timing_enforces_retries_interval_start_period_liveness_http_legacy_and_validation()
     {
        use hack_vm_agent::{
            Agent,
            container::{
                ContainerExecInput, ContainerExecOutcome, ContainerHealthProbeInput,
                ContainerHealthProbeOutcome as AgentProbeOutcome, ContainerOps, ContainerRunInput,
                ContainerRunOutcome, ContainerStartGenOutcome, ContainerStartInput,
                ContainerStartOutcome, ContainerStopOutcome,
                ContainerWaitOutcome as AgentWaitOutcome, ContainerWaitReadyInput,
                ContainerWaitReadyOutcome as AgentWaitReadyOutcome,
            },
            serve_listener,
        };
        use hack_vm_protocol::ContainerSummary;
        use std::net::TcpListener;
        use std::os::unix::net::UnixListener;
        use std::sync::{Arc, Mutex};
        use std::thread;

        #[derive(Clone, Copy)]
        enum ProbeStep {
            Completed { exit_code: i32, timed_out: bool },
            ContainerExited { exit_code: i32 },
            Conflict,
            BlockUntilDisconnect,
        }

        #[derive(Clone, Copy)]
        enum WaitBehavior {
            Alive,
            ExitOnSecondWait,
        }

        struct TimingMock {
            started: Mutex<Vec<String>>,
            stopped: Mutex<Vec<String>>,
            probe_steps: Mutex<Vec<ProbeStep>>,
            probe_calls: Mutex<Vec<(String, u64, u32)>>,
            exec_calls: Mutex<usize>,
            wait_ready_probe_timeouts: Mutex<Vec<u32>>,
            wait_behavior: Mutex<WaitBehavior>,
            wait_calls: Mutex<usize>,
            probe_started: Arc<AtomicBool>,
            peer_cancelled: Arc<AtomicBool>,
        }

        impl Default for TimingMock {
            fn default() -> Self {
                Self {
                    started: Mutex::new(Vec::new()),
                    stopped: Mutex::new(Vec::new()),
                    probe_steps: Mutex::new(Vec::new()),
                    probe_calls: Mutex::new(Vec::new()),
                    exec_calls: Mutex::new(0),
                    wait_ready_probe_timeouts: Mutex::new(Vec::new()),
                    wait_behavior: Mutex::new(WaitBehavior::Alive),
                    wait_calls: Mutex::new(0),
                    probe_started: Arc::new(AtomicBool::new(false)),
                    peer_cancelled: Arc::new(AtomicBool::new(false)),
                }
            }
        }

        impl TimingMock {
            fn reset(&self, steps: Vec<ProbeStep>, behavior: WaitBehavior) {
                self.started.lock().unwrap().clear();
                self.stopped.lock().unwrap().clear();
                *self.probe_steps.lock().unwrap() = steps;
                self.probe_calls.lock().unwrap().clear();
                *self.exec_calls.lock().unwrap() = 0;
                self.wait_ready_probe_timeouts.lock().unwrap().clear();
                *self.wait_behavior.lock().unwrap() = behavior;
                *self.wait_calls.lock().unwrap() = 0;
                self.probe_started.store(false, Ordering::SeqCst);
                self.peer_cancelled.store(false, Ordering::SeqCst);
            }
        }

        impl ContainerOps for TimingMock {
            fn run_container(&self, _input: &ContainerRunInput) -> io::Result<ContainerRunOutcome> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn start_container(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartOutcome> {
                self.started.lock().unwrap().push(input.id.clone());
                Ok(ContainerStartOutcome {
                    pid: 901,
                    erofs_mount_us: 5,
                    overlay_mount_us: 5,
                    start_us: 5,
                })
            }
            fn start_container_gen(
                &self,
                input: &ContainerStartInput,
            ) -> io::Result<ContainerStartGenOutcome> {
                self.started.lock().unwrap().push(input.id.clone());
                Ok(ContainerStartGenOutcome {
                    pid: 901,
                    generation: 7,
                    erofs_mount_us: 5,
                    overlay_mount_us: 5,
                    start_us: 5,
                })
            }
            fn exec_container(
                &self,
                _input: &ContainerExecInput,
            ) -> io::Result<ContainerExecOutcome> {
                *self.exec_calls.lock().unwrap() += 1;
                Ok(ContainerExecOutcome {
                    exit_code: 1,
                    stdout: Vec::new(),
                    stderr: b"SECRET_ENV_LEAK_CANARY".to_vec(),
                    exec_us: 500,
                })
            }
            fn health_probe_container_cancellable(
                &self,
                input: &ContainerHealthProbeInput,
                cancel_peer_fd: Option<libc::c_int>,
            ) -> io::Result<AgentProbeOutcome> {
                let mut q = self.probe_steps.lock().unwrap();
                let step = if q.is_empty() {
                    ProbeStep::Completed {
                        exit_code: 1,
                        timed_out: false,
                    }
                } else {
                    q.remove(0)
                };
                drop(q);
                match step {
                    ProbeStep::Conflict => {
                        // Generation mismatch rejected before executing any probe!
                        Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            "generation changed",
                        ))
                    }
                    ProbeStep::Completed {
                        exit_code,
                        timed_out,
                    } => {
                        self.probe_calls.lock().unwrap().push((
                            input.id.clone(),
                            input.generation,
                            input.timeout_ms,
                        ));
                        Ok(AgentProbeOutcome {
                            exit_code,
                            timed_out,
                            container_exited: false,
                            exec_us: 500,
                        })
                    }
                    ProbeStep::ContainerExited { exit_code } => {
                        self.probe_calls.lock().unwrap().push((
                            input.id.clone(),
                            input.generation,
                            input.timeout_ms,
                        ));
                        Ok(AgentProbeOutcome {
                            exit_code,
                            timed_out: false,
                            container_exited: true,
                            exec_us: 500,
                        })
                    }
                    ProbeStep::BlockUntilDisconnect => {
                        self.probe_calls.lock().unwrap().push((
                            input.id.clone(),
                            input.generation,
                            input.timeout_ms,
                        ));
                        let peer_fd = cancel_peer_fd.expect("serve_fd must pass peer_fd");
                        self.probe_started.store(true, Ordering::Release);
                        let deadline = Instant::now() + Duration::from_secs(10);
                        while Instant::now() < deadline {
                            let mut pfd = libc::pollfd {
                                fd: peer_fd,
                                events: libc::POLLIN,
                                revents: 0,
                            };
                            // SAFETY: borrowed live peer socket fd for active request.
                            let rc = unsafe { libc::poll(&mut pfd, 1, 20) };
                            if rc > 0
                                && (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLIN))
                                    != 0
                            {
                                self.peer_cancelled.store(true, Ordering::Release);
                                return Err(io::Error::new(
                                    io::ErrorKind::ConnectionAborted,
                                    "cancelled by peer disconnect",
                                ));
                            }
                        }
                        Ok(AgentProbeOutcome {
                            exit_code: 124,
                            timed_out: true,
                            container_exited: false,
                            exec_us: 10_000_000,
                        })
                    }
                }
            }
            fn wait_container(
                &self,
                _id: &str,
                _generation: u64,
                timeout_ms: u32,
            ) -> io::Result<AgentWaitOutcome> {
                let mut calls = self.wait_calls.lock().unwrap();
                *calls += 1;
                let n = *calls;
                drop(calls);
                let behavior = *self.wait_behavior.lock().unwrap();
                match behavior {
                    WaitBehavior::Alive => {
                        thread::sleep(Duration::from_millis(u64::from(timeout_ms)));
                        Ok(AgentWaitOutcome {
                            exited: false,
                            exit_code: 0,
                            wait_us: u64::from(timeout_ms) * 1000,
                        })
                    }
                    WaitBehavior::ExitOnSecondWait => {
                        if n == 1 {
                            thread::sleep(Duration::from_millis(u64::from(timeout_ms).min(20)));
                            Ok(AgentWaitOutcome {
                                exited: false,
                                exit_code: 0,
                                wait_us: 1000,
                            })
                        } else {
                            Ok(AgentWaitOutcome {
                                exited: true,
                                exit_code: 42,
                                wait_us: 1000,
                            })
                        }
                    }
                }
            }
            fn wait_container_ready(
                &self,
                input: &ContainerWaitReadyInput,
            ) -> io::Result<AgentWaitReadyOutcome> {
                self.wait_ready_probe_timeouts
                    .lock()
                    .unwrap()
                    .push(input.probe_timeout_ms);
                Ok(AgentWaitReadyOutcome {
                    ready: true,
                    container_exited: false,
                    exit_code: 0,
                    attempts: 1,
                    wait_us: 100,
                })
            }
            fn ps_containers(&self) -> io::Result<Vec<ContainerSummary>> {
                Ok(vec![ContainerSummary {
                    id: "svc".to_owned(),
                    pid: 901,
                    state: "running".to_owned(),
                    exit_code: 0,
                    memory_current_bytes: 0,
                }])
            }
            fn stop_container(&self, id: &str, _grace_ms: u32) -> io::Result<ContainerStopOutcome> {
                self.stopped.lock().unwrap().push(id.to_owned());
                Ok(ContainerStopOutcome {
                    exit_code: 0,
                    stop_us: 5,
                })
            }
        }

        // Verify Compose default start_interval (5s) when start_period_ms > 0 and start_interval_ms is omitted.
        let omitted_start_interval = ResolvedHealthTiming {
            timeout_ms: 30_000,
            interval_ms: 30_000,
            retries: 3,
            start_period_ms: 20_000,
            start_interval_ms: None,
        };
        assert_eq!(
            omitted_start_interval.effective_start_interval_ms(),
            DEFAULT_HEALTH_START_INTERVAL_MS
        );
        let now = Instant::now();
        assert_eq!(
            omitted_start_interval.next_interval(now, now),
            Duration::from_millis(5_000)
        );
        let explicit_start_interval = ResolvedHealthTiming {
            start_interval_ms: Some(250),
            ..omitted_start_interval
        };
        assert_eq!(
            explicit_start_interval.next_interval(now, now),
            Duration::from_millis(250)
        );

        let dir = short_temp_dir("hv-ht");
        let make_manifest = |health_exec: Option<Vec<String>>,
                             timing: Option<StackHealthTiming>,
                             wait_for_exit: bool| StackManifest {
            name: "timing-test".to_owned(),
            internet: false,
            cpus: 2,
            memory_mib: 512,
            rootfs: Some(dir.clone()),
            agent: None,
            owner_token: None,
            disks: Vec::new(),
            shares: Vec::new(),
            services: vec![StackServiceSpec {
                id: "svc".to_owned(),
                erofs_devices: vec!["/dev/vda".to_owned()],
                argv: vec!["/bin/svc".to_owned()],
                env: Vec::new(),
                workdir: "/".to_owned(),
                memory_max_mib: None,
                depends_on: Vec::new(),
                ports: Vec::new(),
                health_http_path: None,
                health_exec_argv: health_exec,
                health_timing: timing,
                wait_for_exit,
                stop_signal: None,
                stop_grace_ms: None,
                init: false,
                mounts: Vec::new(),
                user: None,
                hosts: Vec::new(),
            }],
        };

        let sock = dir.join("agent.sock");
        let mock = Arc::new(TimingMock::default());
        let agent = Arc::new(
            Agent::new(
                "00000000-0000-4000-8000-000000008411".to_owned(),
                "00000000-0000-4000-8000-000000008412".to_owned(),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem::new(&dir)),
            )
            .with_containers(mock.clone()),
        );
        let listener = UnixListener::bind(&sock).unwrap();
        let server_agent = Arc::clone(&agent);
        let server = thread::spawn(move || {
            let _ = serve_listener(listener, server_agent);
        });
        let stream = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(2)).unwrap();

        // 1. Pre-effect validation rejects unsupported/invalid health_timing in validate,
        //    bootstrap (zero starts), and restart (zero stops).
        let bad_manifests = [
            make_manifest(
                None,
                Some(StackHealthTiming {
                    timeout_ms: Some(13_000),
                    ..Default::default()
                }),
                false,
            ),
            make_manifest(
                None,
                Some(StackHealthTiming {
                    timeout_ms: Some(1_000),
                    ..Default::default()
                }),
                true,
            ),
            make_manifest(
                Some(vec!["/bin/probe".into()]),
                Some(StackHealthTiming {
                    timeout_ms: Some(49),
                    ..Default::default()
                }),
                false,
            ),
            make_manifest(
                Some(vec!["/bin/probe".into()]),
                Some(StackHealthTiming {
                    timeout_ms: Some(600_001),
                    ..Default::default()
                }),
                false,
            ),
            make_manifest(
                Some(vec!["/bin/probe".into()]),
                Some(StackHealthTiming {
                    interval_ms: Some(9),
                    ..Default::default()
                }),
                false,
            ),
            make_manifest(
                Some(vec!["/bin/probe".into()]),
                Some(StackHealthTiming {
                    retries: Some(0),
                    ..Default::default()
                }),
                false,
            ),
            make_manifest(
                Some(vec!["/bin/probe".into()]),
                Some(StackHealthTiming {
                    retries: Some(101),
                    ..Default::default()
                }),
                false,
            ),
            make_manifest(
                Some(vec!["/bin/probe".into()]),
                Some(StackHealthTiming {
                    start_period_ms: Some(600_001),
                    ..Default::default()
                }),
                false,
            ),
            make_manifest(
                Some(vec!["/bin/probe".into()]),
                Some(StackHealthTiming {
                    start_interval_ms: Some(100),
                    ..Default::default()
                }),
                false,
            ),
        ];
        for bad in &bad_manifests {
            assert!(bad.validate(&dir).is_err());
            mock.reset(Vec::new(), WaitBehavior::Alive);
            assert!(matches!(
                bootstrap_stack_session(&mut session, bad, &[], Duration::from_secs(5)),
                Err(VmmError::InvalidInput { .. })
            ));
            assert!(mock.started.lock().unwrap().is_empty());
            let mut restarted = Vec::new();
            assert!(matches!(
                restart_stack_session_until(
                    &mut session,
                    None,
                    bad,
                    &[],
                    None,
                    Duration::from_secs(5),
                    None,
                    &mut |_| Ok(()),
                    &mut restarted,
                ),
                Err(VmmError::InvalidInput { .. })
            ));
            assert!(mock.stopped.lock().unwrap().is_empty());
        }

        // 1b. Impossible stack timeout <= initial healthcheck interval (+ 50ms exec RPC headroom)
        //     fails pre-effects with zero starts and zero stops.
        let headroom_short = make_manifest(
            Some(vec!["/bin/probe".into()]),
            Some(StackHealthTiming {
                interval_ms: Some(14_980),
                ..Default::default()
            }),
            false,
        );
        for too_tight in [
            make_manifest(
                Some(vec!["/bin/probe".into()]),
                Some(StackHealthTiming::default()),
                false,
            ),
            headroom_short,
        ] {
            assert!(too_tight.validate(&dir).is_ok());
            mock.reset(Vec::new(), WaitBehavior::Alive);
            assert!(matches!(
                bootstrap_stack_session(&mut session, &too_tight, &[], DEFAULT_BOOT_TIMEOUT),
                Err(VmmError::InvalidInput { .. })
            ));
            assert!(mock.started.lock().unwrap().is_empty());
            let mut restarted_budget = Vec::new();
            assert!(matches!(
                restart_stack_session_until(
                    &mut session,
                    None,
                    &too_tight,
                    &[],
                    None,
                    DEFAULT_BOOT_TIMEOUT,
                    None,
                    &mut |_| Ok(()),
                    &mut restarted_budget,
                ),
                Err(VmmError::InvalidInput { .. })
            ));
            assert!(mock.stopped.lock().unwrap().is_empty());
        }

        // 2. retries: 1 waits the initial interval, then fails fast on first timed-out probe.
        let retry1 = make_manifest(
            Some(vec!["/bin/probe".into()]),
            Some(StackHealthTiming {
                timeout_ms: Some(13_000),
                interval_ms: Some(80),
                retries: Some(1),
                ..Default::default()
            }),
            false,
        );
        mock.reset(
            vec![ProbeStep::Completed {
                exit_code: 124,
                timed_out: true,
            }],
            WaitBehavior::Alive,
        );
        let t0 = Instant::now();
        let err = bootstrap_stack_session(&mut session, &retry1, &[], Duration::from_secs(20))
            .expect_err("retries=1 must fail fast after 1 timed-out probe");
        assert!(err.to_string().contains("1/1 consecutive times"));
        assert!(t0.elapsed() >= Duration::from_millis(60));
        assert!(t0.elapsed() < Duration::from_secs(2));
        assert_eq!(
            *mock.probe_calls.lock().unwrap(),
            vec![("svc".to_owned(), 7, 13_000)]
        );

        // 3. retries: 2 + interval_ms: 100 waits initial interval, retries after second interval, succeeds.
        let retry2 = make_manifest(
            Some(vec!["/bin/probe".into()]),
            Some(StackHealthTiming {
                timeout_ms: Some(6_000),
                interval_ms: Some(100),
                retries: Some(2),
                ..Default::default()
            }),
            false,
        );
        mock.reset(
            vec![
                ProbeStep::Completed {
                    exit_code: 1,
                    timed_out: false,
                },
                ProbeStep::Completed {
                    exit_code: 0,
                    timed_out: false,
                },
            ],
            WaitBehavior::Alive,
        );
        let t0 = Instant::now();
        bootstrap_stack_session(&mut session, &retry2, &[], Duration::from_secs(10))
            .expect("second probe succeeds under retries=2");
        assert!(t0.elapsed() >= Duration::from_millis(160));
        assert_eq!(
            *mock.probe_calls.lock().unwrap(),
            vec![("svc".to_owned(), 7, 6_000), ("svc".to_owned(), 7, 6_000),]
        );

        // 4. App exit code 124 (`timed_out: false`) must NOT bypass retries or start_period even
        //    when outer deadline truncates the per-probe timeout (`truncated_by_outer == true`).
        let exit124_start_period = make_manifest(
            Some(vec!["/bin/probe".into()]),
            Some(StackHealthTiming {
                timeout_ms: Some(30_000),
                interval_ms: Some(400),
                retries: Some(1),
                start_period_ms: Some(400),
                start_interval_ms: Some(40),
            }),
            false,
        );
        mock.reset(
            vec![
                ProbeStep::Completed {
                    exit_code: 124,
                    timed_out: false,
                },
                ProbeStep::Completed {
                    exit_code: 0,
                    timed_out: false,
                },
            ],
            WaitBehavior::Alive,
        );
        // Outer timeout (5s) < configured probe timeout (30s) => truncated_by_outer = true!
        bootstrap_stack_session(
            &mut session,
            &exit124_start_period,
            &[],
            Duration::from_secs(5),
        )
        .expect("app exit 124 (timed_out=false) inside start_period must retry and succeed");
        assert_eq!(mock.probe_calls.lock().unwrap().len(), 2);

        // 5. Container exit during a long 10s interval sleep wakes up immediately (< 1s).
        let long_interval = make_manifest(
            Some(vec!["/bin/probe".into()]),
            Some(StackHealthTiming {
                timeout_ms: Some(4_000),
                interval_ms: Some(10_000),
                retries: Some(3),
                ..Default::default()
            }),
            false,
        );
        mock.reset(Vec::new(), WaitBehavior::ExitOnSecondWait);
        let t0 = Instant::now();
        let err =
            bootstrap_stack_session(&mut session, &long_interval, &[], Duration::from_secs(15))
                .expect_err("container exit during initial interval must fail immediately");
        assert!(err.to_string().contains("exited with code 42"));
        assert!(t0.elapsed() < Duration::from_secs(2));
        assert!(mock.probe_calls.lock().unwrap().is_empty());

        // 6. Generation conflict rejects BEFORE executing any probe (zero probes run), and
        //    mid-probe container exit fails fast with the container's exit code.
        mock.reset(vec![ProbeStep::Conflict], WaitBehavior::Alive);
        let err = bootstrap_stack_session(&mut session, &retry1, &[], Duration::from_secs(10))
            .expect_err("generation conflict must fail closed before executing probe");
        assert!(
            err.to_string()
                .contains("generation 7 changed or conflicted")
        );
        assert!(
            mock.probe_calls.lock().unwrap().is_empty(),
            "conflicting generation must never execute a probe"
        );
        mock.reset(
            vec![ProbeStep::ContainerExited { exit_code: 137 }],
            WaitBehavior::Alive,
        );
        let err = bootstrap_stack_session(&mut session, &retry1, &[], Duration::from_secs(10))
            .expect_err("mid-probe container exit must fail fast");
        assert!(err.to_string().contains("exited with code 137"));

        // 7. Legacy caller (health_timing: None) retains fast ContainerWaitReady path (2s cap).
        let legacy = make_manifest(Some(vec!["/bin/probe".into()]), None, false);
        mock.reset(Vec::new(), WaitBehavior::Alive);
        bootstrap_stack_session(&mut session, &legacy, &[], Duration::from_secs(10))
            .expect("legacy manifest without health_timing succeeds via ContainerWaitReady");
        assert!(mock.probe_calls.lock().unwrap().is_empty());
        assert_eq!(*mock.wait_ready_probe_timeouts.lock().unwrap(), vec![2_000]);

        // 8. Legacy agent without CAP_CONTAINER_HEALTH_TIMING fails closed with MissingCapability
        //    and ZERO starts/stops on custom health_timing, while untimed manifests still succeed,
        //    and legacy ContainerExec fallback never leaks raw stderr.
        {
            let legacy_caps = hack_vm_protocol::ALL_CAPABILITIES
                & !(CAP_CONTAINER_HEALTH_TIMING | CAP_CONTAINER_WAIT_READY);
            let legacy_stream = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
            let mut legacy_session = Session::offer(
                &legacy_stream,
                Duration::from_secs(2),
                (1, hack_vm_protocol::VERSION),
                legacy_caps,
            )
            .unwrap();
            assert!(!legacy_session.has_capability(CAP_CONTAINER_HEALTH_TIMING));
            mock.reset(Vec::new(), WaitBehavior::Alive);
            assert!(matches!(
                bootstrap_stack_session(&mut legacy_session, &retry1, &[], Duration::from_secs(5)),
                Err(VmmError::MissingCapability { .. })
            ));
            assert!(mock.started.lock().unwrap().is_empty());
            let mut restarted = Vec::new();
            assert!(matches!(
                restart_stack_session_until(
                    &mut legacy_session,
                    None,
                    &retry1,
                    &[],
                    None,
                    Duration::from_secs(5),
                    None,
                    &mut |_| Ok(()),
                    &mut restarted,
                ),
                Err(VmmError::MissingCapability { .. })
            ));
            assert!(mock.stopped.lock().unwrap().is_empty());
            // Legacy ContainerExec fallback error must not leak raw stderr canary.
            let err = bootstrap_stack_session(
                &mut legacy_session,
                &legacy,
                &[],
                Duration::from_millis(80),
            )
            .expect_err("failing legacy exec probe times out");
            assert!(
                !err.to_string().contains("SECRET_ENV_LEAK_CANARY"),
                "legacy exec health error must never expose raw stderr: {err}"
            );
            drop(legacy_session);
            drop(legacy_stream);
        }

        // 9. Mid-probe cancellation unblocks a 600s health probe promptly without shortening its
        //    configured timeout and notifies the guest agent via peer disconnect.
        {
            let cancel_stream = connect_ready_agent(&sock, Duration::from_secs(2)).unwrap();
            let mut cancel_session =
                Session::ready(&cancel_stream, Duration::from_secs(2)).unwrap();
            let long_probe = make_manifest(
                Some(vec!["/bin/long-probe".into()]),
                Some(StackHealthTiming {
                    timeout_ms: Some(600_000),
                    interval_ms: Some(20),
                    retries: Some(1),
                    ..Default::default()
                }),
                false,
            );
            mock.reset(vec![ProbeStep::BlockUntilDisconnect], WaitBehavior::Alive);
            let interrupted = Arc::new(AtomicBool::new(false));
            let interrupted_ref = Arc::clone(&interrupted);
            let started_ref = Arc::clone(&mock.probe_started);
            let canceller = thread::spawn(move || {
                let wait_until = Instant::now() + Duration::from_secs(2);
                while !started_ref.load(Ordering::Acquire) && Instant::now() < wait_until {
                    thread::sleep(Duration::from_millis(5));
                }
                interrupted_ref.store(true, Ordering::SeqCst);
            });
            let t0 = Instant::now();
            let err = bootstrap_stack_session_until(
                &mut cancel_session,
                None,
                &long_probe,
                &[],
                Duration::from_secs(600),
                Some(interrupted.as_ref()),
            )
            .expect_err("interrupted long health probe must fail promptly");
            assert!(err.to_string().contains("interrupted"));
            assert!(
                t0.elapsed() < Duration::from_secs(1),
                "cancelled 600s probe must return in < 1s, got {:?}",
                t0.elapsed()
            );
            canceller.join().unwrap();
            // Confirm configured probe timeout was NOT shortened (< 600s minus headroom only).
            let calls = mock.probe_calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert!(
                calls[0].2 >= 590_000,
                "cancellable probe must preserve full configured timeout, got {}ms",
                calls[0].2
            );
            drop(calls);
            let wait_cancel = Instant::now() + Duration::from_secs(1);
            while !mock.peer_cancelled.load(Ordering::Acquire) && Instant::now() < wait_cancel {
                thread::sleep(Duration::from_millis(5));
            }
            assert!(
                mock.peer_cancelled.load(Ordering::Acquire),
                "agent must observe peer disconnect when host cancels long probe"
            );
            drop(cancel_session);
            drop(cancel_stream);
        }

        // 10. HTTP health probe waits initial interval before Probe 1, honors timeout > 500ms,
        //     and triggers retries fast-failure.
        let http_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let http_port = http_listener.local_addr().unwrap().port();
        let http_srv = thread::spawn(move || {
            // Request 1: slow 700ms 200 OK (exceeds legacy 500ms cap, passes under 1,500ms timing).
            if let Ok((mut s, _)) = http_listener.accept() {
                thread::sleep(Duration::from_millis(700));
                let _ = s.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\nok");
            }
            // Requests 2 & 3: 503 Service Unavailable (triggers retries=2 fast failure).
            for _ in 0..2 {
                if let Ok((mut s, _)) = http_listener.accept() {
                    let _ = s.write_all(
                        b"HTTP/1.0 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n",
                    );
                }
            }
            // Request 4: immediate 200 OK paired with a delayed on_poll exceeding attempt timeout.
            if let Ok((mut s, _)) = http_listener.accept() {
                let _ = s.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\nok");
            }
        });
        let http_timing = ResolvedHealthTiming {
            timeout_ms: 1_500,
            interval_ms: 100,
            retries: 2,
            start_period_ms: 0,
            start_interval_ms: None,
        };
        let t_http = Instant::now();
        let status = wait_for_http_health_while(
            http_port,
            &StackHttpProbe::Legacy("/healthz".into()),
            Duration::from_secs(5),
            Some(http_timing),
            t_http,
            None,
            || Ok(()),
        )
        .expect("700ms HTTP probe must succeed under 1,500ms health_timing");
        assert_eq!(status, 200);
        assert!(
            t_http.elapsed() >= Duration::from_millis(780),
            "HTTP timed healthcheck must wait initial 100ms interval before 700ms probe, got {:?}",
            t_http.elapsed()
        );
        let http_err = wait_for_http_health_while(
            http_port,
            &StackHttpProbe::Legacy("/healthz?token=SECRET_HTTP_QUERY_CANARY".into()),
            Duration::from_secs(5),
            Some(http_timing),
            Instant::now(),
            None,
            || Ok(()),
        )
        .expect_err("two 503 responses must fail fast under retries=2");
        assert!(http_err.to_string().contains("2/2 consecutive times"));
        assert!(
            !http_err.to_string().contains("SECRET_HTTP_QUERY_CANARY")
                && !http_err.to_string().contains("/healthz"),
            "HTTP health error must omit private path/query parameters: {http_err}"
        );
        // A delayed on_poll callback past the configured per-attempt timeout must prevent a late
        // 200 OK status line from passing.
        let mut poll_count = 0usize;
        let late_http_err = wait_for_http_health_while(
            http_port,
            &StackHttpProbe::Legacy("/healthz".into()),
            Duration::from_secs(5),
            Some(ResolvedHealthTiming {
                timeout_ms: 80,
                interval_ms: 20,
                retries: 1,
                start_period_ms: 0,
                start_interval_ms: None,
            }),
            Instant::now(),
            None,
            || {
                poll_count += 1;
                // Delay during the read loop (after the initial interval wait and connect poll).
                if poll_count >= 3 {
                    thread::sleep(Duration::from_millis(120));
                }
                Ok(())
            },
        )
        .expect_err("HTTP probe exceeding configured attempt timeout during on_poll must fail");
        assert!(late_http_err.to_string().contains("1/1 consecutive times"));
        http_srv.join().unwrap();

        let _ = session.shutdown(false);
        drop(session);
        drop(stream);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
