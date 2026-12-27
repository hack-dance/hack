//! Synchronous command exchanges on a negotiated Unix stream.
use super::*;
use std::{
    io,
    os::{fd::AsRawFd, unix::net::UnixStream},
    time::{Duration, Instant},
};

/// Poll-based adapter with one absolute deadline and no socket option changes.
pub struct Exchange<'a> {
    /// Connected socket owned by the caller.
    pub stream: &'a UnixStream,
    /// Last instant at which an operation may begin.
    pub deadline: Instant,
}
impl Exchange<'_> {
    fn transfer(&self, events: i16, op: impl Fn() -> isize) -> io::Result<usize> {
        loop {
            let remaining = self
                .deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .ok_or(io::ErrorKind::TimedOut)?;
            let mut fd = libc::pollfd {
                fd: self.stream.as_raw_fd(),
                events,
                revents: 0,
            };
            let ms = remaining
                .as_nanos()
                .div_ceil(1_000_000)
                .min(i32::MAX as u128) as i32;
            // SAFETY: the live stream owns fd and the single-element poll array.
            let ready = unsafe { libc::poll(&mut fd, 1, ms) };
            if ready == 0 {
                continue;
            }
            if ready < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            // HUP can coexist with readable bytes. recv decides EOF.
            if Instant::now() >= self.deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let n = op();
            if n >= 0 {
                return Ok(n as usize);
            }
            let err = io::Error::last_os_error();
            if !matches!(
                err.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            ) {
                return Err(err);
            }
        }
    }
}
impl Read for Exchange<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        let ptr = b.as_mut_ptr();
        // SAFETY: b remains exclusively borrowed throughout the recv call.
        self.transfer(libc::POLLIN, || unsafe {
            libc::recv(
                self.stream.as_raw_fd(),
                ptr.cast(),
                b.len(),
                libc::MSG_DONTWAIT,
            )
        })
    }
}
impl Write for Exchange<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        // Darwin can block on a large Unix socket send despite MSG_DONTWAIT.
        // A single writer can use the space guaranteed by POLLOUT.
        #[cfg(target_vendor = "apple")]
        let b = {
            let mut low: libc::c_int = 0;
            let mut len = std::mem::size_of_val(&low) as libc::socklen_t;
            // SAFETY: the live socket and both out-parameters remain valid.
            let status = unsafe {
                libc::getsockopt(
                    self.stream.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDLOWAT,
                    (&mut low as *mut libc::c_int).cast(),
                    &mut len,
                )
            };
            let limit = if status == 0 { low.max(1) as usize } else { 1 };
            &b[..b.len().min(limit)]
        };
        // SAFETY: b is readable and the stream lives through send.
        self.transfer(libc::POLLOUT, || unsafe {
            libc::send(
                self.stream.as_raw_fd(),
                b.as_ptr().cast(),
                b.len(),
                libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
            )
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Guest memory telemetry returned by `Session::memory_stats`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryStats {
    /// Total guest RAM in KiB.
    pub total_kib: u64,
    /// Estimated available guest RAM in KiB.
    pub available_kib: u64,
    /// Unused guest RAM in KiB.
    pub free_kib: u64,
    /// Kernel buffer memory in KiB.
    pub buffers_kib: u64,
    /// Page cache memory in KiB.
    pub cached_kib: u64,
    /// Reclaimable kernel slab memory in KiB.
    pub reclaimable_kib: u64,
    /// 10-second memory PSI `some` average in hundredths of a percent (`0..=10000`).
    pub psi_some_avg10_x100: u32,
    /// 10-second memory PSI `full` average in hundredths of a percent (`0..=10000`).
    pub psi_full_avg10_x100: u32,
}

/// Guest memory reclaim outcome returned by `Session::memory_reclaim`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryReclaimed {
    /// Observed increase in available guest RAM in KiB.
    pub reclaimed_kib: u64,
    /// Available guest RAM in KiB after reclaim.
    pub available_after_kib: u64,
}

/// Managed guest daemon state returned by `Session::daemon_*` methods (`CAP_DAEMON`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DaemonState {
    /// Current lifecycle state of the managed daemon.
    pub state: DaemonLifecycle,
    /// Daemon process identifier (`0` when [`DaemonLifecycle::Stopped`]).
    pub pid: u32,
}

/// Active guest Unix socket bridge metadata returned by `Session::expose_unix_socket`
/// and `Session::mount_unix_socket` (`CAP_SOCKETS`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SocketReady {
    /// Absolute guest Unix socket path.
    pub guest_path: String,
    /// Enforced Unix permission bits (`0o600..=0o770`, never world-accessible).
    pub mode: u32,
}

/// Parameters for executing an isolated container directly inside the guest (`CAP_CONTAINER`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerRunSpec {
    /// Bounded container execution identifier (`[a-zA-Z0-9_-]{1,64}`).
    pub id: String,
    /// Topmost-first ordered list of guest virtio-blk EROFS devices (`/dev/vd[a-z]`).
    /// `erofs_devices[0]` is mounted as the highest OverlayFS `lowerdir` layer (taking precedence
    /// over subsequent entries), and the final entry is the base image layer.
    pub erofs_devices: Vec<String>,
    /// Container program and arguments (`argv[0]` required).
    pub argv: Vec<String>,
    /// Container environment variables in `KEY=VALUE` format.
    pub env: Vec<String>,
    /// Absolute working directory inside the container rootfs.
    pub workdir: String,
    /// Optional cgroup v2 `memory.max` limit in bytes.
    pub memory_max_bytes: Option<u64>,
    /// Execution timeout in milliseconds (`1..=600_000`).
    pub timeout_ms: u32,
    /// Maximum captured bytes per stdout/stderr stream.
    pub max_output_bytes: u32,
}

/// Outcome returned by `Session::container_run` (`CAP_CONTAINER`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerRunResult {
    /// Container execution identifier echoed from the request.
    pub id: String,
    /// Observed exit code (`0..=255` or negative signal/error status).
    pub exit_code: i32,
    /// Bounded captured UTF-8 standard output.
    pub stdout: String,
    /// Bounded captured UTF-8 standard error.
    pub stderr: String,
    /// Microseconds spent mounting EROFS block layers.
    pub erofs_mount_us: u64,
    /// Microseconds spent setting up tmpfs and OverlayFS.
    pub overlay_mount_us: u64,
    /// Microseconds spent running the isolated container process.
    pub exec_us: u64,
    /// Total microseconds spent inside the guest agent including cleanup.
    pub total_us: u64,
}

/// Outcome returned by `Session::memory_trim` (`CAP_MEMORY`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryTrimResult {
    /// Guest `MemAvailable` in KiB before trimming.
    pub before_available_kb: u64,
    /// Guest `MemAvailable` in KiB after trimming.
    pub after_available_kb: u64,
    /// Guest `Cached` memory in KiB before trimming.
    pub before_cached_kb: u64,
    /// Guest `Cached` memory in KiB after trimming.
    pub after_cached_kb: u64,
    /// Elapsed microseconds spent trimming guest memory.
    pub elapsed_us: u64,
}

/// Parameters for starting a persistent isolated container inside the guest (`CAP_CONTAINER`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerStartSpec {
    /// Bounded container identifier (`[a-zA-Z0-9_-]{1,64}`).
    pub id: String,
    /// Topmost-first ordered list of guest virtio-blk EROFS devices (`/dev/vd[a-z]`).
    /// `erofs_devices[0]` is mounted as the highest OverlayFS `lowerdir` layer (taking precedence
    /// over subsequent entries), and the final entry is the base image layer.
    pub erofs_devices: Vec<String>,
    /// Container program and arguments (`argv[0]` required).
    pub argv: Vec<String>,
    /// Container environment variables in `KEY=VALUE` format.
    pub env: Vec<String>,
    /// Absolute working directory inside the container rootfs.
    pub workdir: String,
    /// Optional cgroup v2 `memory.max` limit in MiB (`0` = unlimited).
    pub memory_max_mib: u32,
}

/// Outcome returned by `Session::container_start` (`CAP_CONTAINER`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerStarted {
    /// Container identifier echoed from the request.
    pub id: String,
    /// Container PID 1 in the guest root PID namespace.
    pub pid: u32,
    /// Microseconds spent mounting EROFS block layers.
    pub erofs_mount_us: u64,
    /// Microseconds spent mounting tmpfs and OverlayFS.
    pub overlay_mount_us: u64,
    /// Total elapsed microseconds spent starting the container.
    pub start_us: u64,
}

/// Outcome returned by `Session::container_start_gen` (`CAP_CONTAINER | CAP_CONTAINER_WAIT`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerStartedGen {
    /// Container identifier echoed from the request.
    pub id: String,
    /// Container PID 1 in the guest root PID namespace.
    pub pid: u32,
    /// Monotonic, strictly positive boot-scoped container generation (`>= 1`).
    pub generation: u64,
    /// Microseconds spent mounting EROFS block layers.
    pub erofs_mount_us: u64,
    /// Microseconds spent mounting tmpfs and OverlayFS.
    pub overlay_mount_us: u64,
    /// Total elapsed microseconds spent starting the container.
    pub start_us: u64,
}

/// Outcome returned by `Session::container_wait` (`CAP_CONTAINER | CAP_CONTAINER_WAIT`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContainerWaitOutcome {
    /// The exact `(id, generation)` exited with `exit_code`.
    Exited {
        id: String,
        generation: u64,
        exit_code: i32,
        wait_us: u64,
    },
    /// The container generation remained running through `timeout_ms`.
    TimedOut {
        id: String,
        generation: u64,
        wait_us: u64,
    },
    /// No active container slot exists for `id`.
    Absent,
    /// Slot is starting, stopping, or now belongs to a different generation.
    Conflict,
    /// Guest waiter concurrency limit reached (reserved peer slots protected).
    Full,
    /// Guest agent shutting down or outcome indeterminate.
    Unknown,
}

/// Parameters for generation-bound in-guest container readiness orchestration
/// (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_WAIT_READY`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerWaitReadySpec {
    pub id: String,
    pub generation: u64,
    pub argv: Vec<String>,
    pub env: Vec<String>,
    pub workdir: String,
    /// Aggregate wait window for this RPC slice (`1..=30_000` ms).
    pub timeout_ms: u32,
    /// Delay between consecutive in-guest health probes (`10..=1_000` ms).
    pub interval_ms: u32,
    /// Maximum runtime of a single health probe invocation (`50..=5_000` ms, clamped to remaining).
    pub probe_timeout_ms: u32,
}

/// Outcome returned by `Session::container_wait_ready`
/// (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_WAIT_READY`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContainerWaitReadyOutcome {
    /// Health probe succeeded (`exit_code == 0`) while `(id, generation)` remained live.
    Ready { attempts: u32, wait_us: u64 },
    /// Bounded wait window elapsed without a passing probe while `(id, generation)` remained live.
    TimedOut {
        last_exit_code: i32,
        attempts: u32,
        wait_us: u64,
    },
    /// Container `(id, generation)` exited before passing the health probe.
    ContainerExited {
        exit_code: i32,
        attempts: u32,
        wait_us: u64,
    },
    /// No container with this ID exists.
    Absent,
    /// Generation mismatch, container replaced/stopping/frozen, or agent shutting down.
    Conflict,
    /// Guest waiter admission cap reached; retry with the same generation.
    Full,
    /// Monitor reaper ownership was lost (`Unknown`); readiness cannot be proven.
    Unknown,
}

/// Parameters for one generation-bound single-shot container health probe
/// (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerHealthProbeSpec {
    /// Target persistent container identifier.
    pub id: String,
    /// Monotonic boot-scoped container generation captured at start (`>= 1`).
    pub generation: u64,
    /// Health probe command and arguments (`argv[0]` required).
    pub argv: Vec<String>,
    /// Additional environment variables in `KEY=VALUE` format.
    pub env: Vec<String>,
    /// Absolute working directory inside the container rootfs, or empty to inherit container workdir.
    pub workdir: String,
    /// Single-probe execution timeout in milliseconds (`1..=600_000`).
    pub timeout_ms: u32,
}

/// Outcome returned by `Session::container_health_probe`
/// (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContainerHealthProbeOutcome {
    /// Probe finished while `(id, generation)` remained live. `timed_out` explicitly distinguishes
    /// a guest-enforced probe timeout from an application process exiting with code `124`.
    Completed {
        exit_code: i32,
        timed_out: bool,
        exec_us: u64,
    },
    /// Container `(id, generation)` exited before or during the health probe.
    ContainerExited { exit_code: i32, exec_us: u64 },
    /// No container with this ID exists.
    Absent,
    /// Generation mismatch, container replaced/stopping/frozen, or agent shutting down.
    Conflict,
    /// Guest admission capacity reached; retry with the same generation.
    Full,
    /// Monitor reaper ownership was lost (`Unknown`); readiness cannot be proven.
    Unknown,
}

/// Parameters for executing a command inside a running persistent container via `setns` (`CAP_CONTAINER`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerExecSpec {
    /// Target persistent container identifier.
    pub id: String,
    /// Program and arguments (`argv[0]` required).
    pub argv: Vec<String>,
    /// Additional environment variables in `KEY=VALUE` format.
    pub env: Vec<String>,
    /// Absolute working directory inside the container rootfs.
    pub workdir: String,
    /// Execution timeout in milliseconds (`1..=600_000`).
    pub timeout_ms: u32,
    /// Maximum captured bytes per stdout/stderr stream.
    pub max_output_bytes: u32,
}

/// Outcome returned by `Session::container_exec` (`CAP_CONTAINER`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerExecResult {
    /// Observed process exit code (`-128..=255`).
    pub exit_code: i32,
    /// Bounded captured standard output bytes.
    pub stdout: Vec<u8>,
    /// Bounded captured standard error bytes.
    pub stderr: Vec<u8>,
    /// Microseconds spent running the `setns` exec process.
    pub exec_us: u64,
}

/// Outcome returned by `Session::container_freeze` (`CAP_CONTAINER`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerFreezeResult {
    /// Target container identifier.
    pub id: String,
    /// True when the container cgroup is frozen.
    pub frozen: bool,
    /// Microseconds spent freezing the cgroup.
    pub elapsed_us: u64,
}

/// Outcome returned by `Session::container_thaw` (`CAP_CONTAINER`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerThawResult {
    /// Target container identifier.
    pub id: String,
    /// True when the container cgroup remains frozen (`false` after successful thaw).
    pub frozen: bool,
    /// Microseconds spent thawing the cgroup.
    pub elapsed_us: u64,
}

/// Bounded recent stdout/stderr log snapshot returned by `Session::container_logs`
/// (`CAP_CONTAINER | CAP_CONTAINER_LOGS`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerLogs {
    /// Target container identifier.
    pub id: String,
    /// Trailing stdout bytes captured from the container's bounded ring buffer.
    pub stdout: Vec<u8>,
    /// Trailing stderr bytes captured from the container's bounded ring buffer.
    pub stderr: Vec<u8>,
    /// True when older stdout bytes were evicted or trimmed by tail/byte limits.
    pub stdout_truncated: bool,
    /// True when older stderr bytes were evicted or trimmed by tail/byte limits.
    pub stderr_truncated: bool,
    /// Total stdout bytes evicted from the container's ring buffer since start.
    pub stdout_dropped_bytes: u64,
    /// Total stderr bytes evicted from the container's ring buffer since start.
    pub stderr_dropped_bytes: u64,
}

/// Outcome returned by `Session::container_stop` (`CAP_CONTAINER`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerStopped {
    /// Target container identifier.
    pub id: String,
    /// Observed container exit code.
    pub exit_code: i32,
    /// Microseconds spent stopping and cleaning up the container.
    pub stop_us: u64,
}
/// Guest observation returned by [`Session::container_stop_report`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerStopReport {
    /// The same stop outcome as a legacy destructive stop.
    pub stopped: ContainerStopped,
    /// Time spent waiting for a graceful exit before escalation, excluding cleanup.
    /// None means there is no confirmed timeout.
    pub kill_timeout_ms: Option<u64>,
}

/// Outcome returned by `Session::container_stop_keep_state` (`CAP_CONTAINER | CAP_CONTAINER_PERSIST`).
///
/// Preserves the explicit distinction between an absent container (`Absent`) and a busy/discarded
/// state-preserving stop (`Conflict`) so callers fail closed rather than treating `Conflict` as
/// absence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContainerStopKeepStateOutcome {
    /// Container stopped cleanly and its writable overlay upper layer was preserved.
    Stopped(ContainerStopped),
    /// Container was not registered on the guest agent.
    Absent,
    /// Stop could not preserve writable state (e.g. busy overlay unmount or concurrent lifecycle op).
    Conflict,
}

/// Outcome returned by `Session::tcp_forward_start` (`CAP_SOCKETS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TcpForwardStarted {
    /// Listening guest `AF_VSOCK` port (`1024..=65535`, excluding `5000`).
    pub vsock_port: u32,
    /// Target guest loopback TCP port (`1..=65535`).
    pub guest_port: u16,
    /// True when the forwarder is active.
    pub active: bool,
}

/// Outcome returned by `Session::tcp_forward_stop` (`CAP_SOCKETS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TcpForwardStopped {
    /// Guest `AF_VSOCK` port targeted for teardown.
    pub vsock_port: u32,
    /// True when an active forwarder was stopped.
    pub stopped: bool,
}

/// Host-side command transport. Each call uses a new channel on the session.
pub trait GuestClient {
    /// Submit one command and collect its final response.
    fn execute(&mut self, req: &Request) -> Result<Response, Error>;
}
enum SessionSocket<'a> {
    Borrowed(&'a UnixStream),
    Owned(UnixStream),
}

impl SessionSocket<'_> {
    fn stream(&self) -> &UnixStream {
        match self {
            Self::Borrowed(stream) => stream,
            Self::Owned(stream) => stream,
        }
    }
}

/// Negotiated guest connection for buffered operations.
pub struct Session<'a> {
    socket: SessionSocket<'a>,
    timeout: Duration,
    next: Option<u32>,
    /// Validated guest boot ID.
    pub boot: String,
    /// Validated guest-agent incarnation.
    pub incarnation: String,
    /// Selected wire version.
    pub version: u16,
    /// Agreed optional capabilities.
    pub capabilities: u64,
    /// Peer payload limit, including the seven-byte header.
    pub max_frame: u32,
    /// Complete inventory capacity.
    pub max_jobs: u16,
    /// Per-pipe retained bytes.
    pub output_retention: u32,
}
impl Session<'static> {
    /// Negotiate and verify a connection that can move with a worker's session.
    /// Dropping the session closes its stream, including on a failed handshake.
    pub fn ready_owned(stream: UnixStream, timeout: Duration) -> Result<Self, Error> {
        Self::ready_socket(SessionSocket::Owned(stream), timeout)
    }
}

impl<'a> Session<'a> {
    /// Capabilities offered by default when negotiating with a v2 peer.
    pub const DEFAULT_CAPABILITIES: u64 = ALL_CAPABILITIES;

    /// Offer all implemented versions and default client capabilities ([`ALL_CAPABILITIES`]).
    /// Falls back cleanly to version 1 with zero capabilities against v1 peers.
    pub fn negotiate(stream: &'a UnixStream, timeout: Duration) -> Result<Self, Error> {
        Self::offer(stream, timeout, (1, VERSION), Self::DEFAULT_CAPABILITIES)
    }
    /// Open a command session only after Facts confirms the negotiated guest identity.
    /// Negotiation and Facts share one timeout. Subsequent commands each get the full timeout.
    pub fn ready(stream: &'a UnixStream, timeout: Duration) -> Result<Self, Error> {
        Self::ready_socket(SessionSocket::Borrowed(stream), timeout)
    }

    fn ready_socket(socket: SessionSocket<'a>, timeout: Duration) -> Result<Self, Error> {
        let started = Instant::now();
        let mut session =
            Self::offer_socket(socket, timeout, (1, VERSION), Self::DEFAULT_CAPABILITIES)?;
        session.timeout = timeout
            .checked_sub(started.elapsed())
            .ok_or(Error::Deadline)?;
        match session.execute(&Request::Facts {})? {
            Response::Facts {
                boot, incarnation, ..
            } if boot == session.boot && incarnation == session.incarnation => {}
            _ => return Err(Error::Invalid),
        }
        session.timeout = timeout;
        Ok(session)
    }

    /// Restrict the offered version range and capabilities to implemented schemas.
    pub fn offer(
        stream: &'a UnixStream,
        timeout: Duration,
        range: (u16, u16),
        capabilities: u64,
    ) -> Result<Self, Error> {
        Self::offer_socket(
            SessionSocket::Borrowed(stream),
            timeout,
            range,
            capabilities,
        )
    }

    fn offer_socket(
        socket: SessionSocket<'a>,
        timeout: Duration,
        range: (u16, u16),
        capabilities: u64,
    ) -> Result<Self, Error> {
        let min = range.0.max(1);
        let max = range.1.min(VERSION);
        if min > max {
            return Err(Error::Invalid);
        }
        let mut io = Exchange {
            stream: socket.stream(),
            deadline: Instant::now().checked_add(timeout).ok_or(Error::Invalid)?,
        };
        write_frame(
            &mut io,
            0,
            true,
            &Request::Hello {
                min,
                max,
                capabilities,
            },
        )?;
        let Frame {
            channel: 0,
            end: true,
            message:
                Response::Welcome {
                    version,
                    capabilities: selected,
                    max_frame,
                    max_jobs,
                    output_retention,
                    boot,
                    incarnation,
                },
        } = read_frame(&mut io)?
        else {
            return Err(Error::Invalid);
        };
        validate_welcome(min, max, capabilities, version, selected, max_frame)?;
        Ok(Self {
            socket,
            timeout,
            next: Some(1),
            boot,
            incarnation,
            version,
            capabilities: selected,
            max_frame,
            max_jobs,
            output_retention,
        })
    }

    /// A synchronous peer between requests should have no pending input.
    /// Discard closed channels, hangups and unsolicited data before reuse.
    /// A later disconnect is still possible. Never replay a failed request.
    pub fn is_idle(&self) -> bool {
        if self.next.is_none() {
            return false;
        }
        let mut fd = libc::pollfd {
            fd: self.socket.stream().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: the session keeps the descriptor live for this zero-time poll.
        unsafe { libc::poll(&mut fd, 1, 0) == 0 }
    }

    /// Duplicate the underlying Unix stream descriptor so a scoped cancellation watcher can
    /// unblock an in-flight synchronous RPC via `Shutdown::Both` if the caller is interrupted.
    pub fn try_clone_stream(&self) -> io::Result<UnixStream> {
        self.socket.stream().try_clone()
    }

    /// Returns true if the negotiated session supports v2 and every bit in `cap`.
    pub fn has_capability(&self, cap: u64) -> bool {
        self.version >= 2 && (self.capabilities & cap) == cap
    }

    /// Read guest memory usage and PSI telemetry (`CAP_MEMORY`).
    /// Returns `Error::Invalid` without sending if `CAP_MEMORY` was not negotiated.
    pub fn memory_stats(&mut self) -> Result<MemoryStats, Error> {
        match self.execute(&Request::MemoryStats {})? {
            Response::MemoryStats {
                total_kib,
                available_kib,
                free_kib,
                buffers_kib,
                cached_kib,
                reclaimable_kib,
                psi_some_avg10_x100,
                psi_full_avg10_x100,
            } => Ok(MemoryStats {
                total_kib,
                available_kib,
                free_kib,
                buffers_kib,
                cached_kib,
                reclaimable_kib,
                psi_some_avg10_x100,
                psi_full_avg10_x100,
            }),
            _ => Err(Error::Invalid),
        }
    }

    /// Reclaim guest page cache and slab memory (`CAP_MEMORY`).
    /// `drop_caches` must be in `0..=3`. Returns `Error::Invalid` before sending if
    /// `CAP_MEMORY` was not negotiated or `drop_caches > 3`.
    pub fn memory_reclaim(
        &mut self,
        sync_first: bool,
        drop_caches: u8,
        compact: bool,
    ) -> Result<MemoryReclaimed, Error> {
        match self.execute(&Request::MemoryReclaim {
            sync_first,
            drop_caches,
            compact,
        })? {
            Response::MemoryReclaimed {
                reclaimed_kib,
                available_after_kib,
            } => Ok(MemoryReclaimed {
                reclaimed_kib,
                available_after_kib,
            }),
            _ => Err(Error::Invalid),
        }
    }

    /// Synchronize guest `CLOCK_REALTIME` to host Unix nanoseconds (`CAP_POWER`).
    /// Returns the guest wall clock in Unix nanoseconds after synchronization, or
    /// `Error::Invalid` before sending if `CAP_POWER` was not negotiated.
    pub fn sync_clock(&mut self, host_unix_ns: u64) -> Result<u64, Error> {
        match self.execute(&Request::SyncClock { host_unix_ns })? {
            Response::ClockSynced { guest_unix_ns } => Ok(guest_unix_ns),
            _ => Err(Error::Invalid),
        }
    }

    /// Flush optional filesystem buffers and request graceful guest-agent exit (`CAP_POWER`).
    /// Returns `Error::Invalid` before sending if `CAP_POWER` was not negotiated.
    pub fn shutdown(&mut self, sync_first: bool) -> Result<(), Error> {
        match self.execute(&Request::Shutdown { sync_first })? {
            Response::ShuttingDown {} => Ok(()),
            _ => Err(Error::Invalid),
        }
    }

    /// Mount a virtiofs share at `guest_path` (`CAP_BOOTSTRAP`).
    /// Returns the short bootstrap status detail on success, or `Error::Invalid` before
    /// sending if `CAP_BOOTSTRAP` was not negotiated or any field is invalid.
    pub fn configure_mount(
        &mut self,
        tag: impl Into<String>,
        guest_path: impl Into<String>,
        readonly: bool,
    ) -> Result<String, Error> {
        match self.execute(&Request::ConfigureMount {
            tag: tag.into(),
            guest_path: guest_path.into(),
            readonly,
        })? {
            Response::BootstrapOk { detail } => Ok(detail),
            _ => Err(Error::Invalid),
        }
    }

    /// Mount a virtio-blk disk device (e.g. `/dev/vda`) with `fstype` (e.g. `"erofs"`) at
    /// `guest_path` (`CAP_BOOTSTRAP`).
    /// Returns the short bootstrap status detail on success, or `Error::Invalid` before
    /// sending if `CAP_BOOTSTRAP` was not negotiated or any field is invalid.
    pub fn mount_disk(
        &mut self,
        device: impl Into<String>,
        guest_path: impl Into<String>,
        fstype: impl Into<String>,
        readonly: bool,
    ) -> Result<String, Error> {
        match self.execute(&Request::MountDisk {
            device: device.into(),
            guest_path: guest_path.into(),
            fstype: fstype.into(),
            readonly,
        })? {
            Response::BootstrapOk { detail } => Ok(detail),
            _ => Err(Error::Invalid),
        }
    }

    /// Configure guest network MTU (`576..=65535`) and `/etc/resolv.conf` (`CAP_BOOTSTRAP`).
    /// Returns the short bootstrap status detail on success, or `Error::Invalid` before
    /// sending if `CAP_BOOTSTRAP` was not negotiated or any field is invalid.
    pub fn configure_network(
        &mut self,
        mtu: u16,
        nameservers: Vec<String>,
        search_domains: Vec<String>,
    ) -> Result<String, Error> {
        match self.execute(&Request::ConfigureNetwork {
            mtu,
            nameservers,
            search_domains,
        })? {
            Response::BootstrapOk { detail } => Ok(detail),
            _ => Err(Error::Invalid),
        }
    }

    /// Register Rosetta x86_64 ELF translation with `binfmt_misc` (`CAP_BOOTSTRAP`).
    /// Returns the short bootstrap status detail on success, or `Error::Invalid` before
    /// sending if `CAP_BOOTSTRAP` was not negotiated or `binfmt_path` is invalid.
    pub fn enable_rosetta(&mut self, binfmt_path: impl Into<String>) -> Result<String, Error> {
        match self.execute(&Request::EnableRosetta {
            binfmt_path: binfmt_path.into(),
        })? {
            Response::BootstrapOk { detail } => Ok(detail),
            _ => Err(Error::Invalid),
        }
    }

    /// Verify the guest owner token matches `expected_token` (`CAP_BOOTSTRAP`).
    /// Returns the short bootstrap status detail on success, or `Error::Invalid` if
    /// `CAP_BOOTSTRAP` was not negotiated or the peer did not reply `BootstrapOk`.
    pub fn verify_owner(&mut self, expected_token: impl Into<String>) -> Result<String, Error> {
        match self.execute(&Request::VerifyOwner {
            expected_token: expected_token.into(),
        })? {
            Response::BootstrapOk { detail } => Ok(detail),
            _ => Err(Error::Invalid),
        }
    }

    /// Start a managed container runtime daemon directly without a shell (`CAP_DAEMON`).
    /// Returns the observed [`DaemonState`], or `Error::Invalid` before sending if
    /// `CAP_DAEMON` was not negotiated or any field is invalid.
    pub fn daemon_start(
        &mut self,
        kind: DaemonKind,
        socket_path: impl Into<String>,
        data_root: impl Into<String>,
        args: Vec<String>,
    ) -> Result<DaemonState, Error> {
        match self.execute(&Request::DaemonStart {
            kind,
            socket_path: socket_path.into(),
            data_root: data_root.into(),
            args,
        })? {
            Response::DaemonState { state, pid } => Ok(DaemonState { state, pid }),
            _ => Err(Error::Invalid),
        }
    }

    /// Query lifecycle state and PID of a managed guest daemon (`CAP_DAEMON`).
    /// Returns `Error::Invalid` before sending if `CAP_DAEMON` was not negotiated.
    pub fn daemon_status(&mut self, kind: DaemonKind) -> Result<DaemonState, Error> {
        match self.execute(&Request::DaemonStatus { kind })? {
            Response::DaemonState { state, pid } => Ok(DaemonState { state, pid }),
            _ => Err(Error::Invalid),
        }
    }

    /// Gracefully quiesce a managed guest daemon within `timeout_ms` (`CAP_DAEMON`).
    /// Returns the resulting [`DaemonState`], or `Error::Invalid` before sending if
    /// `CAP_DAEMON` was not negotiated.
    pub fn daemon_quiesce(
        &mut self,
        kind: DaemonKind,
        timeout_ms: u32,
    ) -> Result<DaemonState, Error> {
        match self.execute(&Request::DaemonQuiesce { kind, timeout_ms })? {
            Response::DaemonState { state, pid } => Ok(DaemonState { state, pid }),
            _ => Err(Error::Invalid),
        }
    }

    /// Expose a guest Unix socket over a vsock port (`CAP_SOCKETS`).
    /// `mode` must be in `0o600..=0o770` with no world bits set.
    /// Returns `Error::Invalid` before sending if `CAP_SOCKETS` was not negotiated or any field is invalid.
    pub fn expose_unix_socket(
        &mut self,
        guest_path: impl Into<String>,
        vsock_port: u32,
        mode: u32,
    ) -> Result<SocketReady, Error> {
        match self.execute(&Request::ExposeUnixSocket {
            guest_path: guest_path.into(),
            vsock_port,
            mode,
        })? {
            Response::SocketReady { guest_path, mode } => Ok(SocketReady { guest_path, mode }),
            _ => Err(Error::Invalid),
        }
    }

    /// Mount a host vsock service as a guest Unix socket with exact `mode` (`CAP_SOCKETS`).
    /// `mode` must be in `0o600..=0o770` with no world bits set.
    /// Returns `Error::Invalid` before sending if `CAP_SOCKETS` was not negotiated or any field is invalid.
    pub fn mount_unix_socket(
        &mut self,
        guest_path: impl Into<String>,
        vsock_port: u32,
        mode: u32,
    ) -> Result<SocketReady, Error> {
        match self.execute(&Request::MountUnixSocket {
            guest_path: guest_path.into(),
            vsock_port,
            mode,
        })? {
            Response::SocketReady { guest_path, mode } => Ok(SocketReady { guest_path, mode }),
            _ => Err(Error::Invalid),
        }
    }

    /// Stop and remove a bridged Unix socket (`CAP_SOCKETS`).
    /// Returns `Error::Invalid` before sending if `CAP_SOCKETS` was not negotiated or `guest_path` is invalid.
    pub fn remove_socket(&mut self, guest_path: impl Into<String>) -> Result<(), Error> {
        match self.execute(&Request::RemoveSocket {
            guest_path: guest_path.into(),
        })? {
            Response::Ack {} => Ok(()),
            _ => Err(Error::Invalid),
        }
    }

    /// Invalidate/revalidate guest dentries for relative paths under `mount_tag` (`CAP_FS_NOTIFY`).
    /// Returns the number of revalidated paths, or `Error::Invalid` before sending if
    /// `CAP_FS_NOTIFY` was not negotiated or any path is invalid (absolute, `..`, or NUL).
    pub fn invalidate_paths(
        &mut self,
        mount_tag: impl Into<String>,
        paths: Vec<String>,
    ) -> Result<u32, Error> {
        match self.execute(&Request::InvalidatePaths {
            mount_tag: mount_tag.into(),
            paths,
        })? {
            Response::Invalidated { count } => Ok(count),
            _ => Err(Error::Invalid),
        }
    }
    /// Update the per-command exchange timeout for subsequent RPCs on this session.
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    /// Execute an isolated container directly inside the guest on EROFS + OverlayFS (`CAP_CONTAINER`).
    /// Returns `Error::Invalid` before sending if `CAP_CONTAINER` was not negotiated or any field is invalid.
    pub fn container_run(&mut self, spec: ContainerRunSpec) -> Result<ContainerRunResult, Error> {
        let req = Request::ContainerRun {
            id: spec.id,
            erofs_devices: spec.erofs_devices,
            argv: spec.argv,
            env: spec.env,
            workdir: spec.workdir,
            memory_max_bytes: spec.memory_max_bytes,
            timeout_ms: spec.timeout_ms,
            max_output_bytes: spec.max_output_bytes,
        };
        match self.execute(&req)? {
            Response::ContainerRunResult {
                id,
                exit_code,
                stdout,
                stderr,
                erofs_mount_us,
                overlay_mount_us,
                exec_us,
                total_us,
            } => Ok(ContainerRunResult {
                id,
                exit_code,
                stdout,
                stderr,
                erofs_mount_us,
                overlay_mount_us,
                exec_us,
                total_us,
            }),
            _ => Err(Error::Invalid),
        }
    }

    /// Trim guest page cache and/or compact memory, returning before/after KiB counters and elapsed microseconds (`CAP_MEMORY`).
    /// Returns `Error::Invalid` before sending if `CAP_MEMORY` was not negotiated.
    pub fn memory_trim(
        &mut self,
        drop_caches: bool,
        compact_memory: bool,
    ) -> Result<MemoryTrimResult, Error> {
        match self.execute(&Request::MemoryTrim {
            drop_caches,
            compact_memory,
        })? {
            Response::MemoryTrimResult {
                before_available_kb,
                after_available_kb,
                before_cached_kb,
                after_cached_kb,
                elapsed_us,
            } => Ok(MemoryTrimResult {
                before_available_kb,
                after_available_kb,
                before_cached_kb,
                after_cached_kb,
                elapsed_us,
            }),
            _ => Err(Error::Invalid),
        }
    }

    /// Start a persistent isolated container on EROFS + OverlayFS (`CAP_CONTAINER`).
    /// Returns `Error::Invalid` before sending if `CAP_CONTAINER` was not negotiated or any field is invalid.
    pub fn container_start(&mut self, spec: ContainerStartSpec) -> Result<ContainerStarted, Error> {
        let req = Request::ContainerStart {
            id: spec.id,
            erofs_devices: spec.erofs_devices,
            argv: spec.argv,
            env: spec.env,
            workdir: spec.workdir,
            memory_max_mib: spec.memory_max_mib,
        };
        match self.execute(&req)? {
            Response::ContainerStarted {
                id,
                pid,
                erofs_mount_us,
                overlay_mount_us,
                start_us,
            } => Ok(ContainerStarted {
                id,
                pid,
                erofs_mount_us,
                overlay_mount_us,
                start_us,
            }),
            _ => Err(Error::Invalid),
        }
    }

    /// Execute a command inside a running persistent container via `setns` (`CAP_CONTAINER`).
    /// Returns `Error::Invalid` before sending if `CAP_CONTAINER` was not negotiated or any field is invalid.
    pub fn container_exec(
        &mut self,
        spec: ContainerExecSpec,
    ) -> Result<ContainerExecResult, Error> {
        let req = Request::ContainerExec {
            id: spec.id,
            argv: spec.argv,
            env: spec.env,
            workdir: spec.workdir,
            timeout_ms: spec.timeout_ms,
            max_output_bytes: spec.max_output_bytes,
        };
        match self.execute(&req)? {
            Response::ContainerExecResult {
                exit_code,
                stdout,
                stderr,
                exec_us,
            } => Ok(ContainerExecResult {
                exit_code,
                stdout,
                stderr,
                exec_us,
            }),
            _ => Err(Error::Invalid),
        }
    }

    /// List all persistent managed containers and their live status/memory usage (`CAP_CONTAINER`).
    /// Returns `Error::Invalid` before sending if `CAP_CONTAINER` was not negotiated.
    pub fn container_ps(&mut self) -> Result<Vec<ContainerSummary>, Error> {
        match self.execute(&Request::ContainerPs {})? {
            Response::ContainerPsResult { containers } => Ok(containers),
            _ => Err(Error::Invalid),
        }
    }

    /// Freeze a running persistent container via cgroup v2 `cgroup.freeze` (`CAP_CONTAINER`).
    /// Returns `Error::Invalid` before sending if `CAP_CONTAINER` was not negotiated or `id` is invalid.
    pub fn container_freeze(
        &mut self,
        id: impl Into<String>,
    ) -> Result<ContainerFreezeResult, Error> {
        match self.execute(&Request::ContainerFreeze { id: id.into() })? {
            Response::ContainerFreezeResult {
                id,
                frozen,
                elapsed_us,
            } => Ok(ContainerFreezeResult {
                id,
                frozen,
                elapsed_us,
            }),
            _ => Err(Error::Invalid),
        }
    }

    /// Thaw a frozen persistent container via cgroup v2 `cgroup.freeze` (`CAP_CONTAINER`).
    /// Returns `Error::Invalid` before sending if `CAP_CONTAINER` was not negotiated or `id` is invalid.
    pub fn container_thaw(&mut self, id: impl Into<String>) -> Result<ContainerThawResult, Error> {
        match self.execute(&Request::ContainerThaw { id: id.into() })? {
            Response::ContainerThawResult {
                id,
                frozen,
                elapsed_us,
            } => Ok(ContainerThawResult {
                id,
                frozen,
                elapsed_us,
            }),
            _ => Err(Error::Invalid),
        }
    }

    /// Start a persistent isolated container on EROFS + OverlayFS and return its monotonic
    /// boot-scoped `generation` (`CAP_CONTAINER | CAP_CONTAINER_WAIT`).
    pub fn container_start_gen(
        &mut self,
        spec: ContainerStartSpec,
    ) -> Result<ContainerStartedGen, Error> {
        let requested_id = spec.id.clone();
        let req = Request::ContainerStartGen {
            id: spec.id,
            erofs_devices: spec.erofs_devices,
            argv: spec.argv,
            env: spec.env,
            workdir: spec.workdir,
            memory_max_mib: spec.memory_max_mib,
        };
        match self.execute(&req)? {
            Response::ContainerStartedGen {
                id,
                pid,
                generation,
                erofs_mount_us,
                overlay_mount_us,
                start_us,
            } => {
                if id != requested_id || pid == 0 || generation == 0 {
                    return Err(Error::Invalid);
                }
                Ok(ContainerStartedGen {
                    id,
                    pid,
                    generation,
                    erofs_mount_us,
                    overlay_mount_us,
                    start_us,
                })
            }
            _ => Err(Error::Invalid),
        }
    }

    /// Start a persistent isolated container on EROFS + OverlayFS with optional built-in PID-1
    /// init signal forwarding and zombie reaping, returning its monotonic boot-scoped `generation`
    /// (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_INIT`).
    pub fn container_start_init(
        &mut self,
        spec: ContainerStartSpec,
        init: bool,
    ) -> Result<ContainerStartedGen, Error> {
        let requested_id = spec.id.clone();
        let req = Request::ContainerStartInit {
            id: spec.id,
            erofs_devices: spec.erofs_devices,
            argv: spec.argv,
            env: spec.env,
            workdir: spec.workdir,
            memory_max_mib: spec.memory_max_mib,
            init,
        };
        match self.execute(&req)? {
            Response::ContainerStartedGen {
                id,
                pid,
                generation,
                erofs_mount_us,
                overlay_mount_us,
                start_us,
            } => {
                if id != requested_id || pid == 0 || generation == 0 {
                    return Err(Error::Invalid);
                }
                Ok(ContainerStartedGen {
                    id,
                    pid,
                    generation,
                    erofs_mount_us,
                    overlay_mount_us,
                    start_us,
                })
            }
            _ => Err(Error::Invalid),
        }
    }

    /// Start a persistent isolated container on EROFS + OverlayFS with optional built-in PID-1
    /// init shim and per-container directory bind mounts, returning its monotonic boot-scoped
    /// `generation` (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_MOUNTS`, plus
    /// `CAP_CONTAINER_INIT` when `init` is `true`).
    pub fn container_start_with_mounts(
        &mut self,
        spec: ContainerStartSpec,
        init: bool,
        mounts: Vec<crate::ContainerBindMount>,
    ) -> Result<ContainerStartedGen, Error> {
        let requested_id = spec.id.clone();
        let req = Request::ContainerStartWithMounts {
            id: spec.id,
            erofs_devices: spec.erofs_devices,
            argv: spec.argv,
            env: spec.env,
            workdir: spec.workdir,
            memory_max_mib: spec.memory_max_mib,
            init,
            mounts,
        };
        match self.execute(&req)? {
            Response::ContainerStartedGen {
                id,
                pid,
                generation,
                erofs_mount_us,
                overlay_mount_us,
                start_us,
            } => {
                if id != requested_id || pid == 0 || generation == 0 {
                    return Err(Error::Invalid);
                }
                Ok(ContainerStartedGen {
                    id,
                    pid,
                    generation,
                    erofs_mount_us,
                    overlay_mount_us,
                    start_us,
                })
            }
            _ => Err(Error::Invalid),
        }
    }

    /// Start a persistent isolated container on EROFS + OverlayFS with optional PID-1 init shim,
    /// per-container directory bind mounts, optional non-root `user`, and loopback `/etc/hosts`
    /// service aliases (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_CONFIG`, plus
    /// `CAP_CONTAINER_INIT` when `init` is `true` and `CAP_CONTAINER_MOUNTS` when `mounts` is
    /// non-empty).
    pub fn container_start_v2(
        &mut self,
        spec: ContainerStartSpec,
        init: bool,
        mounts: Vec<crate::ContainerBindMount>,
        user: Option<String>,
        hosts: Vec<String>,
    ) -> Result<ContainerStartedGen, Error> {
        let requested_id = spec.id.clone();
        let req = Request::ContainerStartV2 {
            id: spec.id,
            erofs_devices: spec.erofs_devices,
            argv: spec.argv,
            env: spec.env,
            workdir: spec.workdir,
            memory_max_mib: spec.memory_max_mib,
            init,
            mounts,
            user: user.unwrap_or_default(),
            hosts,
        };
        match self.execute(&req)? {
            Response::ContainerStartedGen {
                id,
                pid,
                generation,
                erofs_mount_us,
                overlay_mount_us,
                start_us,
            } => {
                if id != requested_id || pid == 0 || generation == 0 {
                    return Err(Error::Invalid);
                }
                Ok(ContainerStartedGen {
                    id,
                    pid,
                    generation,
                    erofs_mount_us,
                    overlay_mount_us,
                    start_us,
                })
            }
            _ => Err(Error::Invalid),
        }
    }

    /// Query bounded recent stdout/stderr logs for a managed persistent container (running or
    /// exited, `CAP_CONTAINER | CAP_CONTAINER_LOGS`). Returns `Ok(None)` when the container is
    /// absent.
    pub fn container_logs(
        &mut self,
        id: impl Into<String>,
        tail_lines: u32,
        max_bytes: u32,
    ) -> Result<Option<ContainerLogs>, Error> {
        let requested_id = id.into();
        match self.execute(&Request::ContainerLogs {
            id: requested_id.clone(),
            tail_lines,
            max_bytes,
        })? {
            Response::ContainerLogsResult {
                id,
                stdout,
                stderr,
                stdout_truncated,
                stderr_truncated,
                stdout_dropped_bytes,
                stderr_dropped_bytes,
            } => {
                if id != requested_id {
                    return Err(Error::Invalid);
                }
                Ok(Some(ContainerLogs {
                    id,
                    stdout,
                    stderr,
                    stdout_truncated,
                    stderr_truncated,
                    stdout_dropped_bytes,
                    stderr_dropped_bytes,
                }))
            }
            Response::Absent {} => Ok(None),
            _ => Err(Error::Invalid),
        }
    }

    /// Block up to `timeout_ms` (`1..=30_000`) waiting for persistent container `(id, generation)`
    /// (`generation >= 1`) to exit (`CAP_CONTAINER | CAP_CONTAINER_WAIT`).
    pub fn container_wait(
        &mut self,
        id: impl Into<String>,
        generation: u64,
        timeout_ms: u32,
    ) -> Result<ContainerWaitOutcome, Error> {
        let requested_id = id.into();
        match self.execute(&Request::ContainerWait {
            id: requested_id.clone(),
            generation,
            timeout_ms,
        })? {
            Response::ContainerWaitResult {
                id,
                generation: resp_gen,
                exited,
                exit_code,
                wait_us,
            } => {
                if id != requested_id || resp_gen != generation {
                    return Err(Error::Invalid);
                }
                if exited {
                    Ok(ContainerWaitOutcome::Exited {
                        id,
                        generation: resp_gen,
                        exit_code,
                        wait_us,
                    })
                } else {
                    Ok(ContainerWaitOutcome::TimedOut {
                        id,
                        generation: resp_gen,
                        wait_us,
                    })
                }
            }
            Response::Absent {} => Ok(ContainerWaitOutcome::Absent),
            Response::Conflict {} => Ok(ContainerWaitOutcome::Conflict),
            Response::Full {} => Ok(ContainerWaitOutcome::Full),
            Response::Unknown {} => Ok(ContainerWaitOutcome::Unknown),
            _ => Err(Error::Invalid),
        }
    }

    /// Run bounded generation-bound in-guest container health checks until the probe exits `0`,
    /// the container exits, or `spec.timeout_ms` elapses
    /// (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_WAIT_READY`).
    pub fn container_wait_ready(
        &mut self,
        spec: ContainerWaitReadySpec,
    ) -> Result<ContainerWaitReadyOutcome, Error> {
        let req_id = spec.id;
        let req_generation = spec.generation;
        match self.execute(&Request::ContainerWaitReady {
            id: req_id.clone(),
            generation: req_generation,
            argv: spec.argv,
            env: spec.env,
            workdir: spec.workdir,
            timeout_ms: spec.timeout_ms,
            interval_ms: spec.interval_ms,
            probe_timeout_ms: spec.probe_timeout_ms,
        })? {
            Response::ContainerWaitReadyResult {
                id,
                generation,
                ready,
                container_exited,
                exit_code,
                attempts,
                wait_us,
            } if id == req_id
                && generation == req_generation
                && !(ready && container_exited)
                && (!ready || (exit_code == 0 && attempts > 0)) =>
            {
                if ready {
                    Ok(ContainerWaitReadyOutcome::Ready { attempts, wait_us })
                } else if container_exited {
                    Ok(ContainerWaitReadyOutcome::ContainerExited {
                        exit_code,
                        attempts,
                        wait_us,
                    })
                } else {
                    Ok(ContainerWaitReadyOutcome::TimedOut {
                        last_exit_code: exit_code,
                        attempts,
                        wait_us,
                    })
                }
            }
            Response::Absent {} => Ok(ContainerWaitReadyOutcome::Absent),
            Response::Conflict {} => Ok(ContainerWaitReadyOutcome::Conflict),
            Response::Full {} => Ok(ContainerWaitReadyOutcome::Full),
            Response::Unknown {} => Ok(ContainerWaitReadyOutcome::Unknown),
            _ => Err(Error::Invalid),
        }
    }

    /// Execute one generation-bound single-shot container health probe without stdout/stderr
    /// exposure (`CAP_CONTAINER | CAP_CONTAINER_WAIT | CAP_CONTAINER_HEALTH_TIMING`).
    pub fn container_health_probe(
        &mut self,
        spec: ContainerHealthProbeSpec,
    ) -> Result<ContainerHealthProbeOutcome, Error> {
        let req_id = spec.id;
        let req_generation = spec.generation;
        match self.execute(&Request::ContainerHealthProbe {
            id: req_id.clone(),
            generation: req_generation,
            argv: spec.argv,
            env: spec.env,
            workdir: spec.workdir,
            timeout_ms: spec.timeout_ms,
        })? {
            Response::ContainerHealthProbeResult {
                id,
                generation,
                exit_code,
                timed_out,
                container_exited,
                exec_us,
            } if id == req_id
                && generation == req_generation
                && !(timed_out && container_exited)
                && !(timed_out && exit_code == 0) =>
            {
                if container_exited {
                    Ok(ContainerHealthProbeOutcome::ContainerExited { exit_code, exec_us })
                } else {
                    Ok(ContainerHealthProbeOutcome::Completed {
                        exit_code,
                        timed_out,
                        exec_us,
                    })
                }
            }
            Response::Absent {} => Ok(ContainerHealthProbeOutcome::Absent),
            Response::Conflict {} => Ok(ContainerHealthProbeOutcome::Conflict),
            Response::Full {} => Ok(ContainerHealthProbeOutcome::Full),
            Response::Unknown {} => Ok(ContainerHealthProbeOutcome::Unknown),
            _ => Err(Error::Invalid),
        }
    }

    /// Gracefully stop and clean up a persistent container (`CAP_CONTAINER`).
    /// `grace_ms` must be in `0..=60_000`.
    pub fn container_stop(
        &mut self,
        id: impl Into<String>,
        grace_ms: u32,
    ) -> Result<ContainerStopped, Error> {
        match self.execute(&Request::ContainerStop {
            id: id.into(),
            grace_ms,
        })? {
            Response::ContainerStopped {
                id,
                exit_code,
                stop_us,
            } => Ok(ContainerStopped {
                id,
                exit_code,
                stop_us,
            }),
            _ => Err(Error::Invalid),
        }
    }

    /// Gracefully stop a persistent container while retaining its writable overlay upper layer
    /// for the next [`Self::container_start`] of the same container ID
    /// (`CAP_CONTAINER | CAP_CONTAINER_PERSIST`).
    /// `grace_ms` must be in `0..=60_000`.
    pub fn container_stop_keep_state(
        &mut self,
        id: impl Into<String>,
        grace_ms: u32,
    ) -> Result<ContainerStopKeepStateOutcome, Error> {
        match self.execute(&Request::ContainerStopKeepState {
            id: id.into(),
            grace_ms,
        })? {
            Response::ContainerStopped {
                id,
                exit_code,
                stop_us,
            } => Ok(ContainerStopKeepStateOutcome::Stopped(ContainerStopped {
                id,
                exit_code,
                stop_us,
            })),
            Response::Absent {} => Ok(ContainerStopKeepStateOutcome::Absent),
            Response::Conflict {} => Ok(ContainerStopKeepStateOutcome::Conflict),
            _ => Err(Error::Invalid),
        }
    }

    /// Gracefully stop and clean up a persistent container using an allowlisted OCI stop signal
    /// (`CAP_CONTAINER | CAP_CONTAINER_STOP_SIGNAL`).
    /// `grace_ms` must be in `0..=60_000`.
    pub fn container_stop_with_signal(
        &mut self,
        id: impl Into<String>,
        grace_ms: u32,
        signal: crate::ContainerStopSignal,
    ) -> Result<ContainerStopped, Error> {
        let req_id = id.into();
        match self.execute(&Request::ContainerStopWithSignal {
            id: req_id.clone(),
            grace_ms,
            signal,
        })? {
            Response::ContainerStopped {
                id,
                exit_code,
                stop_us,
            } if id == req_id => Ok(ContainerStopped {
                id,
                exit_code,
                stop_us,
            }),
            _ => Err(Error::Invalid),
        }
    }

    /// Stop once and request the guest's explicit report of a forced shutdown.
    /// An error may follow a successful stop. Never retry with a legacy request.
    pub fn container_stop_report(
        &mut self,
        id: impl Into<String>,
        grace_ms: u32,
        signal: crate::ContainerStopSignal,
    ) -> Result<ContainerStopReport, Error> {
        let req_id = id.into();
        match self.execute(&Request::ContainerStopReport {
            id: req_id.clone(),
            grace_ms,
            signal,
        })? {
            Response::ContainerStopReported {
                id,
                exit_code,
                stop_us,
                kill_timeout_ms,
            } if id == req_id => Ok(ContainerStopReport {
                stopped: ContainerStopped {
                    id,
                    exit_code,
                    stop_us,
                },
                // A bad optional measurement must not invalidate a completed stop.
                kill_timeout_ms: kill_timeout_ms.filter(|&ms| {
                    grace_ms > 0 && ms >= u64::from(grace_ms) && ms <= stop_us / 1_000
                }),
            }),
            _ => Err(Error::Invalid),
        }
    }

    /// Gracefully stop a persistent container using an allowlisted OCI stop signal while retaining
    /// its writable overlay upper layer for the next [`Self::container_start`] of the same ID
    /// (`CAP_CONTAINER | CAP_CONTAINER_PERSIST | CAP_CONTAINER_STOP_SIGNAL`).
    /// `grace_ms` must be in `0..=60_000`.
    pub fn container_stop_keep_state_with_signal(
        &mut self,
        id: impl Into<String>,
        grace_ms: u32,
        signal: crate::ContainerStopSignal,
    ) -> Result<ContainerStopKeepStateOutcome, Error> {
        let req_id = id.into();
        match self.execute(&Request::ContainerStopKeepStateWithSignal {
            id: req_id.clone(),
            grace_ms,
            signal,
        })? {
            Response::ContainerStopped {
                id,
                exit_code,
                stop_us,
            } if id == req_id => Ok(ContainerStopKeepStateOutcome::Stopped(ContainerStopped {
                id,
                exit_code,
                stop_us,
            })),
            Response::Absent {} => Ok(ContainerStopKeepStateOutcome::Absent),
            Response::Conflict {} => Ok(ContainerStopKeepStateOutcome::Conflict),
            _ => Err(Error::Invalid),
        }
    }

    /// Start forwarding host connections on `AF_VSOCK` `vsock_port` (`1024..=65535`, `!= 5000`)
    /// to guest loopback `127.0.0.1:guest_port` (`1..=65535`) (`CAP_SOCKETS`).
    pub fn tcp_forward_start(
        &mut self,
        vsock_port: u32,
        guest_port: u16,
    ) -> Result<TcpForwardStarted, Error> {
        match self.execute(&Request::TcpForwardStart {
            vsock_port,
            guest_port,
        })? {
            Response::TcpForwardStarted {
                vsock_port,
                guest_port,
                active,
            } => Ok(TcpForwardStarted {
                vsock_port,
                guest_port,
                active,
            }),
            _ => Err(Error::Invalid),
        }
    }

    /// Stop an active `AF_VSOCK`-to-loopback TCP forwarder on `vsock_port` (`CAP_SOCKETS`).
    pub fn tcp_forward_stop(&mut self, vsock_port: u32) -> Result<TcpForwardStopped, Error> {
        match self.execute(&Request::TcpForwardStop { vsock_port })? {
            Response::TcpForwardStopped {
                vsock_port,
                stopped,
            } => Ok(TcpForwardStopped {
                vsock_port,
                stopped,
            }),
            _ => Err(Error::Invalid),
        }
    }
}
impl GuestClient for Session<'_> {
    fn execute(&mut self, req: &Request) -> Result<Response, Error> {
        let required = req.required_capability();
        if required != 0 && !self.has_capability(required) {
            return Err(Error::Invalid);
        }
        let handle = match req {
            Request::Start { handle, .. }
            | Request::Signal { handle, .. }
            | Request::Inspect { handle }
            | Request::Output { handle, .. }
            | Request::Release { handle } => Some(handle),
            Request::Hello { .. } => return Err(Error::Invalid),
            Request::Facts {}
            | Request::List {}
            | Request::MemoryStats {}
            | Request::MemoryReclaim { .. }
            | Request::MemoryTrim { .. }
            | Request::Shutdown { .. }
            | Request::SyncClock { .. }
            | Request::ConfigureMount { .. }
            | Request::MountDisk { .. }
            | Request::ConfigureNetwork { .. }
            | Request::EnableRosetta { .. }
            | Request::VerifyOwner { .. }
            | Request::DaemonStart { .. }
            | Request::DaemonStatus { .. }
            | Request::DaemonQuiesce { .. }
            | Request::ExposeUnixSocket { .. }
            | Request::MountUnixSocket { .. }
            | Request::RemoveSocket { .. }
            | Request::TcpForwardStart { .. }
            | Request::TcpForwardStop { .. }
            | Request::InvalidatePaths { .. }
            | Request::ContainerRun { .. }
            | Request::ContainerStart { .. }
            | Request::ContainerExec { .. }
            | Request::ContainerPs {}
            | Request::ContainerFreeze { .. }
            | Request::ContainerThaw { .. }
            | Request::ContainerStop { .. }
            | Request::ContainerStopKeepState { .. }
            | Request::ContainerStartGen { .. }
            | Request::ContainerStartInit { .. }
            | Request::ContainerStartWithMounts { .. }
            | Request::ContainerStartV2 { .. }
            | Request::ContainerLogs { .. }
            | Request::ContainerWait { .. }
            | Request::ContainerStopWithSignal { .. }
            | Request::ContainerStopReport { .. }
            | Request::ContainerStopKeepStateWithSignal { .. }
            | Request::ContainerWaitReady { .. }
            | Request::ContainerHealthProbe { .. }
            | Request::ContainerAttach { .. } => None,
        };
        if handle.is_some_and(|h| h.boot != self.boot || h.incarnation != self.incarnation) {
            return Err(Error::StaleHandle);
        }
        let channel = self.next.ok_or(Error::Closed)?;
        let mut encoded = Vec::new();
        req.encode(&mut encoded, channel, true)?;
        if encoded.len() > self.max_frame as usize {
            return Err(Error::Size);
        }
        let deadline = Instant::now()
            .checked_add(self.timeout)
            .ok_or(Error::Invalid)?;
        // Only consume/retire the channel once local validation has succeeded.
        self.next = None;
        let mut io = Exchange {
            stream: self.socket.stream(),
            deadline,
        };
        io.write_all(&(encoded.len() as u32).to_be_bytes())?;
        io.write_all(&encoded)?;
        let reply = read_frame(&mut io)?;
        if reply.channel != channel || !reply.end {
            return Err(Error::Invalid);
        }
        // A negotiated attach consumes this session, even on refusal.
        if !matches!(req, Request::ContainerAttach { .. }) {
            self.next = channel.checked_add(1);
        }
        Ok(reply.message)
    }
}

/// Validate a negotiated `Welcome` contract before constructing a [`Session`].
///
/// Enforces:
/// - `version` falls within the client's offered `min..=max` range.
/// - `selected` capability bits are a subset of the client's `offered` capabilities.
/// - Protocol v1 (`version == 1`) carries zero capability bits (`selected == 0`).
/// - `max_frame` lies within [`MIN_USABLE_FRAME`]..=[`MAX_FRAME`].
fn validate_welcome(
    min: u16,
    max: u16,
    offered: u64,
    version: u16,
    selected: u64,
    max_frame: u32,
) -> Result<(), Error> {
    if !(min..=max).contains(&version) {
        return Err(Error::Invalid);
    }
    if selected & !offered != 0 {
        return Err(Error::Invalid);
    }
    if version == 1 && selected != 0 {
        return Err(Error::Invalid);
    }
    if !(MIN_USABLE_FRAME as u32..=MAX_FRAME as u32).contains(&max_frame) {
        return Err(Error::Invalid);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_welcome_enforces_frame_bounds_and_v1_capability_rules() {
        // Valid v1 (zero capabilities) and v2 (offered capabilities) contracts succeed.
        assert_eq!(
            validate_welcome(1, VERSION, ALL_CAPABILITIES, 1, 0, MIN_USABLE_FRAME as u32),
            Ok(())
        );
        assert_eq!(
            validate_welcome(
                1,
                VERSION,
                ALL_CAPABILITIES,
                2,
                CAP_MEMORY | CAP_CONTAINER,
                MAX_FRAME as u32,
            ),
            Ok(())
        );

        // Reject unusable or out-of-range max_frame values.
        assert_eq!(
            validate_welcome(1, VERSION, ALL_CAPABILITIES, 2, CAP_MEMORY, 0),
            Err(Error::Invalid)
        );
        assert_eq!(
            validate_welcome(
                1,
                VERSION,
                ALL_CAPABILITIES,
                2,
                CAP_MEMORY,
                (MIN_USABLE_FRAME as u32) - 1,
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            validate_welcome(
                1,
                VERSION,
                ALL_CAPABILITIES,
                2,
                CAP_MEMORY,
                (MAX_FRAME as u32) + 1,
            ),
            Err(Error::Invalid)
        );

        // Reject any v2 capability bits when protocol_version == 1.
        assert_eq!(
            validate_welcome(
                1,
                VERSION,
                ALL_CAPABILITIES,
                1,
                CAP_MEMORY,
                MAX_FRAME as u32
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            validate_welcome(
                1,
                VERSION,
                ALL_CAPABILITIES,
                1,
                CAP_BOOTSTRAP,
                MAX_FRAME as u32
            ),
            Err(Error::Invalid)
        );

        // Reject unoffered capabilities and out-of-range protocol versions.
        assert_eq!(
            validate_welcome(
                1,
                VERSION,
                CAP_MEMORY,
                2,
                CAP_MEMORY | CAP_POWER,
                MAX_FRAME as u32
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            validate_welcome(2, VERSION, ALL_CAPABILITIES, 1, 0, MAX_FRAME as u32),
            Err(Error::Invalid)
        );
    }
}
