//! Bounded, timeout-guarded `libkrun` control-socket client and deterministic mock.
//!
//! [`UnixControlClient`] defaults to the plain text protocol registered via
//! `krun_set_control_socket`. It supports pause, resume and explicit balloon
//! operations. The pinned provider cannot fulfill the other [`ControlTransport`]
//! contracts. JSON and HTTP are opt-in formats for custom peers and tests.

use crate::{VmmError, config::MAX_UNIX_SOCKET_PATH_BYTES, krun::to_c_string};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        io::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// Default per-request deadline for control-socket I/O (`5 seconds`).
pub const DEFAULT_CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
/// Default upper bound on control-socket response payloads (`64 KiB`).
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 64 * 1024;
/// Hard ceiling on configured `max_response_bytes` (`4 MiB`).
pub const MAX_ALLOWED_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Wire framing protocol used by [`UnixControlClient`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlProtocol {
    /// One LF-terminated request and reply per connection to pinned libkrun.
    #[default]
    Libkrun,
    /// One UTF-8 JSON request line terminated by `\n`, expecting one UTF-8 JSON
    /// response line terminated by `\n`.
    JsonLines,
    /// Minimal `HTTP/1.1` request/response over a Unix stream socket with JSON
    /// bodies (`Connection: close`).
    HttpOverUnix,
}

/// Balloon sizes in MiB. The guest may still be converging on the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BalloonSize {
    /// Requested inflation.
    pub target_mib: u32,
    /// Guest-reported inflation, rounded down to whole MiB.
    pub actual_mib: u32,
}

// libkrun converts MiB to a saturating u32 count of 4 KiB pages.
const MAX_BALLOON_MIB: u32 = u32::MAX / 256;

/// Transport-level operation. Only pause and resume map directly to libkrun.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ControlCommand {
    /// Adjust active guest memory in MiB. This target excludes inflated pages.
    ResizeMemory {
        /// Desired active guest memory in MiB (must be `>= 1`).
        target_mib: u32,
    },
    /// Adjust online guest vCPU count.
    ResizeVcpus {
        /// Desired online vCPU count (must be `>= 1`).
        target_vcpus: u32,
    },
    /// Query current active guest memory in MiB.
    QueryMemory,
    /// Pause all guest vCPUs.
    Pause,
    /// Resume all paused guest vCPUs.
    Resume,
    /// Persist a VM state snapshot into `dir`.
    Snapshot {
        /// Host directory where the VMM writes snapshot artifacts.
        dir: String,
    },
}

/// Structured result of a control operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlReply {
    /// Whether the control operation succeeded on the VMM side.
    pub ok: bool,
    /// Short machine-readable status string (e.g. `"ok"`, `"paused"`, `"resized"`).
    #[serde(default = "default_status")]
    pub status: String,
    /// Reported active guest memory in MiB when applicable.
    #[serde(default)]
    pub memory_mib: Option<u64>,
    /// Reported online vCPU count when applicable.
    #[serde(default)]
    pub vcpus: Option<u32>,
    /// Optional diagnostic detail or error description from the VMM.
    #[serde(default)]
    pub detail: Option<String>,
}

fn default_status() -> String {
    "ok".to_owned()
}

impl ControlReply {
    /// Construct a successful [`ControlReply`] with status and optional fields.
    pub fn ok(status: impl Into<String>) -> Self {
        Self {
            ok: true,
            status: status.into(),
            memory_mib: None,
            vcpus: None,
            detail: None,
        }
    }

    /// Attach a reported memory size in MiB.
    pub const fn with_memory_mib(mut self, memory_mib: u64) -> Self {
        self.memory_mib = Some(memory_mib);
        self
    }

    /// Attach a reported online vCPU count.
    pub const fn with_vcpus(mut self, vcpus: u32) -> Self {
        self.vcpus = Some(vcpus);
        self
    }

    /// Attach an informational detail string.
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

/// Abstraction over a live or mocked `libkrun` control-socket client.
pub trait ControlTransport: Send + Sync {
    /// Request a live active guest memory target in MiB.
    fn resize_memory_mib(&self, target_mib: u32) -> Result<ControlReply, VmmError>;

    /// Request a live online guest vCPU count.
    fn resize_vcpus(&self, target_vcpus: u32) -> Result<ControlReply, VmmError>;

    /// Query the current active guest memory in MiB.
    fn query_memory_mib(&self) -> Result<u64, VmmError>;

    /// Pause all guest vCPUs.
    fn pause(&self) -> Result<ControlReply, VmmError>;

    /// Resume all guest vCPUs.
    fn resume(&self) -> Result<ControlReply, VmmError>;

    /// Save a VMM snapshot to `dir`.
    fn snapshot(&self, dir: &Path) -> Result<ControlReply, VmmError>;
}

/// Bounded, timeout-guarded Unix domain socket client for `krun_set_control_socket`.
///
/// One monotonic deadline covers connect, write and read. Responses are capped
/// at `max_response_bytes` before parsing. A timeout after a write leaves the
/// outcome unknown. The client never retries a command.
#[derive(Debug, Clone)]
pub struct UnixControlClient {
    socket_path: PathBuf,
    timeout: Duration,
    max_response_bytes: usize,
    protocol: ControlProtocol,
}

/// Ergonomic alias for [`UnixControlClient`].
pub type ControlSocketClient = UnixControlClient;

impl UnixControlClient {
    /// Construct a new [`UnixControlClient`] targeting `socket_path` with
    /// [`DEFAULT_CONTROL_TIMEOUT`], [`DEFAULT_MAX_RESPONSE_BYTES`], and
    /// [`ControlProtocol::Libkrun`].
    pub fn new(socket_path: impl Into<PathBuf>) -> Result<Self, VmmError> {
        let socket_path = socket_path.into();
        validate_socket_path(&socket_path)?;
        Ok(Self {
            socket_path,
            timeout: DEFAULT_CONTROL_TIMEOUT,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            protocol: ControlProtocol::default(),
        })
    }

    /// Override the per-operation socket I/O timeout (must be non-zero and
    /// representable on the monotonic clock).
    pub fn with_timeout(mut self, timeout: Duration) -> Result<Self, VmmError> {
        if timeout.is_zero() {
            return Err(VmmError::invalid_input(
                "control_timeout",
                "timeout must be greater than zero",
            ));
        }
        if Instant::now().checked_add(timeout).is_none() {
            return Err(VmmError::invalid_input(
                "control_timeout",
                "timeout overflows monotonic clock deadline",
            ));
        }
        self.timeout = timeout;
        Ok(self)
    }

    /// Override the maximum response byte limit (`1..=MAX_ALLOWED_RESPONSE_BYTES`).
    pub fn with_max_response_bytes(mut self, max_bytes: usize) -> Result<Self, VmmError> {
        if max_bytes == 0 || max_bytes > MAX_ALLOWED_RESPONSE_BYTES {
            return Err(VmmError::invalid_input(
                "max_response_bytes",
                format!("must be between 1 and {MAX_ALLOWED_RESPONSE_BYTES} bytes"),
            ));
        }
        self.max_response_bytes = max_bytes;
        Ok(self)
    }

    /// Select a wire format explicitly. The client never retries another format.
    pub const fn with_protocol(mut self, protocol: ControlProtocol) -> Self {
        self.protocol = protocol;
        self
    }

    /// Return the configured control socket path.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Return the configured per-operation timeout.
    pub const fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Return the configured wire framing protocol.
    pub const fn protocol(&self) -> ControlProtocol {
        self.protocol
    }

    /// Request balloon inflation in MiB. Zero deflates fully. An acknowledgement
    /// confirms the target only. Use [`Self::query_balloon_mib`] to check progress.
    pub fn set_balloon_mib(&self, target_mib: u32) -> Result<(), VmmError> {
        if target_mib > MAX_BALLOON_MIB {
            return Err(VmmError::invalid_input(
                "target_mib",
                "balloon target exceeds the device page count",
            ));
        }
        let reply =
            self.libkrun_reply(None, "set_balloon_mib", &format!("BALLOON {target_mib}\n"))?;
        if reply != format!("OK balloon target {target_mib} MiB\n") {
            return Err(VmmError::control_socket(
                "set_balloon_mib",
                "unexpected balloon acknowledgement",
            ));
        }
        Ok(())
    }

    /// Read the balloon target and actual inflation. Neither is active guest RAM.
    pub fn query_balloon_mib(&self) -> Result<BalloonSize, VmmError> {
        let reply = self.libkrun_reply(None, "query_balloon_mib", "BALLOON\n")?;
        parse_balloon_size(&reply).ok_or_else(|| {
            VmmError::control_socket("query_balloon_mib", "invalid balloon size reply")
        })
    }

    /// Request an active guest memory target in MiB (custom peers only).
    pub fn resize_memory_mib(&self, target_mib: u32) -> Result<ControlReply, VmmError> {
        if target_mib == 0 {
            return Err(VmmError::invalid_input(
                "target_mib",
                "memory resize target must be at least 1 MiB",
            ));
        }
        self.send_command(
            "resize_memory_mib",
            &ControlCommand::ResizeMemory { target_mib },
        )
    }

    /// Request an online guest vCPU count (custom peers only).
    pub fn resize_vcpus(&self, target_vcpus: u32) -> Result<ControlReply, VmmError> {
        if target_vcpus == 0 {
            return Err(VmmError::invalid_input(
                "target_vcpus",
                "vCPU resize target must be at least 1",
            ));
        }
        self.send_command(
            "resize_vcpus",
            &ControlCommand::ResizeVcpus { target_vcpus },
        )
    }

    /// Query the current active guest memory in MiB (custom peers only).
    pub fn query_memory_mib(&self) -> Result<u64, VmmError> {
        let reply = self.send_command("query_memory_mib", &ControlCommand::QueryMemory)?;
        reply.memory_mib.ok_or_else(|| {
            VmmError::control_socket(
                "query_memory_mib",
                "VMM control reply did not include 'memory_mib'",
            )
        })
    }

    /// Pause all guest vCPUs.
    pub fn pause(&self) -> Result<ControlReply, VmmError> {
        self.send_command("pause", &ControlCommand::Pause)
    }

    /// Resume all guest vCPUs.
    pub fn resume(&self) -> Result<ControlReply, VmmError> {
        self.send_command("resume", &ControlCommand::Resume)
    }

    /// Persist a VM snapshot into `dir` (custom peers only).
    pub fn snapshot(&self, dir: &Path) -> Result<ControlReply, VmmError> {
        let dir_str = validate_snapshot_dir(dir)?;
        self.send_command(
            "snapshot",
            &ControlCommand::Snapshot {
                dir: dir_str.to_owned(),
            },
        )
    }

    /// Execute a single control command over an already-connected `UnixStream`
    /// (useful for `UnixStream::pair()` testing and custom connection managers).
    pub fn exchange_on_stream(
        &self,
        stream: &mut UnixStream,
        operation: &'static str,
        command: &ControlCommand,
    ) -> Result<ControlReply, VmmError> {
        self.exchange_command(Some(stream), operation, command)
    }

    fn send_command(
        &self,
        operation: &'static str,
        command: &ControlCommand,
    ) -> Result<ControlReply, VmmError> {
        self.exchange_command(None, operation, command)
    }

    fn exchange_command(
        &self,
        stream: Option<&mut UnixStream>,
        operation: &'static str,
        command: &ControlCommand,
    ) -> Result<ControlReply, VmmError> {
        let reply = match self.protocol {
            ControlProtocol::Libkrun => {
                // Reject unsupported operations before connecting, even for
                // callers using exchange_on_stream with a custom operation name.
                let (request, expected, status) = match command {
                    ControlCommand::Pause => ("PAUSE\n", "OK paused\n", "paused"),
                    ControlCommand::Resume => ("RESUME\n", "OK running\n", "running"),
                    ControlCommand::ResizeMemory { .. }
                    | ControlCommand::QueryMemory
                    | ControlCommand::ResizeVcpus { .. }
                    | ControlCommand::Snapshot { .. } => {
                        return Err(VmmError::control_socket(
                            operation,
                            "unsupported operation for pinned libkrun",
                        ));
                    }
                };
                if self.libkrun_reply(stream, operation, request)? != expected {
                    return Err(VmmError::control_socket(
                        operation,
                        "unexpected libkrun acknowledgement",
                    ));
                }
                ControlReply::ok(status)
            }
            ControlProtocol::JsonLines => {
                let request = encode_json_request(command)?;
                parse_json_reply(&self.exchange_bytes(stream, operation, &request)?)?
            }
            ControlProtocol::HttpOverUnix => {
                let request = encode_http_request(command)?;
                parse_http_reply(
                    operation,
                    &self.exchange_bytes(stream, operation, &request)?,
                )?
            }
        };

        if !reply.ok {
            let detail = reply
                .detail
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(reply.status.as_str());
            return Err(VmmError::control_socket(operation, detail.to_owned()));
        }

        Ok(reply)
    }

    fn libkrun_reply(
        &self,
        stream: Option<&mut UnixStream>,
        operation: &'static str,
        request: &str,
    ) -> Result<String, VmmError> {
        if self.protocol != ControlProtocol::Libkrun {
            return Err(VmmError::control_socket(
                operation,
                "balloon commands require libkrun",
            ));
        }
        let bytes = self.exchange_bytes(stream, operation, request.as_bytes())?;
        let reply = String::from_utf8(bytes)
            .map_err(|_| VmmError::control_socket(operation, "invalid libkrun reply encoding"))?;
        if let Some(error) = reply.strip_prefix("ERR ") {
            let reason = error
                .strip_suffix('\n')
                .filter(|line| !line.is_empty() && !line.chars().any(char::is_control))
                .unwrap_or("malformed libkrun error");
            return Err(VmmError::control_socket(operation, reason));
        }
        Ok(reply)
    }

    fn exchange_bytes(
        &self,
        stream: Option<&mut UnixStream>,
        operation: &'static str,
        request: &[u8],
    ) -> Result<Vec<u8>, VmmError> {
        let deadline = compute_deadline(self.timeout, operation)?;
        let mut connection;
        let stream = match stream {
            Some(stream) => stream,
            None => {
                connection =
                    connect_unix_stream_with_deadline(&self.socket_path, deadline, operation)?;
                &mut connection
            }
        };
        apply_initial_timeouts(stream, deadline, operation)?;
        write_all_with_deadline(stream, request, deadline, operation)?;

        match self.protocol {
            ControlProtocol::JsonLines => {
                read_line_bounded(stream, self.max_response_bytes, deadline, operation)
            }
            // The pinned handle_control_stream writes one reply and drops
            // the connection. Check the whole frame, including its final LF.
            ControlProtocol::Libkrun | ControlProtocol::HttpOverUnix => {
                read_to_eof_bounded(stream, self.max_response_bytes, deadline, operation)
            }
        }
    }
}

fn parse_balloon_size(reply: &str) -> Option<BalloonSize> {
    fn parse_mib(value: &str) -> Option<u32> {
        let mib = value.parse::<u32>().ok()?;
        (mib <= MAX_BALLOON_MIB && value == mib.to_string()).then_some(mib)
    }
    let (target, actual) = reply
        .strip_prefix("OK target=")?
        .strip_suffix('\n')?
        .split_once(" actual=")?;
    Some(BalloonSize {
        target_mib: parse_mib(target)?,
        actual_mib: parse_mib(actual)?,
    })
}

impl ControlTransport for UnixControlClient {
    fn resize_memory_mib(&self, target_mib: u32) -> Result<ControlReply, VmmError> {
        Self::resize_memory_mib(self, target_mib)
    }

    fn resize_vcpus(&self, target_vcpus: u32) -> Result<ControlReply, VmmError> {
        Self::resize_vcpus(self, target_vcpus)
    }

    fn query_memory_mib(&self) -> Result<u64, VmmError> {
        Self::query_memory_mib(self)
    }

    fn pause(&self) -> Result<ControlReply, VmmError> {
        Self::pause(self)
    }

    fn resume(&self) -> Result<ControlReply, VmmError> {
        Self::resume(self)
    }

    fn snapshot(&self, dir: &Path) -> Result<ControlReply, VmmError> {
        Self::snapshot(self, dir)
    }
}

fn validate_socket_path(path: &Path) -> Result<&str, VmmError> {
    let path_str = path.to_str().ok_or_else(|| {
        VmmError::invalid_input("control_socket", "socket path must be valid UTF-8")
    })?;
    if path_str.trim().is_empty() {
        return Err(VmmError::invalid_input(
            "control_socket",
            "socket path must not be empty",
        ));
    }
    let _ = to_c_string("control_socket", path_str)?;
    if path_str.len() > MAX_UNIX_SOCKET_PATH_BYTES {
        return Err(VmmError::invalid_input(
            "control_socket",
            format!(
                "Unix socket path length {} exceeds macOS limit of {} bytes",
                path_str.len(),
                MAX_UNIX_SOCKET_PATH_BYTES
            ),
        ));
    }
    Ok(path_str)
}

fn validate_snapshot_dir(dir: &Path) -> Result<&str, VmmError> {
    let dir_str = dir.to_str().ok_or_else(|| {
        VmmError::invalid_input("snapshot_dir", "snapshot path must be valid UTF-8")
    })?;
    if dir_str.trim().is_empty() {
        return Err(VmmError::invalid_input(
            "snapshot_dir",
            "snapshot directory path must not be empty",
        ));
    }
    let _ = to_c_string("snapshot_dir", dir_str)?;
    Ok(dir_str)
}

fn compute_deadline(timeout: Duration, operation: &'static str) -> Result<Instant, VmmError> {
    Instant::now().checked_add(timeout).ok_or_else(|| {
        VmmError::control_socket(
            operation,
            "control socket timeout overflows monotonic clock deadline",
        )
    })
}

fn remaining_timeout(deadline: Instant, operation: &'static str) -> Result<Duration, VmmError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| {
            VmmError::control_socket(
                operation,
                "control socket request timed out before completion",
            )
        })
}

fn build_unix_sockaddr(path: &Path) -> io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    let path_bytes = path.as_os_str().as_bytes();
    if path_bytes.is_empty() || path_bytes.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unix socket path must be non-empty and NUL-free",
        ));
    }
    // SAFETY: `libc::sockaddr_un` is a POD C struct; zero-initialization leaves
    // `sun_path` NUL-terminated after copying strictly fewer than `sun_path.len()` bytes.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if path_bytes.len() >= addr.sun_path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Unix socket path length {} exceeds sockaddr_un capacity {}",
                path_bytes.len(),
                addr.sun_path.len() - 1
            ),
        ));
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (dst, &src) in addr.sun_path.iter_mut().zip(path_bytes.iter()) {
        *dst = src as libc::c_char;
    }
    let sun_path_offset = std::mem::offset_of!(libc::sockaddr_un, sun_path);
    let addr_len = sun_path_offset + path_bytes.len() + 1;
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly",
        target_os = "ios",
    ))]
    {
        addr.sun_len = u8::try_from(addr_len).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "sockaddr_un length exceeds u8")
        })?;
    }
    let socklen = libc::socklen_t::try_from(addr_len).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "sockaddr_un length exceeds socklen_t",
        )
    })?;
    Ok((addr, socklen))
}

fn set_nonblocking(fd: RawFd, nonblocking: bool) -> io::Result<()> {
    // SAFETY: `fd` is a valid open file descriptor owned by the caller.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    let new_flags = if nonblocking {
        flags | libc::O_NONBLOCK
    } else {
        flags & !libc::O_NONBLOCK
    };
    if new_flags == flags {
        return Ok(());
    }
    // SAFETY: `fd` is a valid open file descriptor owned by the caller.
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, new_flags) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn create_nonblocking_unix_socket() -> io::Result<OwnedFd> {
    #[cfg(target_os = "linux")]
    let sock_type = libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
    #[cfg(not(target_os = "linux"))]
    let sock_type = libc::SOCK_STREAM;

    // SAFETY: Creates an AF_UNIX stream socket with standard POSIX arguments.
    let fd = unsafe { libc::socket(libc::AF_UNIX, sock_type, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a newly created, uniquely owned non-negative file descriptor.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };

    // Mark FD_CLOEXEC so child processes never inherit the control socket.
    #[cfg(not(target_os = "linux"))]
    {
        // SAFETY: `owned` is a valid open socket fd.
        let fd_flags = unsafe { libc::fcntl(owned.as_raw_fd(), libc::F_GETFD) };
        if fd_flags < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `owned` is a valid open socket fd.
        if unsafe {
            libc::fcntl(
                owned.as_raw_fd(),
                libc::F_SETFD,
                fd_flags | libc::FD_CLOEXEC,
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
    }

    #[cfg(target_os = "macos")]
    {
        let enable: libc::c_int = 1;
        // SAFETY: `owned` is a valid socket fd and `enable` is a valid `c_int` option value.
        let rc = unsafe {
            libc::setsockopt(
                owned.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&enable as *const libc::c_int).cast::<libc::c_void>(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
    }

    #[cfg(not(target_os = "linux"))]
    set_nonblocking(owned.as_raw_fd(), true)?;
    Ok(owned)
}

fn wait_connect_ready(
    fd: RawFd,
    deadline: Instant,
    operation: &'static str,
    connect_context: &'static str,
    cancel: Option<&AtomicBool>,
) -> Result<(), VmmError> {
    loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return Err(VmmError::supervisor(
                operation,
                format!("cancelled during {operation}"),
            ));
        }
        let rem = remaining_timeout(deadline, operation)?;
        let poll_slice = if cancel.is_some() {
            rem.min(Duration::from_millis(50))
        } else {
            rem
        };
        let timeout_ms: libc::c_int =
            poll_slice.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: `pfd` points to a single valid `pollfd` entry for `fd`.
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc == 0 {
            let _ = remaining_timeout(deadline, operation)?;
            continue;
        }
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(VmmError::Io {
                context: "waiting for libkrun control socket connect",
                source: err,
            });
        }

        let mut so_err: libc::c_int = 0;
        let mut opt_len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: `so_err` and `opt_len` are valid stack locations for `getsockopt(SO_ERROR)`.
        let gso_rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&mut so_err as *mut libc::c_int).cast::<libc::c_void>(),
                &mut opt_len,
            )
        };
        if gso_rc < 0 {
            return Err(VmmError::Io {
                context: "checking libkrun control socket connect status",
                source: io::Error::last_os_error(),
            });
        }
        if so_err == 0 {
            return Ok(());
        }
        return Err(VmmError::Io {
            context: connect_context,
            source: io::Error::from_raw_os_error(so_err),
        });
    }
}

fn connect_unix_stream_with_deadline(
    path: &Path,
    deadline: Instant,
    operation: &'static str,
) -> Result<UnixStream, VmmError> {
    connect_unix_stream_with_deadline_cancelable(
        path,
        deadline,
        operation,
        "connecting to libkrun control socket",
        None,
    )
}

pub(crate) fn connect_unix_stream_with_deadline_cancelable(
    path: &Path,
    deadline: Instant,
    operation: &'static str,
    connect_context: &'static str,
    cancel: Option<&AtomicBool>,
) -> Result<UnixStream, VmmError> {
    if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        return Err(VmmError::supervisor(
            operation,
            format!("cancelled during {operation}"),
        ));
    }
    let _ = remaining_timeout(deadline, operation)?;
    let (addr, addr_len) = build_unix_sockaddr(path).map_err(|source| VmmError::Io {
        context: "building Unix control socket address",
        source,
    })?;
    let owned = create_nonblocking_unix_socket().map_err(|source| VmmError::Io {
        context: "creating non-blocking Unix control socket",
        source,
    })?;

    loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            return Err(VmmError::supervisor(
                operation,
                format!("cancelled during {operation}"),
            ));
        }
        let rem = remaining_timeout(deadline, operation)?;
        // SAFETY: `owned` is a valid AF_UNIX socket fd and `addr` is initialized
        // for `addr_len` bytes.
        let rc = unsafe {
            libc::connect(
                owned.as_raw_fd(),
                (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
                addr_len,
            )
        };
        if rc == 0 {
            break;
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(code) if code == libc::EINTR => continue,
            Some(code) if code == libc::EINPROGRESS => {
                wait_connect_ready(
                    owned.as_raw_fd(),
                    deadline,
                    operation,
                    connect_context,
                    cancel,
                )?;
                break;
            }
            Some(code) if code == libc::EAGAIN || code == libc::EWOULDBLOCK => {
                // On Linux (and some BSDs), non-blocking AF_UNIX `connect(2)` returns
                // `EAGAIN` when the listener backlog is saturated instead of queueing.
                // Retry bounded by the caller's monotonic deadline and optional cancel flag.
                std::thread::sleep(rem.min(Duration::from_millis(5)));
                continue;
            }
            _ => {
                return Err(VmmError::Io {
                    context: connect_context,
                    source: err,
                });
            }
        }
    }

    set_nonblocking(owned.as_raw_fd(), false).map_err(|source| VmmError::Io {
        context: "restoring blocking mode on control socket",
        source,
    })?;
    Ok(UnixStream::from(owned))
}

/// Probe whether a Unix domain stream socket at `path` has a live listener
/// without blocking.
/// Probe whether a Unix domain stream socket at `path` currently responds as live.
///
/// NOTE: On macOS/XNU, `connect(2)` on a listening `AF_UNIX` socket whose accept
/// backlog is full returns `ECONNREFUSED` immediately (indistinguishable from a
/// dead socket). Production socket claiming in `live_boot::claim_unix_socket`
/// therefore fails closed on any existing path rather than probing and unlinking.
#[cfg(test)]
pub(crate) fn probe_unix_socket_live(path: &Path) -> io::Result<bool> {
    let (addr, addr_len) = build_unix_sockaddr(path)?;
    let owned = create_nonblocking_unix_socket()?;
    loop {
        // SAFETY: `owned` is a valid AF_UNIX socket fd and `addr` is initialized
        // for `addr_len` bytes.
        let rc = unsafe {
            libc::connect(
                owned.as_raw_fd(),
                (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
                addr_len,
            )
        };
        if rc == 0 {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(code) if code == libc::EINTR => continue,
            Some(code)
                if code == libc::EINPROGRESS
                    || code == libc::EAGAIN
                    || code == libc::EWOULDBLOCK =>
            {
                return Ok(true);
            }
            Some(code) if code == libc::ECONNREFUSED || code == libc::ENOENT => {
                return Ok(false);
            }
            _ => return Err(err),
        }
    }
}

fn clamp_socket_timeout(rem: Duration) -> Duration {
    // POSIX `struct timeval` has microsecond resolution; a zero `timeval`
    // disables socket timeouts, so enforce a 1us floor while remaining > 0.
    rem.max(Duration::from_micros(1))
}

fn apply_initial_timeouts(
    stream: &UnixStream,
    deadline: Instant,
    operation: &'static str,
) -> Result<(), VmmError> {
    let rem = clamp_socket_timeout(remaining_timeout(deadline, operation)?);
    stream
        .set_read_timeout(Some(rem))
        .map_err(|source| VmmError::Io {
            context: "setting control socket read timeout",
            source,
        })?;
    stream
        .set_write_timeout(Some(rem))
        .map_err(|source| VmmError::Io {
            context: "setting control socket write timeout",
            source,
        })?;
    Ok(())
}

fn refresh_read_timeout(stream: &UnixStream, rem: Duration) {
    // Best-effort refresh: on macOS (XNU), `setsockopt(SO_RCVTIMEO)` returns
    // `EINVAL` once the peer has already closed its end even while unread
    // reply bytes remain buffered in the kernel socket queue.
    let _ = stream.set_read_timeout(Some(clamp_socket_timeout(rem)));
}

fn refresh_write_timeout(stream: &UnixStream, rem: Duration) {
    let _ = stream.set_write_timeout(Some(clamp_socket_timeout(rem)));
}

fn encode_json_request(command: &ControlCommand) -> Result<Vec<u8>, VmmError> {
    let mut bytes = serde_json::to_vec(command).map_err(|err| VmmError::Json {
        context: "serializing control socket command",
        reason: err.to_string(),
    })?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn encode_http_request(command: &ControlCommand) -> Result<Vec<u8>, VmmError> {
    let (method, endpoint, body) = match command {
        ControlCommand::ResizeMemory { target_mib } => (
            "POST",
            "/v1/memory",
            serde_json::to_string(&serde_json::json!({ "target_mib": target_mib })),
        ),
        ControlCommand::ResizeVcpus { target_vcpus } => (
            "POST",
            "/v1/vcpus",
            serde_json::to_string(&serde_json::json!({ "target_vcpus": target_vcpus })),
        ),
        ControlCommand::QueryMemory => ("GET", "/v1/memory", Ok(String::new())),
        ControlCommand::Pause => ("POST", "/v1/pause", Ok(String::new())),
        ControlCommand::Resume => ("POST", "/v1/resume", Ok(String::new())),
        ControlCommand::Snapshot { dir } => (
            "POST",
            "/v1/snapshot",
            serde_json::to_string(&serde_json::json!({ "dir": dir })),
        ),
    };
    let body = body.map_err(|err| VmmError::Json {
        context: "serializing HTTP control socket body",
        reason: err.to_string(),
    })?;
    let req = if body.is_empty() {
        format!(
            "{method} {endpoint} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        )
    } else {
        format!(
            "{method} {endpoint} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    Ok(req.into_bytes())
}

fn write_all_with_deadline(
    stream: &mut UnixStream,
    mut buf: &[u8],
    deadline: Instant,
    operation: &'static str,
) -> Result<(), VmmError> {
    while !buf.is_empty() {
        let rem = remaining_timeout(deadline, operation)?;
        refresh_write_timeout(stream, rem);
        match stream.write(buf) {
            Ok(0) => {
                return Err(VmmError::control_socket(
                    operation,
                    "control socket closed while writing request",
                ));
            }
            Ok(n) => buf = &buf[n..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                return Err(VmmError::control_socket(
                    operation,
                    "timed out writing request to control socket",
                ));
            }
            Err(source) => {
                return Err(VmmError::Io {
                    context: "writing control socket request",
                    source,
                });
            }
        }
    }
    stream.flush().map_err(|source| VmmError::Io {
        context: "flushing control socket request",
        source,
    })
}

fn read_line_bounded(
    stream: &mut UnixStream,
    max_bytes: usize,
    deadline: Instant,
    operation: &'static str,
) -> Result<Vec<u8>, VmmError> {
    let mut out = Vec::new();
    let mut byte = [0u8; 1];

    loop {
        let rem = remaining_timeout(deadline, operation)?;
        refresh_read_timeout(stream, rem);
        match stream.read(&mut byte) {
            Ok(0) => {
                if out.is_empty() {
                    return Err(VmmError::control_socket(
                        operation,
                        "control socket closed before sending a reply",
                    ));
                }
                break;
            }
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                if out.len() >= max_bytes {
                    return Err(VmmError::control_socket(
                        operation,
                        format!("control socket reply exceeds maximum of {max_bytes} bytes"),
                    ));
                }
                out.push(byte[0]);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                return Err(VmmError::control_socket(
                    operation,
                    "timed out waiting for control socket reply",
                ));
            }
            Err(source) => {
                return Err(VmmError::Io {
                    context: "reading control socket reply",
                    source,
                });
            }
        }
    }

    if out.last() == Some(&b'\r') {
        out.pop();
    }
    Ok(out)
}

fn read_to_eof_bounded(
    stream: &mut UnixStream,
    max_bytes: usize,
    deadline: Instant,
    operation: &'static str,
) -> Result<Vec<u8>, VmmError> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 1024];

    loop {
        let rem = remaining_timeout(deadline, operation)?;
        refresh_read_timeout(stream, rem);
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if out.len().saturating_add(n) > max_bytes {
                    return Err(VmmError::control_socket(
                        operation,
                        format!("control socket reply exceeds maximum of {max_bytes} bytes"),
                    ));
                }
                out.extend_from_slice(&chunk[..n]);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                return Err(VmmError::control_socket(
                    operation,
                    "timed out reading reply from control socket",
                ));
            }
            Err(source) => {
                return Err(VmmError::Io {
                    context: "reading control socket reply",
                    source,
                });
            }
        }
    }

    if out.is_empty() {
        return Err(VmmError::control_socket(
            operation,
            "control socket closed before sending a reply",
        ));
    }
    Ok(out)
}

fn parse_json_reply(bytes: &[u8]) -> Result<ControlReply, VmmError> {
    serde_json::from_slice(bytes).map_err(|err| VmmError::Json {
        context: "parsing control socket JSON reply",
        reason: err.to_string(),
    })
}

fn parse_http_reply(operation: &'static str, raw: &[u8]) -> Result<ControlReply, VmmError> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| {
            VmmError::control_socket(operation, "malformed HTTP reply: missing header terminator")
        })?;
    let header_bytes = &raw[..sep];
    let body_bytes = &raw[sep + 4..];

    let header_str = std::str::from_utf8(header_bytes).map_err(|_| {
        VmmError::control_socket(operation, "malformed HTTP reply: headers are not UTF-8")
    })?;
    let status_line = header_str.lines().next().ok_or_else(|| {
        VmmError::control_socket(operation, "malformed HTTP reply: empty status line")
    })?;
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    let code_str = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        return Err(VmmError::control_socket(
            operation,
            format!("malformed HTTP status line: '{status_line}'"),
        ));
    }
    let status_code: u16 = code_str.parse().map_err(|_| {
        VmmError::control_socket(operation, format!("invalid HTTP status code '{code_str}'"))
    })?;

    if !(200..300).contains(&status_code) {
        let body_preview = String::from_utf8_lossy(body_bytes).trim().to_owned();
        let detail = if body_preview.is_empty() {
            format!("HTTP status {status_code}")
        } else {
            format!("HTTP status {status_code}: {body_preview}")
        };
        return Err(VmmError::control_socket(operation, detail));
    }

    if body_bytes.is_empty() {
        return Ok(ControlReply::ok(format!("http_{status_code}")));
    }

    parse_json_reply(body_bytes)
}

/// Recorded control-socket invocation captured by [`MockControlClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlCallRecord {
    /// `resize_memory_mib(target_mib)` was invoked.
    ResizeMemoryMib {
        /// Requested active guest memory target in MiB.
        target_mib: u32,
    },
    /// `resize_vcpus(target_vcpus)` was invoked.
    ResizeVcpus {
        /// Requested online vCPU target.
        target_vcpus: u32,
    },
    /// `query_memory_mib()` was invoked.
    QueryMemoryMib,
    /// `pause()` was invoked.
    Pause,
    /// `resume()` was invoked.
    Resume,
    /// `snapshot(dir)` was invoked.
    Snapshot {
        /// Requested host snapshot directory.
        dir: PathBuf,
    },
}

#[derive(Debug)]
struct MockControlState {
    memory_mib: u64,
    vcpus: u32,
    paused: bool,
    snapshots: Vec<PathBuf>,
    calls: Vec<ControlCallRecord>,
    injected_errors: BTreeMap<String, String>,
}

/// Deterministic in-memory mock implementing [`ControlTransport`] for host
/// unit and supervisor integration tests.
#[derive(Debug)]
pub struct MockControlClient {
    state: Mutex<MockControlState>,
}

impl Default for MockControlClient {
    fn default() -> Self {
        Self::new(2048, 2)
    }
}

impl MockControlClient {
    /// Construct a new [`MockControlClient`] with initial guest RAM (MiB) and vCPUs.
    pub fn new(initial_memory_mib: u64, initial_vcpus: u32) -> Self {
        Self {
            state: Mutex::new(MockControlState {
                memory_mib: initial_memory_mib,
                vcpus: initial_vcpus,
                paused: false,
                snapshots: Vec::new(),
                calls: Vec::new(),
                injected_errors: BTreeMap::new(),
            }),
        }
    }

    /// Inject a deterministic [`VmmError::ControlSocket`] error for `operation`
    /// (e.g. `"resize_memory_mib"`, `"resize_vcpus"`, `"query_memory_mib"`,
    /// `"pause"`, `"resume"`, `"snapshot"`).
    pub fn inject_error(&self, operation: impl Into<String>, reason: impl Into<String>) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state
            .injected_errors
            .insert(operation.into(), reason.into());
    }

    /// Remove a previously injected error for `operation`.
    pub fn clear_error(&self, operation: &str) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.injected_errors.remove(operation);
    }

    /// Return the current mock active guest memory in MiB.
    pub fn current_memory_mib(&self) -> u64 {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.memory_mib
    }

    /// Return the current mock online vCPU count.
    pub fn current_vcpus(&self) -> u32 {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.vcpus
    }

    /// Return whether guest vCPUs are currently paused in the mock.
    pub fn is_paused(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.paused
    }

    /// Return all snapshot directories recorded by the mock.
    pub fn snapshots(&self) -> Vec<PathBuf> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.snapshots.clone()
    }

    /// Return the ordered transcript of recorded control-socket calls.
    pub fn calls(&self) -> Vec<ControlCallRecord> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.calls.clone()
    }

    fn check_injected(state: &MockControlState, operation: &'static str) -> Result<(), VmmError> {
        if let Some(reason) = state.injected_errors.get(operation) {
            return Err(VmmError::control_socket(operation, reason.clone()));
        }
        Ok(())
    }
}

impl ControlTransport for MockControlClient {
    fn resize_memory_mib(&self, target_mib: u32) -> Result<ControlReply, VmmError> {
        if target_mib == 0 {
            return Err(VmmError::invalid_input(
                "target_mib",
                "memory resize target must be at least 1 MiB",
            ));
        }
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state
            .calls
            .push(ControlCallRecord::ResizeMemoryMib { target_mib });
        Self::check_injected(&state, "resize_memory_mib")?;
        state.memory_mib = u64::from(target_mib);
        Ok(ControlReply::ok("resized").with_memory_mib(state.memory_mib))
    }

    fn resize_vcpus(&self, target_vcpus: u32) -> Result<ControlReply, VmmError> {
        if target_vcpus == 0 {
            return Err(VmmError::invalid_input(
                "target_vcpus",
                "vCPU resize target must be at least 1",
            ));
        }
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state
            .calls
            .push(ControlCallRecord::ResizeVcpus { target_vcpus });
        Self::check_injected(&state, "resize_vcpus")?;
        state.vcpus = target_vcpus;
        Ok(ControlReply::ok("resized").with_vcpus(state.vcpus))
    }

    fn query_memory_mib(&self) -> Result<u64, VmmError> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.calls.push(ControlCallRecord::QueryMemoryMib);
        Self::check_injected(&state, "query_memory_mib")?;
        Ok(state.memory_mib)
    }

    fn pause(&self) -> Result<ControlReply, VmmError> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.calls.push(ControlCallRecord::Pause);
        Self::check_injected(&state, "pause")?;
        state.paused = true;
        Ok(ControlReply::ok("paused"))
    }

    fn resume(&self) -> Result<ControlReply, VmmError> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.calls.push(ControlCallRecord::Resume);
        Self::check_injected(&state, "resume")?;
        state.paused = false;
        Ok(ControlReply::ok("resumed"))
    }

    fn snapshot(&self, dir: &Path) -> Result<ControlReply, VmmError> {
        let _ = validate_snapshot_dir(dir)?;
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.calls.push(ControlCallRecord::Snapshot {
            dir: dir.to_path_buf(),
        });
        Self::check_injected(&state, "snapshot")?;
        state.snapshots.push(dir.to_path_buf());
        Ok(ControlReply::ok("snapshot_saved").with_detail(dir.display().to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::{BufRead, BufReader},
        os::unix::net::UnixListener,
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        },
        thread,
    };

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestSocketDir {
        path: PathBuf,
    }

    impl TestSocketDir {
        fn new(prefix: &str) -> Self {
            let base = if Path::new("/tmp").is_dir() {
                PathBuf::from("/tmp")
            } else {
                std::env::temp_dir()
            };
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("{prefix}-{}-{seq}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create socket tempdir");
            Self { path }
        }

        fn socket(&self, name: &str) -> PathBuf {
            self.path.join(name)
        }
    }

    impl Drop for TestSocketDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn default_protocol_matches_pinned_libkrun() {
        let dir = TestSocketDir::new("hack-vmm-plain");
        let sock = dir.socket("ctl.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            for (request, reply) in [
                ("PAUSE\n", "OK paused\n"),
                ("RESUME\n", "OK running\n"),
                ("BALLOON 512\n", "OK balloon target 512 MiB\n"),
                ("BALLOON\n", "OK target=512 actual=123\n"),
                ("BALLOON 0\n", "OK balloon target 0 MiB\n"),
                ("BALLOON 1\n", "OK balloon target 2 MiB\n"),
                ("BALLOON\n", "ERR ENODEV no balloon device\n"),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                assert_eq!(line, request);
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });

        let client = ControlSocketClient::new(&sock).unwrap();
        assert_eq!(client.protocol(), ControlProtocol::Libkrun);
        assert_eq!(client.pause().unwrap(), ControlReply::ok("paused"));
        assert_eq!(client.resume().unwrap(), ControlReply::ok("running"));
        client.set_balloon_mib(512).unwrap();
        assert_eq!(
            client.query_balloon_mib().unwrap(),
            BalloonSize {
                target_mib: 512,
                actual_mib: 123
            }
        );
        client.set_balloon_mib(0).unwrap();
        assert!(matches!(
            client.set_balloon_mib(1),
            Err(VmmError::ControlSocket {
                operation: "set_balloon_mib",
                ..
            })
        ));
        assert!(matches!(
            client.query_balloon_mib(),
            Err(VmmError::ControlSocket { operation: "query_balloon_mib", reason })
                if reason == "ENODEV no balloon device"
        ));
        server.join().unwrap();
    }

    #[test]
    fn libkrun_rejects_unsupported_operations_before_io() {
        let dir = TestSocketDir::new("hack-vmm-unsupported");
        let sock = dir.socket("ctl.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = UnixControlClient::new(&sock).unwrap();
        for error in [
            client.resize_memory_mib(512).unwrap_err(),
            client.query_memory_mib().unwrap_err(),
            client.resize_vcpus(2).unwrap_err(),
            client.snapshot(Path::new("snap\nRESUME")).unwrap_err(),
        ] {
            assert!(matches!(error, VmmError::ControlSocket { reason, .. }
                if reason.contains("unsupported")));
        }
        assert!(matches!(
            client.set_balloon_mib(MAX_BALLOON_MIB + 1),
            Err(VmmError::InvalidInput { .. })
        ));
        for protocol in [ControlProtocol::JsonLines, ControlProtocol::HttpOverUnix] {
            let custom = client.clone().with_protocol(protocol);
            assert!(custom.set_balloon_mib(0).is_err());
            assert!(custom.query_balloon_mib().is_err());
        }
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );

        let (mut stream, mut peer) = UnixStream::pair().unwrap();
        assert!(
            client
                .exchange_on_stream(
                    &mut stream,
                    "pause",
                    &ControlCommand::ResizeMemory { target_mib: 512 }
                )
                .is_err()
        );
        peer.set_nonblocking(true).unwrap();
        assert_eq!(
            peer.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn libkrun_requires_exact_bounded_replies() {
        let client = UnixControlClient::new("/tmp/unused.sock")
            .unwrap()
            .with_max_response_bytes(16)
            .unwrap();
        for (reply, expected_error) in [
            (&b"OK running\n"[..], "unexpected"),
            (b"OK paused", "unexpected"),
            (b"OK paused\r\n", "unexpected"),
            (b"OK paused\nOK\n", "unexpected"),
            (b"OK paused\nextra!!", "exceeds"),
            (b"\xff\n", "encoding"),
            (b"ERR EIO busy\n", "EIO busy"),
            (b"ERR EIO\nOK\n", "malformed"),
            (b"", "closed"),
        ] {
            let (mut stream, mut peer) = UnixStream::pair().unwrap();
            peer.write_all(reply).unwrap();
            peer.shutdown(std::net::Shutdown::Write).unwrap();
            let err = client
                .exchange_on_stream(&mut stream, "pause", &ControlCommand::Pause)
                .unwrap_err();
            assert!(
                matches!(&err, VmmError::ControlSocket { operation: "pause", reason }
                if reason.contains(expected_error)),
                "{reply:?}: {err}"
            );
        }

        for reply in [
            "OK target=0 actual=1",
            "OK target=1 actual=2 extra\n",
            "OK target=1 actual=-2\n",
            "OK target=+1 actual=2\n",
            "OK target=1 actual=16777216\n",
            "OK actual=0 target=1\n",
            "OK balloon target 1 MiB\n",
        ] {
            assert_eq!(parse_balloon_size(reply), None, "{reply:?}");
        }
    }

    #[test]
    fn json_lines_round_trip_over_real_unix_listener() {
        let dir = TestSocketDir::new("hack-vmm-ctl-jl");
        let sock_path = dir.socket("ctl.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind unix listener");

        let received = Arc::new(Mutex::new(Vec::<ControlCommand>::new()));
        let server_received = Arc::clone(&received);

        let server = thread::spawn(move || {
            let mut mem_mib = 2048u64;
            for _ in 0..6 {
                let (mut stream, _) = listener.accept().expect("accept client");
                let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
                let mut line = String::new();
                reader.read_line(&mut line).expect("read request line");
                let cmd: ControlCommand = serde_json::from_str(&line).expect("parse cmd");
                server_received.lock().unwrap().push(cmd.clone());

                let reply = match cmd {
                    ControlCommand::ResizeMemory { target_mib } => {
                        mem_mib = u64::from(target_mib);
                        ControlReply::ok("resized").with_memory_mib(mem_mib)
                    }
                    ControlCommand::ResizeVcpus { target_vcpus } => {
                        ControlReply::ok("resized").with_vcpus(target_vcpus)
                    }
                    ControlCommand::QueryMemory => ControlReply::ok("ok").with_memory_mib(mem_mib),
                    ControlCommand::Pause => ControlReply::ok("paused"),
                    ControlCommand::Resume => ControlReply::ok("resumed"),
                    ControlCommand::Snapshot { dir } => {
                        ControlReply::ok("snapshot_saved").with_detail(dir)
                    }
                };
                let mut out = serde_json::to_vec(&reply).unwrap();
                out.push(b'\n');
                stream.write_all(&out).expect("write reply");
            }
        });

        let client = ControlSocketClient::new(&sock_path)
            .expect("valid socket path")
            .with_protocol(ControlProtocol::JsonLines)
            .with_timeout(Duration::from_secs(2))
            .expect("valid timeout");

        let r_mem = client.resize_memory_mib(3072).expect("resize_memory_mib");
        assert!(r_mem.ok);
        assert_eq!(r_mem.memory_mib, Some(3072));

        let r_cpu = client.resize_vcpus(4).expect("resize_vcpus");
        assert!(r_cpu.ok);
        assert_eq!(r_cpu.vcpus, Some(4));

        let queried = client.query_memory_mib().expect("query_memory_mib");
        assert_eq!(queried, 3072);

        let r_pause = client.pause().expect("pause");
        assert_eq!(r_pause.status, "paused");

        let r_resume = client.resume().expect("resume");
        assert_eq!(r_resume.status, "resumed");

        let r_snap = client
            .snapshot(Path::new("/var/lib/hack/snap-01"))
            .expect("snapshot");
        assert_eq!(r_snap.status, "snapshot_saved");
        assert_eq!(r_snap.detail.as_deref(), Some("/var/lib/hack/snap-01"));

        server.join().expect("server thread finished cleanly");
        assert_eq!(received.lock().unwrap().len(), 6);
    }

    #[test]
    fn http_over_unix_round_trip_and_error_status_handling() {
        let dir = TestSocketDir::new("hack-vmm-ctl-http");
        let sock_path = dir.socket("http.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind unix listener");

        let server = thread::spawn(move || {
            for idx in 0..3 {
                let (mut stream, _) = listener.accept().expect("accept http client");
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).expect("read http request");
                let req = String::from_utf8_lossy(&buf[..n]);

                let response = match idx {
                    0 => {
                        assert!(req.starts_with("POST /v1/memory HTTP/1.1\r\n"));
                        assert!(req.contains("\"target_mib\":4096"));
                        let body = r#"{"ok":true,"status":"resized","memory_mib":4096}"#;
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                    }
                    1 => {
                        assert!(req.starts_with("GET /v1/memory HTTP/1.1\r\n"));
                        let body = r#"{"ok":true,"status":"ok","memory_mib":4096}"#;
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                    }
                    _ => {
                        let body = "snapshot busy";
                        format!(
                            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                    }
                };
                stream
                    .write_all(response.as_bytes())
                    .expect("write http reply");
            }
        });

        let client = UnixControlClient::new(&sock_path)
            .unwrap()
            .with_protocol(ControlProtocol::HttpOverUnix)
            .with_timeout(Duration::from_secs(2))
            .unwrap();

        let resized = client.resize_memory_mib(4096).expect("http resize memory");
        assert_eq!(resized.memory_mib, Some(4096));
        assert_eq!(client.query_memory_mib().expect("http query memory"), 4096);

        let err = client
            .snapshot(Path::new("/tmp/snap"))
            .expect_err("503 must return error");
        assert!(matches!(
            err,
            VmmError::ControlSocket {
                operation: "snapshot",
                ..
            }
        ));

        server.join().expect("http server finished");
    }

    #[test]
    fn socketpair_exchange_enforces_timeout_oversize_and_error_replies() {
        let client = UnixControlClient::new("/tmp/unused.sock")
            .unwrap()
            .with_protocol(ControlProtocol::JsonLines)
            .with_timeout(Duration::from_millis(80))
            .unwrap()
            .with_max_response_bytes(64)
            .unwrap();

        // 1. Timeout when peer never writes back.
        let (mut cli_stream, _srv_hold) = UnixStream::pair().expect("socketpair");
        let err = client
            .exchange_on_stream(&mut cli_stream, "pause", &ControlCommand::Pause)
            .expect_err("stalled peer must time out");
        assert!(matches!(
            err,
            VmmError::ControlSocket {
                operation: "pause",
                ..
            }
        ));

        // 2. Oversized reply is rejected cleanly.
        let (mut cli_stream, mut srv_stream) = UnixStream::pair().expect("socketpair");
        let writer = thread::spawn(move || {
            let mut req = [0u8; 128];
            let _ = srv_stream.read(&mut req);
            let big = format!("{{\"ok\":true,\"status\":\"{}\"}}\n", "x".repeat(256));
            let _ = srv_stream.write_all(big.as_bytes());
        });
        let err = client
            .exchange_on_stream(&mut cli_stream, "resume", &ControlCommand::Resume)
            .expect_err("oversized reply must fail");
        assert!(matches!(
            err,
            VmmError::ControlSocket {
                operation: "resume",
                ..
            }
        ));
        writer.join().unwrap();

        // 3. Structured `ok: false` reply surfaces ControlSocket error.
        let (mut cli_stream, mut srv_stream) = UnixStream::pair().expect("socketpair");
        let writer = thread::spawn(move || {
            let mut req = [0u8; 128];
            let _ = srv_stream.read(&mut req);
            let _ =
                srv_stream.write_all(b"{\"ok\":false,\"status\":\"busy\",\"detail\":\"locked\"}\n");
        });
        let err = client
            .exchange_on_stream(&mut cli_stream, "pause", &ControlCommand::Pause)
            .expect_err("ok=false must fail");
        assert!(matches!(
            err,
            VmmError::ControlSocket {
                operation: "pause",
                ref reason
            } if reason == "locked"
        ));
        writer.join().unwrap();
    }

    #[test]
    fn validates_paths_limits_and_mock_client_error_injection() {
        assert!(UnixControlClient::new("").is_err());
        let too_long = format!("/tmp/{}.sock", "a".repeat(MAX_UNIX_SOCKET_PATH_BYTES));
        assert!(UnixControlClient::new(too_long).is_err());

        let client = UnixControlClient::new("/tmp/valid.sock").unwrap();
        assert!(client.clone().with_timeout(Duration::ZERO).is_err());
        assert!(client.clone().with_max_response_bytes(0).is_err());
        assert!(client.resize_memory_mib(0).is_err());
        assert!(client.resize_vcpus(0).is_err());
        assert!(client.snapshot(Path::new("")).is_err());

        let mock = MockControlClient::new(2048, 2);
        assert_eq!(mock.query_memory_mib().unwrap(), 2048);
        mock.resize_memory_mib(1024).unwrap();
        mock.resize_vcpus(4).unwrap();
        mock.pause().unwrap();
        assert!(mock.is_paused());
        mock.resume().unwrap();
        assert!(!mock.is_paused());
        mock.snapshot(Path::new("/tmp/snap-1")).unwrap();
        assert_eq!(mock.current_memory_mib(), 1024);
        assert_eq!(mock.current_vcpus(), 4);
        assert_eq!(mock.snapshots(), vec![PathBuf::from("/tmp/snap-1")]);

        mock.inject_error("pause", "vcpus already halted");
        assert!(matches!(
            mock.pause().unwrap_err(),
            VmmError::ControlSocket {
                operation: "pause",
                ..
            }
        ));
        mock.clear_error("pause");
        mock.pause().unwrap();
    }

    #[test]
    fn checked_deadline_rejects_overflow_and_expired_connect() {
        let client = UnixControlClient::new("/tmp/valid.sock").unwrap();
        let overflow_err = client
            .with_timeout(Duration::MAX)
            .expect_err("Duration::MAX must fail checked deadline validation");
        assert!(matches!(
            overflow_err,
            VmmError::InvalidInput {
                field: "control_timeout",
                ..
            }
        ));

        let compute_err = compute_deadline(Duration::MAX, "pause")
            .expect_err("compute_deadline must not panic on Duration::MAX");
        assert!(matches!(
            compute_err,
            VmmError::ControlSocket {
                operation: "pause",
                ..
            }
        ));

        // Already-expired deadline fails before even attempting connect(2).
        let dir = TestSocketDir::new("hack-vmm-ctl-expired");
        let sock_path = dir.socket("missing.sock");
        let expired = Instant::now() - Duration::from_millis(1);
        let err = connect_unix_stream_with_deadline(&sock_path, expired, "resume")
            .expect_err("expired deadline must fail before connect");
        assert!(matches!(
            err,
            VmmError::ControlSocket {
                operation: "resume",
                ..
            }
        ));
    }

    #[test]
    fn backlog_saturated_unix_listener_respects_connect_deadline_and_live_probe() {
        use crate::live_boot::ChildGuard;
        use std::process::{Command, Stdio};

        // Parallel libtest siblings can fork with our listener open. CLOEXEC
        // only closes that copy at exec. Keep the last-close assertion strict
        // by creating the sockets in a process with no sibling tests.
        const CASE: &str = "control_client::tests::isolated_listener_backlog";
        let dir = TestSocketDir::new("hack-vmm-ctl-child");
        let log = dir.path.join("result");
        // Save the test output to disk so the parent can wait without draining stdout.
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                CASE,
                "--test-threads=1",
                "--color=never",
            ])
            .stdin(Stdio::null())
            .stdout(fs::File::create_new(&log).unwrap())
            .spawn()
            .unwrap();
        let status = ChildGuard::new(child)
            .wait_graceful(Duration::from_secs(30))
            .unwrap();
        let output = fs::read_to_string(log).unwrap();
        // libtest also exits successfully if an exact filter matches nothing.
        assert!(
            status.success()
                && output.contains(&format!("test {CASE} ... ok"))
                && output.contains("test result: ok. 1 passed"),
            "isolated listener test failed ({status}): {output}"
        );
    }

    #[test]
    #[ignore = "run by backlog_saturated_unix_listener_respects_connect_deadline_and_live_probe"]
    fn isolated_listener_backlog() {
        let dir = TestSocketDir::new("hack-vmm-ctl-backlog");

        // 1. Live silent listener (never accepts/replies): probe reports live,
        // and control RPC fails within the configured total deadline.
        let silent_sock = dir.socket("silent.sock");
        let silent_listener = UnixListener::bind(&silent_sock).expect("bind silent listener");
        assert!(probe_unix_socket_live(&silent_sock).expect("probe silent listener"));

        let silent_client = UnixControlClient::new(&silent_sock)
            .unwrap()
            .with_timeout(Duration::from_millis(120))
            .unwrap();
        let started = Instant::now();
        let stall_err = silent_client
            .pause()
            .expect_err("silent live listener must time out within deadline");
        let stall_elapsed = started.elapsed();
        assert!(
            matches!(
                stall_err,
                VmmError::ControlSocket {
                    operation: "pause",
                    ..
                }
            ),
            "expected ControlSocket timeout error, got {stall_err:?}"
        );
        assert!(
            stall_elapsed < Duration::from_secs(2),
            "stalled RPC exceeded deadline bound: {stall_elapsed:?}"
        );

        // Model a fork retaining the same open file description. Use the
        // unsaturated listener because XNU refuses connects to a full queue.
        let inherited = silent_listener.try_clone().unwrap();
        drop(silent_listener);
        assert!(probe_unix_socket_live(&silent_sock).expect("probe inherited listener"));
        drop(inherited);
        assert!(silent_sock.exists());
        assert!(!probe_unix_socket_live(&silent_sock).expect("probe after last close"));

        // 2. Bind a raw AF_UNIX listener with backlog = 1 and never call accept().
        let sock_path = dir.socket("full.sock");
        let listener_fd = {
            #[cfg(target_os = "linux")]
            let sock_type = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;
            #[cfg(not(target_os = "linux"))]
            let sock_type = libc::SOCK_STREAM;
            // SAFETY: creates an AF_UNIX stream socket with standard POSIX arguments.
            let fd = unsafe { libc::socket(libc::AF_UNIX, sock_type, 0) };
            assert!(fd >= 0, "socket() failed: {}", io::Error::last_os_error());
            // SAFETY: freshly created unique socket fd.
            let owned = unsafe { OwnedFd::from_raw_fd(fd) };
            #[cfg(not(target_os = "linux"))]
            {
                let flags = unsafe { libc::fcntl(owned.as_raw_fd(), libc::F_GETFD) };
                assert!(flags >= 0, "F_GETFD failed: {}", io::Error::last_os_error());
                assert!(
                    unsafe {
                        libc::fcntl(owned.as_raw_fd(), libc::F_SETFD, flags | libc::FD_CLOEXEC)
                    } >= 0,
                    "F_SETFD(FD_CLOEXEC) failed: {}",
                    io::Error::last_os_error()
                );
            }
            let (addr, addr_len) = build_unix_sockaddr(&sock_path).expect("sockaddr");
            // SAFETY: valid socket fd and initialized sockaddr_un.
            let bind_rc = unsafe {
                libc::bind(
                    owned.as_raw_fd(),
                    (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
                    addr_len,
                )
            };
            assert_eq!(bind_rc, 0, "bind() failed: {}", io::Error::last_os_error());
            // SAFETY: bound AF_UNIX socket.
            let listen_rc = unsafe { libc::listen(owned.as_raw_fd(), 1) };
            assert_eq!(
                listen_rc,
                0,
                "listen() failed: {}",
                io::Error::last_os_error()
            );
            owned
        };

        // Saturate the accept queue using non-blocking client sockets.
        // Linux returns EAGAIN/EWOULDBLOCK when the AF_UNIX listen backlog is
        // full; macOS/XNU returns ECONNREFUSED once `so_qlen` exceeds the limit.
        let mut fillers: Vec<OwnedFd> = Vec::new();
        let mut saturated_with_backpressure = false;
        let (addr, addr_len) = build_unix_sockaddr(&sock_path).expect("sockaddr");
        for _ in 0..64 {
            let sock = create_nonblocking_unix_socket().expect("filler socket");
            // SAFETY: valid non-blocking AF_UNIX socket and sockaddr_un.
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
            ) {
                saturated_with_backpressure = true;
                fillers.push(sock);
                break;
            }
            if cfg!(target_os = "macos") && err.raw_os_error() == Some(libc::ECONNREFUSED) {
                break;
            }
            panic!("unexpected error filling backlog: {err}");
        }

        let full_client = UnixControlClient::new(&sock_path)
            .unwrap()
            .with_timeout(Duration::from_millis(120))
            .unwrap();
        let started = Instant::now();
        let err = full_client
            .pause()
            .expect_err("saturated listener must fail within deadline");
        let elapsed = started.elapsed();
        if saturated_with_backpressure {
            // On kernels reporting EAGAIN/EINPROGRESS for a full accept queue,
            // probe_unix_socket_live must still report the listener as live, and
            // connect_unix_stream_with_deadline must time out cleanly.
            assert!(probe_unix_socket_live(&sock_path).expect("probe saturated listener"));
            assert!(
                matches!(
                    err,
                    VmmError::ControlSocket {
                        operation: "pause",
                        ..
                    }
                ),
                "expected ControlSocket timeout error, got {err:?}"
            );
        } else {
            // On macOS/XNU, a full AF_UNIX listen queue returns ECONNREFUSED immediately.
            assert!(
                matches!(
                    err,
                    VmmError::Io {
                        context: "connecting to libkrun control socket",
                        ref source,
                    } if source.kind() == io::ErrorKind::ConnectionRefused
                ),
                "expected ConnectionRefused connect error on macOS, got {err:?}"
            );
        }
        assert!(
            elapsed < Duration::from_secs(2),
            "connect timeout took too long: {elapsed:?}"
        );

        // Once the listener closes (leaving a stale socket pathname on disk),
        // probe_unix_socket_live reports false (ECONNREFUSED).
        drop(fillers);
        drop(listener_fd);
        assert!(sock_path.exists());
        assert!(!probe_unix_socket_live(&sock_path).expect("probe stale socket"));
        assert!(
            !probe_unix_socket_live(&dir.socket("absent.sock")).expect("probe nonexistent socket")
        );
    }
}
