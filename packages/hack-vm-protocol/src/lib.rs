//! Bounded binary messages for the guest agent and its host runtime client.
//! See the crate README for field order, units, limits, capabilities and transitions.
mod fields;
use fields::*;
use std::io::{Read, Write};

/// Minimum usable frame payload size (including the seven-byte header) accepted during
/// `Welcome` negotiation; large enough for routed headers and handle-bearing v1 commands.
pub const MIN_USABLE_FRAME: usize = 128;
/// Maximum payload, excluding the four-byte network-order length.
pub const MAX_FRAME: usize = 65536;
/// Maximum combined UTF-8 bytes carried by `ContainerRunResult` stdout/stderr fields.
pub const MAX_CONTAINER_OUTPUT_BYTES: usize = 61_440;
/// Longest grace period accepted by container stop and restart requests, in milliseconds.
pub const MAX_CONTAINER_GRACE_MS: u32 = 60_000;
/// Highest implemented command schema.
pub const VERSION: u16 = 2;

/// Bootstrap configuration (mounts, networking, Rosetta, owner configuration).
pub const CAP_BOOTSTRAP: u64 = 1 << 0;
/// Container runtime daemon lifecycle management.
pub const CAP_DAEMON: u64 = 1 << 1;
/// Exposing and mounting Unix sockets across the guest boundary.
pub const CAP_SOCKETS: u64 = 1 << 2;
/// Native memory telemetry and reclaim RPCs (`MemoryStats`, `MemoryReclaim`).
pub const CAP_MEMORY: u64 = 1 << 3;
/// Clean shutdown and post-thaw wall-clock synchronization (`Shutdown`, `SyncClock`).
pub const CAP_POWER: u64 = 1 << 4;
/// Host filesystem event notifications to guest invalidation.
pub const CAP_FS_NOTIFY: u64 = 1 << 5;
/// Direct OCI container execution inside the guest on EROFS + OverlayFS (`ContainerRun`).
pub const CAP_CONTAINER: u64 = 1 << 6;
/// Preserve a persistent container's writable overlay upper layer across in-VM restart
/// (`ContainerStopKeepState`).
pub const CAP_CONTAINER_PERSIST: u64 = 1 << 7;
/// Generation-bound event-driven persistent container exit waits
/// (`ContainerStartGen`, `ContainerWait`).
pub const CAP_CONTAINER_WAIT: u64 = 1 << 8;
/// Allowlisted OCI graceful stop signals for persistent containers
/// (`ContainerStopWithSignal`, `ContainerStopKeepStateWithSignal`).
pub const CAP_CONTAINER_STOP_SIGNAL: u64 = 1 << 9;
/// Generation-bound in-guest container health orchestration (`ContainerWaitReady`).
pub const CAP_CONTAINER_WAIT_READY: u64 = 1 << 10;
/// Built-in PID-1 init signal forwarding and zombie reaping for persistent containers
/// (`ContainerStartInit`).
pub const CAP_CONTAINER_INIT: u64 = 1 << 11;
/// Per-container directory bind mounts from mounted guest shares/volumes into the container
/// rootfs (`ContainerStartWithMounts`).
pub const CAP_CONTAINER_MOUNTS: u64 = 1 << 12;
/// Bounded per-container stdout/stderr ring buffer capture and `ContainerLogs` query.
pub const CAP_CONTAINER_LOGS: u64 = 1 << 13;
/// Extended persistent container start (`ContainerStartV2`) carrying optional non-root `user`
/// credentials and loopback `/etc/hosts` service aliases (`hosts`).
pub const CAP_CONTAINER_CONFIG: u64 = 1 << 14;
/// Generation-bound cancellable single-shot container health probe (`ContainerHealthProbe`)
/// with explicit timeout classification and zero stdout/stderr exposure.
pub const CAP_CONTAINER_HEALTH_TIMING: u64 = 1 << 15;
/// Dedicated, duplex exec and one-off channels bound to a running service.
pub const CAP_CONTAINER_ATTACH: u64 = 1 << 16;
/// Optional guest measurement of grace expiry and forced shutdown during destructive stop.
pub const CAP_CONTAINER_STOP_REPORT: u64 = 1 << 17;
/// Maximum number of per-container directory bind mounts per container start request.
pub const MAX_CONTAINER_MOUNTS: usize = 32;
/// Maximum number of container `/etc/hosts` loopback aliases per container start request.
pub const MAX_CONTAINER_HOSTS: usize = 64;
/// Maximum byte length of a container `/etc/hosts` alias name.
pub const MAX_CONTAINER_HOST_LEN: usize = 253;
/// Maximum byte length of a container `user` specification (`"<user>[:<group>]"`).
pub const MAX_CONTAINER_USER_LEN: usize = 128;
/// Maximum `tail_lines` count accepted by `ContainerLogs` (`0` means unbounded by line count).
pub const MAX_CONTAINER_LOG_TAIL_LINES: u32 = 10_000;
/// Bitmask of all implemented v2 capabilities.
pub const ALL_CAPABILITIES: u64 = CAP_BOOTSTRAP
    | CAP_DAEMON
    | CAP_SOCKETS
    | CAP_MEMORY
    | CAP_POWER
    | CAP_FS_NOTIFY
    | CAP_CONTAINER
    | CAP_CONTAINER_PERSIST
    | CAP_CONTAINER_WAIT
    | CAP_CONTAINER_STOP_SIGNAL
    | CAP_CONTAINER_WAIT_READY
    | CAP_CONTAINER_INIT
    | CAP_CONTAINER_MOUNTS
    | CAP_CONTAINER_LOGS
    | CAP_CONTAINER_CONFIG
    | CAP_CONTAINER_HEALTH_TIMING
    | CAP_CONTAINER_ATTACH
    | CAP_CONTAINER_STOP_REPORT;

/// Choose the highest version implemented by both peers, without assuming
/// that either endpoint has the newest implementation.
pub fn common_version(local: (u16, u16), peer: (u16, u16)) -> Option<u16> {
    let min = local.0.max(peer.0).max(1);
    let max = local.1.min(peer.1);
    (min <= max).then_some(max)
}
/// Select a supported version for the guest handshake.
pub fn negotiate(min: u16, max: u16) -> Option<u16> {
    common_version((1, VERSION), (min, max))
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Fixed error categories that omit peer-controlled data.
pub enum Error {
    /// The exchange deadline elapsed. A submitted effect can still complete.
    Deadline,
    /// The transport refused connection establishment.
    Refused,
    /// The peer closed between frames.
    Closed,
    /// EOF occurred inside a frame.
    Truncated,
    /// Other transport failure.
    Io,
    /// An aggregate or field bound was exceeded.
    Size,
    /// The request belongs to another boot or agent incarnation and was never sent.
    StaleHandle,
    /// The message violates its schema or session identity.
    Invalid,
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        use std::io::ErrorKind::*;
        match e.kind() {
            TimedOut | WouldBlock => Self::Deadline,
            ConnectionRefused => Self::Refused,
            UnexpectedEof => Self::Truncated,
            _ => Self::Io,
        }
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "guest protocol {self:?}")
    }
}
impl std::error::Error for Error {}
/// Largest complete inventory supported by this wire version.
pub const MAX_JOBS: u16 = 16;
/// END completes one direction of a channel; its peer may still reply.
pub const END: u8 = 1;
/// Channel routing metadata and decoded message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame<T> {
    /// Zero for negotiation, positive for host-assigned command channels.
    pub channel: u32,
    /// Final message in this direction on this channel.
    pub end: bool,
    /// Typed body including its opcode.
    pub message: T,
}

/// Identity of one execution in one guest-agent incarnation.
#[derive(Clone, PartialEq, Eq)]
pub struct Handle {
    /// Lowercase hyphenated Linux boot UUID.
    pub boot: String,
    /// Lowercase hyphenated UUID minted at agent startup.
    pub incarnation: String,
    /// Increasing per-incarnation host counter, 32 lowercase hex digits.
    pub id: String,
}
impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let id = if self.id.len() == 32
            && self
                .id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            self.id.as_str()
        } else {
            "invalid"
        };
        f.debug_struct("Handle")
            .field("id", &id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Supported child signals.
pub enum Signal {
    Interrupt,
    Terminate,
    Kill,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
/// Allowlisted OCI graceful stop signals delivered strictly to container PID 1
/// (`CAP_CONTAINER_STOP_SIGNAL`).
///
/// Uncatchable signals (`SIGKILL`, `SIGSTOP`) and arbitrary numeric signal values are excluded so
/// graceful termination preserves supervisor/database shutdown semantics and wire portability.
pub enum ContainerStopSignal {
    /// `SIGTERM` (default OCI stop signal).
    #[default]
    Term,
    /// `SIGINT` (e.g. PostgreSQL fast shutdown).
    Int,
    /// `SIGQUIT` (e.g. nginx graceful shutdown).
    Quit,
    /// `SIGHUP`.
    Hup,
    /// `SIGUSR1`.
    Usr1,
    /// `SIGUSR2`.
    Usr2,
}

impl ContainerStopSignal {
    /// Parse a strict OCI/Compose stop signal name (`SIGTERM`/`TERM`, `SIGINT`/`INT`,
    /// `SIGQUIT`/`QUIT`, `SIGHUP`/`HUP`, `SIGUSR1`/`USR1`, `SIGUSR2`/`USR2`).
    /// Rejects `SIGKILL`, `SIGSTOP`, numeric signal values, whitespace, and unknown names.
    pub fn parse_oci_name(raw: &str) -> Option<Self> {
        match raw {
            "SIGTERM" | "TERM" => Some(Self::Term),
            "SIGINT" | "INT" => Some(Self::Int),
            "SIGQUIT" | "QUIT" => Some(Self::Quit),
            "SIGHUP" | "HUP" => Some(Self::Hup),
            "SIGUSR1" | "USR1" => Some(Self::Usr1),
            "SIGUSR2" | "USR2" => Some(Self::Usr2),
            _ => None,
        }
    }

    /// Canonical uppercase POSIX/OCI signal name (`"SIGTERM"`, `"SIGINT"`, ...).
    pub const fn as_oci_name(self) -> &'static str {
        match self {
            Self::Term => "SIGTERM",
            Self::Int => "SIGINT",
            Self::Quit => "SIGQUIT",
            Self::Hup => "SIGHUP",
            Self::Usr1 => "SIGUSR1",
            Self::Usr2 => "SIGUSR2",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Independently retained process output.
pub enum Stream {
    Stdout,
    Stderr,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
/// Supported container runtime daemon kinds (`CAP_DAEMON`).
pub enum DaemonKind {
    /// Docker engine daemon (`dockerd`).
    Dockerd,
    /// containerd runtime daemon (`containerd`).
    Containerd,
    /// BuildKit builder daemon (`buildkitd`).
    Buildkitd,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
/// Observed lifecycle state of a managed guest daemon (`CAP_DAEMON`).
pub enum DaemonLifecycle {
    /// No active daemon process is running.
    Stopped,
    /// Daemon process spawned and awaiting readiness.
    Starting,
    /// Daemon process is alive and its control socket is ready.
    Running,
    /// Graceful termination has been initiated and shutdown is in progress.
    Quiescing,
}

/// Summary of a persistent managed container returned by `Response::ContainerPsResult` (`CAP_CONTAINER`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerSummary {
    /// Strict container identifier (`[a-zA-Z0-9_-]{1,64}`).
    pub id: String,
    /// Container PID 1 observed in the guest root PID namespace.
    pub pid: u32,
    /// Lifecycle state: `"running"`, `"frozen"`, or `"exited"`.
    pub state: String,
    /// Observed exit code (`0` while running/frozen, or exit code once exited).
    pub exit_code: i32,
    /// Current cgroup v2 `memory.current` usage in bytes (`0` if unavailable).
    pub memory_current_bytes: u64,
}

/// Directory bind mount from a mounted guest share/volume path into a container's private
/// mount namespace and chroot (`CAP_CONTAINER_MOUNTS`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerBindMount {
    /// Canonical absolute guest directory path inside a mounted guest share or volume
    /// (e.g. `"/mnt/shares/app"` or `"/mnt/shares/volumes/pgdata"`).
    pub source: String,
    /// Canonical absolute destination directory path inside the container rootfs
    /// (e.g. `"/app"` or `"/var/lib/postgresql/data"`). Must not be `"/"`, `"/proc"`, `"/dev"`,
    /// `"/sys"`, or beneath those virtual system roots.
    pub target: String,
    /// When `true`, remount the bind mount read-only (`MS_BIND | MS_REMOUNT | MS_RDONLY`).
    pub readonly: bool,
}

fn is_canonical_nonroot_abs_path(path: &str) -> bool {
    if !(2..=1024).contains(&path.len())
        || !path.starts_with('/')
        || path.ends_with('/')
        || path.bytes().any(|b| b == 0 || b.is_ascii_control())
    {
        return false;
    }
    path[1..]
        .split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// Validate a canonical absolute guest directory path for a container bind mount source.
pub fn is_valid_container_mount_source(path: &str) -> bool {
    is_canonical_nonroot_abs_path(path)
}

/// Validate a canonical absolute container rootfs target directory path for a bind mount.
///
/// Rejects `"/"`, non-canonical paths, and reserved virtual/system roots (`"/proc"`, `"/dev"`,
/// `"/sys"`, and any subpath beneath them).
pub fn is_valid_container_mount_target(path: &str) -> bool {
    if !is_canonical_nonroot_abs_path(path) {
        return false;
    }
    !matches!(path, "/proc" | "/dev" | "/sys")
        && !path.starts_with("/proc/")
        && !path.starts_with("/dev/")
        && !path.starts_with("/sys/")
}

/// Validate a container `/etc/hosts` loopback hostname / service alias (`CAP_CONTAINER_CONFIG`).
///
/// Accepts RFC 1123 hostname labels plus underscores (`[a-zA-Z0-9._-]`, 1..=253 bytes),
/// rejecting leading/trailing dots or hyphens, empty labels (`..`), whitespace, NUL, and
/// control characters.
pub fn is_valid_container_host(host: &str) -> bool {
    if host.is_empty() || host.len() > MAX_CONTAINER_HOST_LEN {
        return false;
    }
    if host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

fn is_valid_nonroot_user_token(tok: &str) -> bool {
    if tok.is_empty() || tok.len() > 63 {
        return false;
    }
    if tok.eq_ignore_ascii_case("root") {
        return false;
    }
    if tok.bytes().all(|b| b.is_ascii_digit()) {
        // Reject both 0 (root) and u32::MAX (Linux setresuid/setresgid unchanged-credential sentinel -1).
        return tok.parse::<u32>().is_ok_and(|id| id > 0 && id < u32::MAX);
    }
    let first = tok.as_bytes()[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    tok.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Validate an optional non-root container user specification (`""`, `"<user>"`, or
/// `"<user>:<group>"`) for `CAP_CONTAINER_CONFIG`.
///
/// Empty string selects the default hardened unprivileged credential (`65534:65534`).
/// Non-empty strings strictly refuse UID 0, GID 0, `"root"`, malformed colons, and control chars.
pub fn is_valid_container_user(user: &str) -> bool {
    if user.is_empty() {
        return true;
    }
    if user.len() > MAX_CONTAINER_USER_LEN {
        return false;
    }
    match user.split_once(':') {
        Some((u, g)) => {
            !g.contains(':') && is_valid_nonroot_user_token(u) && is_valid_nonroot_user_token(g)
        }
        None => is_valid_nonroot_user_token(user),
    }
}

/// Wire implementations are sealed; field limits apply before allocation.
pub trait Message: private::Sealed + Sized {
    #[doc(hidden)]
    fn encode(&self, writer: &mut Vec<u8>, channel: u32, end: bool) -> Result<(), Error>;
    #[doc(hidden)]
    fn decode(reader: &mut &[u8]) -> Result<Frame<Self>, Error>;
}
mod private {
    pub trait Sealed {}
}

// Each field codec defines its Rust type, encoding and validation in both
// directions. Keeping the opcode and ordered fields together prevents drift.
macro_rules! field_doc {
    (min) => {
        "Lowest supported schema version."
    };
    (max) => {
        "Highest supported schema version."
    };
    (capabilities) => {
        "Offered or selected optional feature bits. Unknown offers are ignored."
    };
    (handle) => {
        "Immutable execution identity."
    };
    (argv) => {
        "Program and arguments, including argv[0]."
    };
    (env) => {
        "Explicit environment entries."
    };
    (cwd) => {
        "Absolute guest working directory."
    };
    (stdin) => {
        "Initial standard input bytes."
    };
    (signal) => {
        "Signal to deliver or observed terminating signal."
    };
    (stream) => {
        "Pipe to read."
    };
    (offset) => {
        "Absolute requested byte offset."
    };
    (version) => {
        "Negotiated schema version."
    };
    (max_frame) => {
        "Largest accepted payload in bytes."
    };
    (max_jobs) => {
        "Maximum number of unreleased executions."
    };
    (output_retention) => {
        "Retained bytes per output pipe."
    };
    (boot) => {
        "Linux boot UUID."
    };
    (incarnation) => {
        "Agent incarnation UUID."
    };
    (arch) => {
        "Guest CPU architecture."
    };
    (kernel) => {
        "Guest kernel release."
    };
    (agent_version) => {
        "Guest agent package version."
    };
    (unix_ms) => {
        "Wall clock in Unix milliseconds."
    };
    (code) => {
        "Normal exit code, zero through 255."
    };
    (start_offset) => {
        "Absolute offset of the first returned byte."
    };
    (bytes) => {
        "Binary stream contents."
    };
    (eof) => {
        "True when this chunk reaches a closed pipe end."
    };
    (truncated) => {
        "True when some stream history has been discarded."
    };
    (handles) => {
        "Complete current inventory of unreleased handles."
    };
    (total_kib) => {
        "Total guest RAM in KiB."
    };
    (available_kib) => {
        "Estimated available guest RAM in KiB."
    };
    (free_kib) => {
        "Unused guest RAM in KiB."
    };
    (buffers_kib) => {
        "Kernel buffer memory in KiB."
    };
    (cached_kib) => {
        "Page cache memory in KiB."
    };
    (reclaimable_kib) => {
        "Reclaimable kernel slab memory in KiB."
    };
    (psi_some_avg10_x100) => {
        "10-second memory PSI 'some' average in hundredths of a percent (0-10000)."
    };
    (psi_full_avg10_x100) => {
        "10-second memory PSI 'full' average in hundredths of a percent (0-10000)."
    };
    (sync_first) => {
        "Flush dirty filesystem buffers before acting."
    };
    (drop_caches) => {
        "Linux vm.drop_caches level (0 none, 1 pagecache, 2 dentries/inodes, 3 all)."
    };
    (compact) => {
        "Trigger Linux vm.compact_memory after dropping caches."
    };
    (reclaimed_kib) => {
        "Observed increase in available guest RAM in KiB."
    };
    (available_after_kib) => {
        "Available guest RAM in KiB after reclaim."
    };
    (host_unix_ns) => {
        "Host wall clock in Unix nanoseconds."
    };
    (guest_unix_ns) => {
        "Guest wall clock in Unix nanoseconds after synchronization."
    };
    (tag) => {
        "Virtiofs mount tag."
    };
    (guest_path) => {
        "Absolute guest filesystem path."
    };
    (readonly) => {
        "True when the mount must be read-only."
    };
    (mtu) => {
        "Network interface MTU in bytes (576..=65535)."
    };
    (nameservers) => {
        "Ordered list of DNS nameserver IP addresses."
    };
    (search_domains) => {
        "Ordered list of DNS search domains."
    };
    (binfmt_path) => {
        "Absolute guest path to the Rosetta x86_64 translator binary."
    };
    (expected_token) => {
        "Expected guest owner token value."
    };
    (detail) => {
        "Short bounded bootstrap status detail."
    };
    (kind) => {
        "Container runtime daemon kind."
    };
    (socket_path) => {
        "Absolute guest Unix socket path for the daemon."
    };
    (data_root) => {
        "Absolute guest state/data root directory for the daemon."
    };
    (args) => {
        "Additional discrete command-line arguments for the daemon."
    };
    (timeout_ms) => {
        "Graceful quiesce wait budget in milliseconds."
    };
    (state) => {
        "Observed daemon lifecycle state."
    };
    (pid) => {
        "Observed guest daemon PID (0 when stopped)."
    };
    (vsock_port) => {
        "Vsock port number (1..=u32::MAX-1)."
    };
    (mode) => {
        "Unix socket file permission bits (0o600..=0o770, never world-accessible)."
    };
    (mount_tag) => {
        "Virtiofs mount tag whose dentries should be revalidated."
    };
    (paths) => {
        "Relative paths under the mount root to invalidate (no '..' or NUL)."
    };
    (count) => {
        "Number of paths successfully revalidated/invalidated."
    };
    (device) => {
        "Absolute guest block device path (e.g. /dev/vda)."
    };
    (fstype) => {
        "Allowlisted block filesystem type (erofs, ext4, xfs, squashfs, iso9660)."
    };
    (id) => {
        "Bounded container execution identifier ([a-zA-Z0-9_-]{1,64})."
    };
    (erofs_devices) => {
        "Topmost-first ordered list of guest virtio-blk EROFS devices (/dev/vd[a-z]); index 0 is the highest OverlayFS lowerdir layer and the last entry is the base layer."
    };
    (workdir) => {
        "Absolute container working directory inside the merged rootfs."
    };
    (memory_max_bytes) => {
        "Optional cgroup v2 memory.max limit in bytes."
    };
    (max_output_bytes) => {
        "Maximum captured bytes per stdout/stderr stream."
    };
    (exit_code) => {
        "Observed container process exit code."
    };
    (stdout) => {
        "Bounded captured UTF-8 container standard output."
    };
    (stderr) => {
        "Bounded captured UTF-8 container standard error."
    };
    (erofs_mount_us) => {
        "Elapsed microseconds spent mounting EROFS block layers."
    };
    (overlay_mount_us) => {
        "Elapsed microseconds spent mounting tmpfs/OverlayFS rootfs."
    };
    (exec_us) => {
        "Elapsed microseconds spent running the isolated container process."
    };
    (total_us) => {
        "Total elapsed microseconds for the container run including cleanup."
    };
    (compact_memory) => {
        "Trigger Linux vm.compact_memory after dropping caches."
    };
    (before_available_kb) => {
        "Guest MemAvailable in KiB before trimming."
    };
    (after_available_kb) => {
        "Guest MemAvailable in KiB after trimming."
    };
    (before_cached_kb) => {
        "Guest Cached memory in KiB before trimming."
    };
    (after_cached_kb) => {
        "Guest Cached memory in KiB after trimming."
    };
    (elapsed_us) => {
        "Elapsed microseconds spent performing the operation."
    };
    (memory_max_mib) => {
        "Optional cgroup v2 memory.max limit in MiB (0 means unlimited)."
    };
    (start_us) => {
        "Total elapsed microseconds spent starting the persistent container."
    };
    (containers) => {
        "Bounded list of persistent managed container summaries (max 64)."
    };
    (frozen) => {
        "True when the container cgroup is frozen after the operation."
    };
    (grace_ms) => {
        "Graceful SIGTERM wait budget in milliseconds before SIGKILL (0..=60000)."
    };
    (stop_us) => {
        "Elapsed microseconds spent stopping and cleaning up the container."
    };
    (kill_timeout_ms) => {
        "Milliseconds spent waiting for PID 1 before a confirmed escalation, if any."
    };
    (guest_port) => {
        "Guest loopback TCP port (1..=65535)."
    };
    (active) => {
        "True when the vsock-to-loopback TCP forwarder is actively listening."
    };
    (stopped) => {
        "True when an active vsock-to-loopback TCP forwarder was stopped."
    };
    (generation) => {
        "Monotonic, strictly positive boot-scoped container generation (>= 1)."
    };
    (exited) => {
        "True when the requested container generation exited before the wait timeout."
    };
    (wait_us) => {
        "Elapsed microseconds spent waiting for container exit or readiness."
    };
    (interval_ms) => {
        "Delay between failed in-guest container health probes in milliseconds (10..=1000)."
    };
    (probe_timeout_ms) => {
        "Maximum runtime of one in-guest health probe invocation in milliseconds (50..=5000)."
    };
    (ready) => {
        "True when the health probe exited 0 while the requested container generation remained live."
    };
    (container_exited) => {
        "True when the requested container generation exited before passing the health probe."
    };
    (attempts) => {
        "Number of in-guest health probe invocations executed during this wait slice."
    };
    (init) => {
        "When true, run a minimal PID-1 init inside the container PID namespace that forwards termination signals to the workload child and reaps orphaned zombies."
    };
    (mounts) => {
        "Bounded list of per-container directory bind mounts from mounted guest shares/volumes into the container rootfs (max 32, unique targets)."
    };
    (user) => {
        "Optional non-root container user specification (\"\", \"<uid|name>\", or \"<uid|name>:<gid|group>\"); empty uses hardened default 65534:65534."
    };
    (hosts) => {
        "Bounded list of loopback /etc/hosts service aliases injected into the container rootfs (max 64, unique)."
    };
    (tail_lines) => {
        "Maximum trailing newline-delimited lines to return per stream (0..=10000; 0 means bounded only by max_bytes)."
    };
    (max_bytes) => {
        "Maximum combined stdout + stderr bytes to return in one ContainerLogsResult frame."
    };
    (stdout_truncated) => {
        "True when older stdout bytes were evicted from the bounded ring buffer or trimmed by tail/byte limits."
    };
    (stderr_truncated) => {
        "True when older stderr bytes were evicted from the bounded ring buffer or trimmed by tail/byte limits."
    };
    (stdout_dropped_bytes) => {
        "Total stdout bytes evicted from the container's bounded in-guest log ring buffer."
    };
    (stderr_dropped_bytes) => {
        "Total stderr bytes evicted from the container's bounded in-guest log ring buffer."
    };
    (one_off) => {
        "Use a disposable writable layer and the source service's bind mounts."
    };
    (cols) => {
        "Terminal width in cells. Zero with zero rows selects pipes."
    };
    (rows) => {
        "Terminal height in cells. Zero with zero columns selects pipes."
    };
    (timed_out) => {
        "True when the guest enforced the configured probe timeout (distinct from an application explicitly exiting with code 124)."
    };
}
macro_rules! messages {
    ($name:ident, $family:literal; $( $(#[$doc:meta])* $tag:literal => $variant:ident { $( $field:ident : $codec:ty ),* } ),+ $(,)?) => {
        #[derive(Clone,PartialEq,Eq)]
        #[doc=concat!(stringify!($name), " messages in the guest protocol.")]
        pub enum $name { $( $(#[$doc])* $variant { $( #[doc=field_doc!($field)] $field: <$codec as Field>::Value ),* } ),+ }
        impl std::fmt::Debug for $name {
            fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
                f.write_str(match self { $(Self::$variant {..} => stringify!($variant)),+ })
            }
        }
        impl private::Sealed for $name {}
        impl Message for $name {
            fn encode(&self,w:&mut Vec<u8>,channel:u32,end:bool)->Result<(),Error>{
                match self {$(Self::$variant { $($field),* } => {
                    put(w,&[$family,$tag,u8::from(end)])?; put(w,&channel.to_be_bytes())?;
                    $(<$codec>::write(w,$field)?;)*
                }),+} Ok(())
            }
            fn decode(r:&mut &[u8])->Result<Frame<Self>,Error>{
                if take(r,1)? != [$family] {return Err(Error::Invalid)}
                let opcode=take(r,1)?[0]; let end=Flag::read(r)?; let channel=U32::read(r)?;
                let message=match opcode { $($tag => Self::$variant { $($field:<$codec>::read(r)?),* }),+, _=>return Err(Error::Invalid) }; Ok(Frame{channel,end,message})
            }
        }
    }
}
messages!(Request,1;
    /// Offer an inclusive range of supported schema versions.
    1=>Hello{min:U16,max:U16,capabilities:U64},
    /// Read guest identity and operating-system facts.
    2=>Facts{},
    /// Reserve a handle and launch argv in cwd with explicit env and initial stdin.
    3=>Start{handle:Execution,argv:Arguments,env:Environment,cwd:Directory,stdin:StartStdin},
    /// Read the retained process outcome.
    4=>Inspect{handle:Execution},
    /// Deliver a signal to the owned child.
    5=>Signal{handle:Execution,signal:SignalCode},
    /// Read one stream starting at a byte offset.
    6=>Output{handle:Execution,stream:StreamCode,offset:U64},
    /// Discard a recorded result and retire the ID under the incarnation watermark.
    7=>Release{handle:Execution},
    /// List all unreleased handles owned by this agent.
    8=>List{},
    /// Read guest memory and PSI telemetry (v2, requires `CAP_MEMORY`).
    9=>MemoryStats{},
    /// Reclaim guest page cache and slab memory (v2, requires `CAP_MEMORY`).
    10=>MemoryReclaim{sync_first:Flag,drop_caches:DropCaches,compact:Flag},
    /// Flush buffers and initiate graceful guest-agent shutdown (v2, requires `CAP_POWER`).
    11=>Shutdown{sync_first:Flag},
    /// Synchronize guest `CLOCK_REALTIME` to host Unix nanoseconds (v2, requires `CAP_POWER`).
    12=>SyncClock{host_unix_ns:U64},
    /// Mount a virtiofs share at `guest_path` (v2, requires `CAP_BOOTSTRAP`).
    13=>ConfigureMount{tag:MountTag,guest_path:Directory,readonly:Flag},
    /// Configure guest network MTU and `/etc/resolv.conf` (v2, requires `CAP_BOOTSTRAP`).
    14=>ConfigureNetwork{mtu:Mtu,nameservers:Nameservers,search_domains:SearchDomains},
    /// Register Rosetta x86_64 ELF translation via `binfmt_misc` (v2, requires `CAP_BOOTSTRAP`).
    15=>EnableRosetta{binfmt_path:BinfmtPath},
    /// Verify the guest owner token matches `expected_token` (v2, requires `CAP_BOOTSTRAP`).
    16=>VerifyOwner{expected_token:OwnerToken},
    /// Start a managed container runtime daemon without a shell (v2, requires `CAP_DAEMON`).
    17=>DaemonStart{kind:DaemonKindCode,socket_path:Directory,data_root:Directory,args:DaemonArgs},
    /// Query lifecycle state and PID of a managed daemon (v2, requires `CAP_DAEMON`).
    18=>DaemonStatus{kind:DaemonKindCode},
    /// Gracefully stop and quiesce a managed daemon (v2, requires `CAP_DAEMON`).
    19=>DaemonQuiesce{kind:DaemonKindCode,timeout_ms:U32},
    /// Expose a guest Unix socket to the host over a vsock port (v2, requires `CAP_SOCKETS`).
    20=>ExposeUnixSocket{guest_path:Directory,vsock_port:VsockPort,mode:FileMode},
    /// Mount a host vsock service as a guest Unix socket with exact mode (v2, requires `CAP_SOCKETS`).
    21=>MountUnixSocket{guest_path:Directory,vsock_port:VsockPort,mode:FileMode},
    /// Stop and remove a bridged Unix socket (v2, requires `CAP_SOCKETS`).
    22=>RemoveSocket{guest_path:Directory},
    /// Revalidate/invalidate guest dentries for changed paths under a mount (v2, requires `CAP_FS_NOTIFY`).
    23=>InvalidatePaths{mount_tag:MountTag,paths:PathList},
    /// Mount a virtio-blk disk device at `guest_path` with `fstype` (v2, requires `CAP_BOOTSTRAP`).
    24=>MountDisk{device:BlockDevice,guest_path:Directory,fstype:FsType,readonly:Flag},
    /// Execute an isolated OCI container directly inside the guest on EROFS + OverlayFS (v2, requires `CAP_CONTAINER`).
    25=>ContainerRun{id:ContainerId,erofs_devices:ErofsDeviceList,argv:Arguments,env:ContainerEnv,workdir:ContainerWorkdir,memory_max_bytes:OptU64,timeout_ms:ContainerTimeoutMs,max_output_bytes:MaxOutputBytes},
    /// Trim guest page cache and compact memory, reporting before/after memory stats and elapsed microseconds (v2, requires `CAP_MEMORY`).
    26=>MemoryTrim{drop_caches:Flag,compact_memory:Flag},
    /// Start a persistent isolated container on EROFS + OverlayFS (v2, requires `CAP_CONTAINER`).
    27=>ContainerStart{id:ContainerId,erofs_devices:ErofsDeviceList,argv:Arguments,env:ContainerEnv,workdir:ContainerWorkdir,memory_max_mib:U32},
    /// Execute a command inside a running persistent container via `setns` (v2, requires `CAP_CONTAINER`;
    /// empty `workdir` inherits the container's configured working directory and requires `CAP_CONTAINER_CONFIG`).
    28=>ContainerExec{id:ContainerId,argv:Arguments,env:ContainerEnv,workdir:ContainerExecWorkdir,timeout_ms:ContainerTimeoutMs,max_output_bytes:MaxOutputBytes},
    /// List persistent managed containers and their live status/memory usage (v2, requires `CAP_CONTAINER`).
    29=>ContainerPs{},
    /// Freeze a running persistent container via cgroup v2 `cgroup.freeze` (v2, requires `CAP_CONTAINER`).
    30=>ContainerFreeze{id:ContainerId},
    /// Thaw a frozen persistent container via cgroup v2 `cgroup.freeze` (v2, requires `CAP_CONTAINER`).
    31=>ContainerThaw{id:ContainerId},
    /// Gracefully stop and clean up a persistent container (v2, requires `CAP_CONTAINER`).
    32=>ContainerStop{id:ContainerId,grace_ms:ContainerGraceMs},
    /// Forward host connections on `AF_VSOCK` `vsock_port` to guest `127.0.0.1:guest_port` (v2, requires `CAP_SOCKETS`).
    33=>TcpForwardStart{vsock_port:ForwardVsockPort,guest_port:TcpPort},
    /// Stop an active `AF_VSOCK`-to-loopback TCP forwarder (v2, requires `CAP_SOCKETS`).
    34=>TcpForwardStop{vsock_port:ForwardVsockPort},
    /// Gracefully stop a persistent container while retaining its writable overlay upper layer
    /// for the next `ContainerStart` of the same ID (v2, requires `CAP_CONTAINER | CAP_CONTAINER_PERSIST`).
    35=>ContainerStopKeepState{id:ContainerId,grace_ms:ContainerGraceMs},
    /// Start a persistent isolated container on EROFS + OverlayFS and return its monotonic
    /// boot-scoped generation identifier (v2, requires `CAP_CONTAINER | CAP_CONTAINER_WAIT`).
    36=>ContainerStartGen{id:ContainerId,erofs_devices:ErofsDeviceList,argv:Arguments,env:ContainerEnv,workdir:ContainerWorkdir,memory_max_mib:U32},
    /// Block up to `timeout_ms` until container `(id, generation)` exits (v2, requires `CAP_CONTAINER | CAP_CONTAINER_WAIT`).
    37=>ContainerWait{id:ContainerId,generation:ContainerGeneration,timeout_ms:ContainerWaitTimeoutMs},
    /// Gracefully stop and clean up a persistent container using an allowlisted OCI stop signal
    /// (v2, requires `CAP_CONTAINER | CAP_CONTAINER_STOP_SIGNAL`).
    38=>ContainerStopWithSignal{id:ContainerId,grace_ms:ContainerGraceMs,signal:ContainerStopSignalCode},
    /// Gracefully stop a persistent container using an allowlisted OCI stop signal while retaining
    /// its writable overlay upper layer (v2, requires `CAP_CONTAINER | CAP_CONTAINER_PERSIST | CAP_CONTAINER_STOP_SIGNAL`).
    39=>ContainerStopKeepStateWithSignal{id:ContainerId,grace_ms:ContainerGraceMs,signal:ContainerStopSignalCode},
    /// Poll a container health probe in-guest for `(id, generation)` up to `timeout_ms`, waking
    /// immediately on container exit or shutdown (v2, requires `CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_WAIT_READY`).
    40=>ContainerWaitReady{id:ContainerId,generation:ContainerGeneration,argv:Arguments,env:ContainerEnv,workdir:ContainerWorkdir,timeout_ms:ContainerWaitTimeoutMs,interval_ms:ContainerHealthIntervalMs,probe_timeout_ms:ContainerHealthProbeTimeoutMs},
    /// Start a persistent isolated container on EROFS + OverlayFS with optional built-in PID-1
    /// init signal forwarding and zombie reaping, returning its monotonic boot-scoped generation
    /// (v2, requires `CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_INIT`).
    41=>ContainerStartInit{id:ContainerId,erofs_devices:ErofsDeviceList,argv:Arguments,env:ContainerEnv,workdir:ContainerWorkdir,memory_max_mib:U32,init:Flag},
    /// Start a persistent isolated container on EROFS + OverlayFS with optional built-in PID-1
    /// init shim and per-container directory bind mounts from mounted guest shares/volumes into
    /// the container rootfs, returning its monotonic boot-scoped generation (v2, requires
    /// `CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_MOUNTS`, plus `CAP_CONTAINER_INIT`
    /// when `init` is `true`).
    42=>ContainerStartWithMounts{id:ContainerId,erofs_devices:ErofsDeviceList,argv:Arguments,env:ContainerEnv,workdir:ContainerWorkdir,memory_max_mib:U32,init:Flag,mounts:ContainerBindMountList},
    /// Start a persistent isolated container on EROFS + OverlayFS with optional PID-1 init shim,
    /// per-container directory bind mounts, optional non-root `user`, and loopback `/etc/hosts`
    /// service aliases (`hosts`), returning its monotonic boot-scoped generation (v2, requires
    /// `CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_CONFIG`, plus `CAP_CONTAINER_INIT`
    /// when `init` is `true` and `CAP_CONTAINER_MOUNTS` when `mounts` is non-empty).
    43=>ContainerStartV2{id:ContainerId,erofs_devices:ErofsDeviceList,argv:Arguments,env:ContainerEnv,workdir:ContainerWorkdir,memory_max_mib:U32,init:Flag,mounts:ContainerBindMountList,user:ContainerUser,hosts:ContainerHostList},
    /// Query bounded recent stdout and stderr logs for a managed persistent container (running or
    /// exited, v2, requires `CAP_CONTAINER | CAP_CONTAINER_LOGS`).
    44=>ContainerLogs{id:ContainerId,tail_lines:ContainerLogTailLines,max_bytes:ContainerLogMaxBytes},
    /// Execute one generation-bound single-shot container health probe inside `(id, generation)`
    /// with explicit timeout classification and zero stdout/stderr exposure (v2, requires
    /// `CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING`).
    45=>ContainerHealthProbe{id:ContainerId,generation:ContainerGeneration,argv:Arguments,env:ContainerEnv,workdir:ContainerExecWorkdir,timeout_ms:ContainerTimeoutMs},
    /// Reserve this connection for one command. No workload starts yet.
    46=>ContainerAttach{id:ContainerId,pid:U32,one_off:Flag},
    /// Stop with an explicit guest escalation report (v2, negotiated separately).
    47=>ContainerStopReport{id:ContainerId,grace_ms:ContainerGraceMs,signal:ContainerStopSignalCode}
);
messages!(Response,2;
    /// Selected version and identities for this connection.
    1=>Welcome{version:U16,capabilities:U64,max_frame:FrameSize,max_jobs:Jobs,output_retention:Retention,boot:Uuid,incarnation:Uuid},
    /// Architecture, kernel release, agent package version, UTC milliseconds and identities.
    2=>Facts{arch:Text<64>,kernel:Text<256>,agent_version:Text<64>,unix_ms:U64,boot:Uuid,incarnation:Uuid},
    /// No record in the current incarnation at the moment of inspection.
    3=>Absent{},
    /// An owned process has no observed terminal result yet.
    4=>Running{},
    /// The reserved command failed to spawn.
    5=>SpawnFailed{},
    /// The result has been released; the ID cannot start another command.
    6=>Released{},
    /// Process terminated with its normal exit code.
    7=>Exited{code:ExitCode},
    /// Process terminated by a Linux signal number.
    8=>Signaled{signal:SignalNumber},
    /// Retained bytes at requested offset, end-of-pipe indicator and loss indicator.
    9=>Output{start_offset:U64,bytes:Bytes,eof:Flag,truncated:Flag},
    /// The requested effect was accepted.
    10=>Ack{},
    /// The execution belongs to another incarnation or its outcome is uncertain.
    11=>Unknown{},
    /// State or ID conflicts with the request.
    12=>Conflict{},
    /// Agent capacity exhausted.
    13=>Full{},
    /// Invalid request or incompatible handshake.
    14=>Invalid{},
    /// Current unreleased handles, suitable for reconnect reconciliation.
    15=>Handles{handles:Inventory},
    /// Guest memory usage and fixed-point PSI averages (v2, `CAP_MEMORY`).
    16=>MemoryStats{total_kib:U64,available_kib:U64,free_kib:U64,buffers_kib:U64,cached_kib:U64,reclaimable_kib:U64,psi_some_avg10_x100:PsiPercent,psi_full_avg10_x100:PsiPercent},
    /// Guest memory reclaim outcome (v2, `CAP_MEMORY`).
    17=>MemoryReclaimed{reclaimed_kib:U64,available_after_kib:U64},
    /// Guest agent accepted shutdown and is exiting gracefully (v2, `CAP_POWER`).
    18=>ShuttingDown{},
    /// Guest `CLOCK_REALTIME` value after synchronization (v2, `CAP_POWER`).
    19=>ClockSynced{guest_unix_ns:U64},
    /// Guest bootstrap configuration step succeeded (v2, `CAP_BOOTSTRAP`).
    20=>BootstrapOk{detail:Text<128>},
    /// Observed daemon lifecycle state and PID (v2, `CAP_DAEMON`).
    21=>DaemonState{state:DaemonLifecycleCode,pid:U32},
    /// Guest Unix socket bridge is active with exact validated mode (v2, `CAP_SOCKETS`).
    22=>SocketReady{guest_path:Directory,mode:FileMode},
    /// Guest dentry invalidation count (v2, `CAP_FS_NOTIFY`).
    23=>Invalidated{count:U32},
    /// Direct container execution outcome with granular stage timings (v2, `CAP_CONTAINER`).
    24=>ContainerRunResult{id:ContainerId,exit_code:ContainerExitCode,stdout:ContainerOutput,stderr:ContainerOutput,erofs_mount_us:U64,overlay_mount_us:U64,exec_us:U64,total_us:U64},
    /// Guest memory trim outcome with before/after memory stats and elapsed time (v2, `CAP_MEMORY`).
    25=>MemoryTrimResult{before_available_kb:U64,after_available_kb:U64,before_cached_kb:U64,after_cached_kb:U64,elapsed_us:U64},
    /// Persistent container started and running in its isolated namespaces (v2, `CAP_CONTAINER`).
    26=>ContainerStarted{id:ContainerId,pid:U32,erofs_mount_us:U64,overlay_mount_us:U64,start_us:U64},
    /// Result of executing a command inside a running persistent container via `setns` (v2, `CAP_CONTAINER`).
    27=>ContainerExecResult{exit_code:ContainerExitCode,stdout:ContainerOutputBytes,stderr:ContainerOutputBytes,exec_us:U64},
    /// Current inventory of persistent managed containers (v2, `CAP_CONTAINER`).
    28=>ContainerPsResult{containers:ContainerSummaryList},
    /// Persistent container cgroup v2 freeze outcome (v2, `CAP_CONTAINER`).
    29=>ContainerFreezeResult{id:ContainerId,frozen:Flag,elapsed_us:U64},
    /// Persistent container cgroup v2 thaw outcome (v2, `CAP_CONTAINER`).
    30=>ContainerThawResult{id:ContainerId,frozen:Flag,elapsed_us:U64},
    /// Persistent container stop and cleanup outcome (v2, `CAP_CONTAINER`).
    31=>ContainerStopped{id:ContainerId,exit_code:ContainerExitCode,stop_us:U64},
    /// Active `AF_VSOCK`-to-loopback TCP forwarder status (v2, `CAP_SOCKETS`).
    32=>TcpForwardStarted{vsock_port:ForwardVsockPort,guest_port:TcpPort,active:Flag},
    /// Stopped `AF_VSOCK`-to-loopback TCP forwarder status (v2, `CAP_SOCKETS`).
    33=>TcpForwardStopped{vsock_port:ForwardVsockPort,stopped:Flag},
    /// Persistent container started with monotonic boot-scoped generation (v2, `CAP_CONTAINER | CAP_CONTAINER_WAIT`).
    34=>ContainerStartedGen{id:ContainerId,pid:U32,generation:ContainerGeneration,erofs_mount_us:U64,overlay_mount_us:U64,start_us:U64},
    /// Outcome of a bounded generation-bound container exit wait (v2, `CAP_CONTAINER | CAP_CONTAINER_WAIT`).
    35=>ContainerWaitResult{id:ContainerId,generation:ContainerGeneration,exited:Flag,exit_code:ContainerExitCode,wait_us:U64},
    /// Outcome of a bounded generation-bound in-guest container readiness wait (v2, `CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_WAIT_READY`).
    36=>ContainerWaitReadyResult{id:ContainerId,generation:ContainerGeneration,ready:Flag,container_exited:Flag,exit_code:ContainerExitCode,attempts:U32,wait_us:U64},
    /// Bounded recent stdout and stderr log snapshot for a managed persistent container (v2, `CAP_CONTAINER | CAP_CONTAINER_LOGS`).
    37=>ContainerLogsResult{id:ContainerId,stdout:ContainerOutputBytes,stderr:ContainerOutputBytes,stdout_truncated:Flag,stderr_truncated:Flag,stdout_dropped_bytes:U64,stderr_dropped_bytes:U64},
    /// Outcome of one generation-bound single-shot container health probe without stdout/stderr
    /// exposure (v2, `CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING`).
    38=>ContainerHealthProbeResult{id:ContainerId,generation:ContainerGeneration,exit_code:ContainerExitCode,timed_out:Flag,container_exited:Flag,exec_us:U64},
    /// The next frame must launch exactly once against this generation.
    39=>ContainerAttached{id:ContainerId,pid:U32,generation:ContainerGeneration},
    /// Grace wait excludes cleanup. Absent unless the guest observed and escalated a timeout.
    40=>ContainerStopReported{id:ContainerId,exit_code:ContainerExitCode,stop_us:U64,kill_timeout_ms:OptU64}
);

// After ContainerAttached the connection carries only these messages, each
// with channel zero and end=true. EOF is cancellation, not a stdin close.
messages!(AttachInput,3;
    /// The first and only command. Never send before admission.
    1=>Launch{generation:ContainerGeneration,argv:Arguments,env:ContainerEnv,workdir:ContainerExecWorkdir,cols:U16,rows:U16},
    /// Binary standard input.
    2=>Data{bytes:Bytes},
    /// Close standard input while continuing to receive output.
    3=>Eof{},
    /// Apply a new window size to the guest terminal.
    4=>Resize{cols:U16,rows:U16},
    /// Terminate and reap this command.
    5=>Cancel{}
);

messages!(AttachOutput,4;
    /// Binary output. A terminal has one combined stream.
    1=>Data{stream:StreamCode,bytes:Bytes},
    /// Final frame, after output and cleanup.
    2=>Exit{exit_code:ContainerExitCode},
    /// Execution or cleanup failed. No diagnostic contains launch data.
    3=>Failed{}
);

impl Request {
    /// Capability bit required to send or accept this request (`0` for base v1 requests).
    pub const fn required_capability(&self) -> u64 {
        match self {
            Self::Hello { .. }
            | Self::Facts {}
            | Self::Start { .. }
            | Self::Inspect { .. }
            | Self::Signal { .. }
            | Self::Output { .. }
            | Self::Release { .. }
            | Self::List {} => 0,
            Self::MemoryStats {} | Self::MemoryReclaim { .. } | Self::MemoryTrim { .. } => {
                CAP_MEMORY
            }
            Self::Shutdown { .. } | Self::SyncClock { .. } => CAP_POWER,
            Self::ConfigureMount { .. }
            | Self::MountDisk { .. }
            | Self::ConfigureNetwork { .. }
            | Self::EnableRosetta { .. }
            | Self::VerifyOwner { .. } => CAP_BOOTSTRAP,
            Self::DaemonStart { .. } | Self::DaemonStatus { .. } | Self::DaemonQuiesce { .. } => {
                CAP_DAEMON
            }
            Self::ExposeUnixSocket { .. }
            | Self::MountUnixSocket { .. }
            | Self::RemoveSocket { .. }
            | Self::TcpForwardStart { .. }
            | Self::TcpForwardStop { .. } => CAP_SOCKETS,
            Self::InvalidatePaths { .. } => CAP_FS_NOTIFY,
            Self::ContainerRun { .. }
            | Self::ContainerStart { .. }
            | Self::ContainerPs {}
            | Self::ContainerFreeze { .. }
            | Self::ContainerThaw { .. }
            | Self::ContainerStop { .. } => CAP_CONTAINER,
            Self::ContainerExec { workdir, .. } => {
                if workdir.is_empty() {
                    CAP_CONTAINER | CAP_CONTAINER_CONFIG
                } else {
                    CAP_CONTAINER
                }
            }
            Self::ContainerStopKeepState { .. } => CAP_CONTAINER | CAP_CONTAINER_PERSIST,
            Self::ContainerStartGen { .. } | Self::ContainerWait { .. } => {
                CAP_CONTAINER | CAP_CONTAINER_WAIT
            }
            Self::ContainerStopWithSignal { .. } => CAP_CONTAINER | CAP_CONTAINER_STOP_SIGNAL,
            Self::ContainerStopReport { .. } => {
                CAP_CONTAINER | CAP_CONTAINER_STOP_SIGNAL | CAP_CONTAINER_STOP_REPORT
            }
            Self::ContainerStopKeepStateWithSignal { .. } => {
                CAP_CONTAINER | CAP_CONTAINER_PERSIST | CAP_CONTAINER_STOP_SIGNAL
            }
            Self::ContainerWaitReady { .. } => {
                CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_WAIT_READY
            }
            Self::ContainerStartInit { .. } => {
                CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_INIT
            }
            Self::ContainerStartWithMounts { init, .. } => {
                let mut caps = CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_MOUNTS;
                if *init {
                    caps |= CAP_CONTAINER_INIT;
                }
                caps
            }
            Self::ContainerStartV2 { init, mounts, .. } => {
                let mut caps = CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_CONFIG;
                if *init {
                    caps |= CAP_CONTAINER_INIT;
                }
                if !mounts.is_empty() {
                    caps |= CAP_CONTAINER_MOUNTS;
                }
                caps
            }
            Self::ContainerLogs { .. } => CAP_CONTAINER | CAP_CONTAINER_LOGS,
            Self::ContainerAttach { .. } => {
                CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_ATTACH
            }
            Self::ContainerHealthProbe { .. } => {
                CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING
            }
        }
    }
}

/// Read one complete frame, distinguishing stream EOF from a truncated message.
pub fn read_frame<T: Message>(mut stream: impl Read) -> Result<Frame<T>, Error> {
    let mut prefix = [0; 4];
    loop {
        match stream.read(&mut prefix[..1]) {
            Ok(0) => return Err(Error::Closed),
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    stream.read_exact(&mut prefix[1..])?;
    let n = u32::from_be_bytes(prefix) as usize;
    if !(7..=MAX_FRAME).contains(&n) {
        return Err(Error::Size);
    }
    let mut buf = vec![0; n];
    stream.read_exact(&mut buf)?;
    let mut rest = &buf[..];
    let value = T::decode(&mut rest)?;
    if !rest.is_empty() {
        return Err(Error::Invalid);
    }
    Ok(value)
}
/// Validate and write a routed frame. Invalid input never produces a partial frame.
pub fn write_frame<T: Message>(
    stream: impl Write,
    channel: u32,
    end: bool,
    value: &T,
) -> Result<(), Error> {
    write_frame_limited(stream, channel, end, value, MAX_FRAME)
}

/// Apply the peer's negotiated aggregate limit before writing to the socket.
pub fn write_frame_limited<T: Message>(
    mut stream: impl Write,
    channel: u32,
    end: bool,
    value: &T,
    limit: usize,
) -> Result<(), Error> {
    let mut buf = Vec::new();
    value.encode(&mut buf, channel, end)?;
    if buf.len() > limit {
        return Err(Error::Size);
    }
    stream.write_all(&(buf.len() as u32).to_be_bytes())?;
    stream.write_all(&buf)?;
    Ok(())
}

#[cfg(unix)]
pub mod attach;
#[cfg(unix)]
pub mod client;
#[cfg(unix)]
pub mod stack_sockets;
