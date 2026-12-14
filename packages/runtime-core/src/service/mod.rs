//! HACK-2460: one runtime service per native home, started on demand by its
//! clients. The design model is `tests/models/tla/runtime-service`; this module
//! implements its `TakeLock`, `LoseRace`, `Bind`, `IdleExit`, `Retire` and
//! `ExitDrained` actions. It serves `hello`, `service.status`, `service.retire`,
//! and read-only/pure runtime, graph, and project queries (`runtime.status`,
//! `runtime.admit_images`, `runtime.setup_inspect`, `runtime.check_project_share`,
//! `runtime.managed_hostname_authority`, `graph.status`, `graph.observe`,
//! `graph.owner_status`, `graph.inspect`, `graph.foreground_owner`, `graph.logs`,
//! `project.plan`, `project.source_size`).
//!
//! Ownership: the process holding both exclusive `flock`s, on the private
//! directory `run/service/` and on `service.lock` (see `Ownership`), is the only
//! one that may remove a stale socket path and bind it (`OneOwner`). Both are
//! held until `serve` returns, which happens only after every session thread
//! has ended, and the kernel frees them on a crash. The one exception is a
//! drain that ran out of time: `serve` then returns `service_drain_timeout`
//! with both locks still held, and the process must exit at once (the entry
//! point does). The socket path is unlinked
//! only while it still names this process's own socket.
//!
//! The release gap: a lock can stay held for a moment after its owner let go,
//! while the kernel closes an exiting owner's descriptors or while a child the
//! owner forked has not yet run `exec` (it shares every open file description
//! until then, close-on-exec ones included). A starter that loses while no
//! socket answers may be in that gap, or the owner may be draining. It retries
//! within one bounded window (`RELEASE_WAIT`) and then reports `lost`. A
//! starter that loses while a socket answers reports `lost` at once. `lost`
//! describes the start only, never an earlier request: after it, a client
//! runs on the one-shot path only a request it never sent or one refused
//! before admission. A request whose frame it may already have written keeps
//! its intent id and follows recovery.
//!
//! Shutdown, for idle exit and retire alike: stop accepting new requests, unlink
//! the socket, accept what is already queued only to refuse it before admission,
//! wait for requests already admitted, then shut every session socket down and
//! wait for its thread.
//!
//! Signals: the entry point's `serve` (`Options::signals`) turns SIGTERM,
//! SIGINT and SIGHUP into the same drained stop as retire, so a signal never
//! leaves the socket file behind. Its one notify line is written without
//! blocking past `NOTIFY_WAIT`; a starter that cannot take "listening" in time
//! makes the service end before it serves anyone, with everything released.
//!
//! Memory is never authority: a kill at any moment loses only open sessions. The
//! advisory `service.json` is for diagnostics and is never read for decisions.
mod client;
pub mod frame;

use crate::CandidateError;
use base64::Engine as _;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use zeroize::{Zeroize, Zeroizing};

pub use client::call;
pub use frame::CONTROL_FRAME_LIMIT;

pub const FRAME_VERSION: u32 = 1;
pub const MAX_SESSIONS: usize = 32;
/// macOS `sun_path` holds 104 bytes including the terminating NUL; one rule everywhere.
pub const SOCKET_PATH_LIMIT: usize = 103;
const SESSION_IDLE: Duration = Duration::from_secs(30);
/// The most shutdown waits for requests in progress and for session threads.
/// Past it the process exits anyway: the lock is released by the kernel.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(10);
/// How long a starter probes an existing socket for a live listener.
const LIVE_PROBE: Duration = Duration::from_millis(200);
/// How long a starter that lost while no socket answers keeps retrying.
const RELEASE_WAIT: Duration = Duration::from_millis(100);
/// The pause between those retries.
const RELEASE_POLL: Duration = Duration::from_millis(2);
/// Attempts to lock a `service.lock` that someone keeps replacing.
const LOCK_ATTEMPTS: usize = 8;
/// Pause before accepting again after the process ran out of descriptors or memory.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(50);
/// How long one connection queued at shutdown may take to deliver its whole
/// first request and receive the refusal.
const QUEUED_WAIT: Duration = Duration::from_millis(50);
/// The whole time shutdown spends refusing queued connections.
const QUEUED_BUDGET: Duration = Duration::from_millis(500);
#[cfg(not(feature = "service-test-hooks"))]
const OPS: &[&str] = &[
    "hello",
    "service.status",
    "service.retire",
    "runtime.status",
    "runtime.probe",
    "runtime.up_warm",
    "runtime.admit_images",
    "image.ensure_warm",
    "graph.status",
    "graph.status_with_owner",
    "graph.observe",
    "graph.owner_status",
    "runtime.setup_inspect",
    "runtime.check_project_share",
    "runtime.managed_hostname_authority",
    "graph.inspect",
    "graph.foreground_owner",
    "graph.retained_preflight",
    "graph.restore_selection",
    "graph.refresh_dependencies",
    "graph.run_selection",
    "graph.logs",
    "graph.exec",
    "graph.exec_private",
    "graph.source_compatibility",
    "graph.sleep",
    "graph.wake",
    "graph.cleanup",
    "project.plan",
    "project.source_size",
];
/// With the test-only hooks: `test.hold` keeps a request in progress (to make a
/// drain run out of time) and `test.env` names the service's environment.
#[cfg(feature = "service-test-hooks")]
const OPS: &[&str] = &[
    "hello",
    "service.status",
    "service.retire",
    "runtime.status",
    "runtime.probe",
    "runtime.up_warm",
    "runtime.admit_images",
    "image.ensure_warm",
    "graph.status",
    "graph.status_with_owner",
    "graph.observe",
    "graph.owner_status",
    "runtime.setup_inspect",
    "runtime.check_project_share",
    "runtime.managed_hostname_authority",
    "graph.inspect",
    "graph.foreground_owner",
    "graph.retained_preflight",
    "graph.restore_selection",
    "graph.refresh_dependencies",
    "graph.run_selection",
    "graph.logs",
    "graph.exec",
    "graph.exec_private",
    "graph.source_compatibility",
    "graph.sleep",
    "graph.wake",
    "graph.cleanup",
    "project.plan",
    "project.source_size",
    "test.hold",
    "test.env",
];
// `build.rs` refuses this feature in any optimized build (OPT_LEVEL other than 0).
/// How long `test.hold` keeps its request in progress.
#[cfg(feature = "service-test-hooks")]
const TEST_HOLD: Duration = Duration::from_secs(60);
/// The most the one notify line may take to write. A starter that does not
/// read it in time never holds the service: the service gives up and exits.
const NOTIFY_WAIT: Duration = Duration::from_secs(1);

/// Files of the service under a home's state root, all inside one 0700 directory.
pub struct Paths {
    pub dir: PathBuf,
    pub lock: PathBuf,
    pub socket: PathBuf,
    pub record: PathBuf,
}

pub fn paths(state_root: &Path) -> Paths {
    let dir = state_root.join("run").join("service");
    Paths {
        lock: dir.join("service.lock"),
        socket: dir.join("hack-runtime.sock"),
        record: dir.join("service.json"),
        dir,
    }
}

/// Best-effort retire of any live runtime service serving `state_root`.
/// Never creates state and ignores absence, timeout, or transport errors.
pub fn retire_best_effort(state_root: &Path, timeout: Duration) {
    let paths = paths(state_root);
    if !paths
        .socket
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_socket())
    {
        return;
    }
    let _ = client::call_within(state_root, "service.retire", json!({}), timeout);
}

pub struct Options {
    /// Exit after this long with no session and no request in progress.
    pub idle: Duration,
    /// The bound on shutdown's waits for requests and sessions (`SHUTDOWN_WAIT`
    /// unless the starter chose another).
    pub drain: Duration,
    /// Stop on SIGTERM, SIGINT and SIGHUP with a full drain. Process-wide: set
    /// it only for the one `serve` a process runs (the entry point does).
    pub signals: bool,
    /// Tests only: while this is set, the idle timer never fires, so a test can
    /// arrange its sessions without racing it.
    #[cfg(test)]
    pub(crate) hold_idle: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Tests only: replaces `RELEASE_WAIT`.
    #[cfg(test)]
    pub(crate) release_wait: Option<Duration>,
    /// Tests only: told `"window"` when the first attempt lost and the retry
    /// window began, and `"retry"` before each later attempt.
    #[cfg(test)]
    pub(crate) retrying: Option<std::sync::mpsc::Sender<&'static str>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Another process holds `service.lock`; this one never bound the socket.
    Lost,
    /// Idle bound reached: stopped listening, refused what was queued, exited.
    Idle,
    /// Asked to retire: unlinked the socket, refused new requests, exited.
    Retired,
    /// Stopped by SIGTERM, SIGINT or SIGHUP, with the same drain as retire.
    Signalled,
}

/// The default for `Options::drain`.
pub const DEFAULT_DRAIN: Duration = SHUTDOWN_WAIT;

/// Write `line` and a newline to the starter's descriptor without blocking past
/// `NOTIFY_WAIT`. Only a FIFO or a socket is a notify transport: anything else
/// (a regular file on a stalled filesystem, say) cannot be bounded and gets
/// nothing. A socket is written with `MSG_NOSIGNAL`; a FIFO whose reader has
/// gone relies on SIGPIPE being ignored, as Rust programs do from the start.
/// The descriptor is made non-blocking; it is the starter's handed-over write
/// end. Returns whether the whole line was written in time.
pub fn notify(file: &File, line: &Value) -> bool {
    let bytes = format!("{line}\n").into_bytes();
    let fd = file.as_raw_fd();
    let socket = match notify_kind(fd) {
        Some(NotifyKind::Socket) => true,
        Some(NotifyKind::Fifo) => false,
        None => return false,
    };
    // SAFETY: scalar fcntl calls on a descriptor `file` owns.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: as above.
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } != 0 {
        return false;
    }
    let deadline = Instant::now() + NOTIFY_WAIT;
    let mut sent = 0;
    while sent < bytes.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        let rest = &bytes[sent..];
        // SAFETY: a valid pointer and length into `bytes`.
        let n = unsafe {
            if socket {
                libc::send(fd, rest.as_ptr().cast(), rest.len(), libc::MSG_NOSIGNAL)
            } else {
                libc::write(fd, rest.as_ptr().cast(), rest.len())
            }
        };
        if n > 0 {
            sent += n as usize;
            continue;
        }
        match std::io::Error::last_os_error().kind() {
            ErrorKind::Interrupted => continue,
            ErrorKind::WouldBlock => {}
            _ => return false,
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        let millis = left.as_millis().clamp(1, i32::MAX as u128) as i32;
        // SAFETY: one initialized pollfd that outlives the call.
        if unsafe { libc::poll(&mut pfd, 1, millis) } < 0
            && std::io::Error::last_os_error().kind() != ErrorKind::Interrupted
        {
            return false;
        }
    }
    true
}

/// What a notify descriptor is, if it is a supported transport.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NotifyKind {
    Fifo,
    Socket,
}

/// Whether `fd` is a FIFO or a socket, the only notify transports.
pub fn notify_kind(fd: std::os::fd::RawFd) -> Option<NotifyKind> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat initializes `stat` only on success, which is checked.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: fstat succeeded.
    match unsafe { stat.assume_init() }.st_mode & libc::S_IFMT {
        libc::S_IFIFO => Some(NotifyKind::Fifo),
        libc::S_IFSOCK => Some(NotifyKind::Socket),
        _ => None,
    }
}

/// Set by the signal handler; read by the accept loop of the one `serve` with
/// `Options::signals`. Registration lasts the life of the process: one serve
/// per process installs it, and nothing ever uninstalls it.
static SIGNALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The write end of the process's own signal channel, created once with the
/// handlers and never closed, so the handler can never write to a descriptor
/// number that was reused. -1 until installed.
static SIGNAL_WRITE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
/// Its read end, polled by the accept loop.
static SIGNAL_READ: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
static SIGNALS_INSTALLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

#[cfg(any(target_os = "linux", target_os = "android"))]
fn errno_location() -> *mut libc::c_int {
    // SAFETY: always valid for the calling thread.
    unsafe { libc::__errno_location() }
}
#[cfg(target_os = "macos")]
fn errno_location() -> *mut libc::c_int {
    // SAFETY: always valid for the calling thread.
    unsafe { libc::__error() }
}

extern "C" fn on_stop_signal(_: libc::c_int) {
    // Only async-signal-safe work: atomics and one write(2), with the
    // interrupted code's errno kept as it was.
    let errno = errno_location();
    // SAFETY: the calling thread's errno.
    let saved = unsafe { *errno };
    SIGNALLED.store(true, std::sync::atomic::Ordering::SeqCst);
    let fd = SIGNAL_WRITE.load(std::sync::atomic::Ordering::SeqCst);
    if fd >= 0 {
        // SAFETY: write(2) is async-signal-safe; the descriptor is never closed.
        unsafe { libc::write(fd, b"s".as_ptr().cast(), 1) };
    }
    // SAFETY: as above.
    unsafe { *errno = saved };
}

/// Route SIGTERM, SIGINT and SIGHUP to a drained stop instead of death, once
/// for the life of the process.
/// Whether a stop signal has arrived since the handlers were installed.
pub fn stop_signal_received() -> bool {
    SIGNALLED.load(std::sync::atomic::Ordering::SeqCst)
}

pub fn install_stop_signals() -> Result<(), CandidateError> {
    let installed = SIGNALS_INSTALLED.get_or_init(|| {
        let Ok((read, write)) = UnixStream::pair() else {
            return false;
        };
        if read.set_nonblocking(true).is_err() || write.set_nonblocking(true).is_err() {
            return false;
        }
        // Process lifetime: deliberately never closed.
        SIGNAL_READ.store(read.into_raw_fd(), std::sync::atomic::Ordering::SeqCst);
        SIGNAL_WRITE.store(write.into_raw_fd(), std::sync::atomic::Ordering::SeqCst);
        [libc::SIGTERM, libc::SIGINT, libc::SIGHUP]
            .into_iter()
            .all(|signal| {
                // SAFETY: a zeroed sigaction is valid; the handler only does async-signal-safe work.
                let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
                action.sa_sigaction = on_stop_signal as *const () as usize;
                action.sa_flags = libc::SA_RESTART;
                // SAFETY: a valid action and signal number; the old action is not needed.
                unsafe {
                    libc::sigemptyset(&mut action.sa_mask) == 0
                        && libc::sigaction(signal, &action, std::ptr::null_mut()) == 0
                }
            })
    });
    if *installed {
        Ok(())
    } else {
        Err(failure(
            "service_signals",
            "Could not route stop signals to a drained stop.",
        ))
    }
}

fn failure(code: &'static str, message: impl ToString) -> CandidateError {
    CandidateError::new(code, message.to_string())
}

fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

/// Serve until idle or retired. `ready` (the starter's descriptor) receives
/// exactly one JSON line: `{"listening":{…}}` once the socket is bound and every
/// startup step worked, `{"lost":true}`, or `{"refused":{"code":…}}` for any
/// failure before that. "Listening" is not "ready": a client treats the service
/// as ready only when a `hello` over the socket has succeeded (an end-to-end
/// request on the path it will use), never because the socket exists or the
/// process is up.
pub fn serve(
    state_root: &Path,
    options: Options,
    ready: Option<File>,
) -> Result<Outcome, CandidateError> {
    serve_with(state_root, None, options, ready)
}

/// Serve until idle or retired with a discovered candidate identity so
/// read-only runtime and graph operations can execute inside the service.
pub fn serve_candidate(
    candidate: crate::Candidate,
    options: Options,
    ready: Option<File>,
) -> Result<Outcome, CandidateError> {
    let state_root = candidate.state_root.clone();
    serve_with(&state_root, Some(candidate), options, ready)
}

fn serve_with(
    state_root: &Path,
    candidate: Option<crate::Candidate>,
    options: Options,
    mut ready: Option<File>,
) -> Result<Outcome, CandidateError> {
    // "lost" and "refused" are best effort, and bounded: the starter may have
    // given up. "listening" must arrive, or the service ends (below).
    let mut announce = |line: Value| {
        if let Some(file) = ready.take() {
            let _ = notify(&file, &line);
        }
    };
    if options.signals {
        if let Err(error) = install_stop_signals() {
            announce(json!({"refused": {"code": error.code}}));
            return Err(error);
        }
        // Asked to stop before it started (the entry point installs the
        // handlers before anything else): bind nothing, say so, exit cleanly.
        if SIGNALLED.load(std::sync::atomic::Ordering::SeqCst) {
            announce(json!({"refused": {"code": "service_signalled"}}));
            return Ok(Outcome::Signalled);
        }
    }
    let paths = paths(state_root);
    let (listener, lock, socket_id) = match start_or_retry(&paths, &options) {
        Ok(Some(started)) => started,
        Ok(None) => {
            announce(json!({"lost": true}));
            return Ok(Outcome::Lost);
        }
        Err(error) => {
            announce(json!({"refused": {"code": error.code}}));
            return Err(error);
        }
    };
    let (shared, wake) = match prepare_with(&paths, candidate, options, socket_id) {
        Ok(prepared) => prepared,
        Err(error) => {
            // Still holding the lock: remove what this process created, then refuse.
            drop(listener);
            unlink_if(&paths.socket, socket_id);
            announce(json!({"refused": {"code": error.code}}));
            return Err(error);
        }
    };
    if let Some(file) = ready.take() {
        if !notify(&file, &json!({"listening": shared.identity.public()})) {
            // The starter cannot learn that this service listens, so nobody
            // waits on it: stop before serving anyone, and let go of everything.
            drop(listener);
            unlink_if(&paths.socket, socket_id);
            remove_own_record(&paths.record, &shared.identity.epoch);
            drop(lock);
            return Err(failure(
                "service_notify_failed",
                "The starter's notify descriptor did not take the listening line in time.",
            ));
        }
    }
    let (outcome, drained) = run(&shared, listener, &wake);
    // After a drain that ran out of time nothing more happens here: no file
    // I/O stands between that and the entry point's exit. The next owner
    // replaces the advisory record.
    if drained {
        remove_own_record(&paths.record, &shared.identity.epoch);
    }
    settle(lock, drained)?;
    Ok(outcome)
}

/// Release the lock after a complete drain. After a drain that ran out of time
/// a worker may still run, so the lock stays held until this process exits.
fn settle(lock: Ownership, drained: bool) -> Result<(), CandidateError> {
    if drained {
        drop(lock);
        return Ok(());
    }
    std::mem::forget(lock);
    Err(failure(
        "service_drain_timeout",
        "A request or session did not finish in time; the lock is held until this process exits.",
    ))
}

/// `start`, retried within `RELEASE_WAIT` when it lost while no socket answers
/// (the release gap in the module docs). A loss to an owner whose socket
/// answers is final at once.
fn start_or_retry(paths: &Paths, options: &Options) -> Result<Option<Bound>, CandidateError> {
    if let Some(bound) = start(paths)? {
        return Ok(Some(bound));
    }
    #[cfg(test)]
    let wait = options.release_wait.unwrap_or(RELEASE_WAIT);
    #[cfg(not(test))]
    let wait = {
        let _ = options;
        RELEASE_WAIT
    };
    // One window from the first loss, the probe included: no attempt begins
    // after it, however this thread was scheduled.
    let deadline = Instant::now() + wait;
    match client::connect_checked(paths, deadline.min(Instant::now() + LIVE_PROBE)) {
        Err(e) if e.code == "service_absent" => {}
        _ => return Ok(None),
    }
    #[cfg(test)]
    if let Some(retrying) = &options.retrying {
        let _ = retrying.send("window");
    }
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        std::thread::sleep(left.min(RELEASE_POLL));
        if Instant::now() >= deadline {
            return Ok(None);
        }
        #[cfg(test)]
        if let Some(retrying) = &options.retrying {
            let _ = retrying.send("retry");
        }
        if let Some(bound) = start(paths)? {
            return Ok(Some(bound));
        }
    }
}

/// `TakeLock` then `Bind`, or `LoseRace`. Returns `None` when the lock is held.
/// The bound listener, the held locks, and the `(dev, ino)` of the socket it bound.
type Bound = (UnixListener, Ownership, (u64, u64));

/// What a serving process holds for its whole life, drain included: the lock
/// on the private directory and the lock on `service.lock`. Dropping it ends
/// ownership.
///
/// The directory lock is what makes ownership survive a removed or replaced
/// `service.lock`: a starter finds the directory locked and loses, even while
/// this process drains with its socket already unlinked. The directory itself
/// is assumed stable: replacing the directory itself is not defended against,
/// since later pathname operations resolve through whatever directory is then
/// at the path.
pub(super) struct Ownership {
    _dir: File,
    _lock: File,
}

fn start(paths: &Paths) -> Result<Option<Bound>, CandidateError> {
    private_directory(&paths.dir)?;
    if paths.socket.as_os_str().len() > SOCKET_PATH_LIMIT {
        return Err(failure(
            "service_socket_path_too_long",
            format!("The service socket path is longer than {SOCKET_PATH_LIMIT} bytes."),
        ));
    }
    // The directory lock first, held as long as the lock file: see `Ownership`.
    let Some(dir) = lock_directory(&paths.dir)? else {
        return Ok(None);
    };
    let Some(lock) = try_lock(&paths.lock)? else {
        return Ok(None);
    };
    match paths.socket.symlink_metadata() {
        Ok(m) if m.file_type().is_socket() && m.uid() == euid() => {
            // Holding the lock normally proves the socket is stale. It does not
            // when the lock file was removed while another service held it: that
            // service still listens. Never unlink a socket something answers on.
            match client::connect_checked(paths, Instant::now() + LIVE_PROBE) {
                Err(e) if e.code == "service_absent" => {}
                Ok(_) => return Err(live()),
                Err(e) if e.code == "service_busy" => return Err(live()),
                // Neither live nor stale is proven (EACCES, say): keep the socket
                // and say what the probe saw.
                Err(e) => {
                    return Err(failure(
                        "service_socket_unverified",
                        format!(
                            "The existing service socket could not be probed: {}",
                            e.message
                        ),
                    ));
                }
            }
            match std::fs::remove_file(&paths.socket) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(failure("service_io", e)),
                _ => {}
            }
        }
        Ok(_) => {
            return Err(failure(
                "service_socket_path_refused",
                "The service socket path is not a socket owned by this user.",
            ));
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(failure("service_io", e)),
    }
    let listener = UnixListener::bind(&paths.socket).map_err(|e| failure("service_bind", e))?;
    let m = paths
        .socket
        .symlink_metadata()
        .map_err(|e| failure("service_io", e))?;
    let id = (m.dev(), m.ino());
    let finish = || -> std::io::Result<()> {
        std::fs::set_permissions(&paths.socket, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)
    };
    if let Err(e) = finish() {
        unlink_if(&paths.socket, id);
        return Err(failure("service_io", e));
    }
    Ok(Some((
        listener,
        Ownership {
            _dir: dir,
            _lock: lock,
        },
        id,
    )))
}

#[cfg(test)]
fn prepare(
    paths: &Paths,
    options: Options,
    socket_id: (u64, u64),
) -> Result<(Arc<Shared>, UnixStream), CandidateError> {
    prepare_with(paths, None, options, socket_id)
}

/// Everything fallible after bind, so "listening" is announced only once it all worked.
fn prepare_with(
    paths: &Paths,
    candidate: Option<crate::Candidate>,
    options: Options,
    socket_id: (u64, u64),
) -> Result<(Arc<Shared>, UnixStream), CandidateError> {
    let identity = Identity::new()?;
    let (wake_tx, wake_rx) = UnixStream::pair().map_err(|e| failure("service_io", e))?;
    // Both ends non-blocking: a full wake buffer must never stall a session
    // thread, and one pending byte is enough to wake the accept loop.
    for end in [&wake_tx, &wake_rx] {
        end.set_nonblocking(true)
            .map_err(|e| failure("service_io", e))?;
    }
    write_record(&paths.record, &identity)?;
    let shared = Arc::new(Shared {
        identity,
        candidate,
        idle: options.idle,
        signals: options.signals,
        #[cfg(test)]
        hold_idle: options.hold_idle.clone(),
        socket: paths.socket.clone(),
        socket_id,
        state: Mutex::new(State {
            sessions: 0,
            busy: 0,
            stopping: None,
            refuse_until: None,
            refused: 0,
            queued_wait: QUEUED_WAIT,
            shutdown_wait: options.drain,
            last_activity: Instant::now(),
            streams: HashMap::new(),
            closing: false,
            next_session: 0,
        }),
        changed: Condvar::new(),
        wake: wake_tx,
    });
    Ok((shared, wake_rx))
}

fn private_directory(dir: &Path) -> Result<(), CandidateError> {
    crate::reject_aliased_state(dir)?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| failure("service_io", e))?;
    check_private_directory(dir)
}

fn check_private_directory(dir: &Path) -> Result<(), CandidateError> {
    let m = dir
        .symlink_metadata()
        .map_err(|e| failure("service_io", e))?;
    if !m.is_dir() || m.uid() != euid() || m.mode() & 0o077 != 0 {
        return Err(failure(
            "service_directory_refused",
            "The service directory must be owned by this user with mode 0700.",
        ));
    }
    Ok(())
}

fn live() -> CandidateError {
    failure(
        "service_socket_live",
        "Another runtime service still listens on this home's socket.",
    )
}

/// Take the startup lock on the private directory, or `None` while another
/// starter holds it. The lock counts only on the directory still at `dir`.
fn lock_directory(dir: &Path) -> Result<Option<File>, CandidateError> {
    let io = |e: std::io::Error| failure("service_io", e);
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir)
        .map_err(io)?;
    // SAFETY: a valid owned descriptor; the lock is released when `file` closes.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return match std::io::Error::last_os_error() {
            e if e.kind() == ErrorKind::WouldBlock => Ok(None),
            e => Err(io(e)),
        };
    }
    let (held, now) = (
        file.metadata().map_err(io)?,
        dir.symlink_metadata().map_err(io)?,
    );
    if (held.dev(), held.ino()) != (now.dev(), now.ino()) {
        return Err(failure(
            "service_dir_replaced",
            "The service directory was replaced while this service started.",
        ));
    }
    Ok(Some(file))
}

fn try_lock(path: &Path) -> Result<Option<File>, CandidateError> {
    for _ in 0..LOCK_ATTEMPTS {
        let file = open_lock(path)?;
        // SAFETY: a valid owned descriptor; the lock is released when `file` closes.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return match std::io::Error::last_os_error() {
                e if e.kind() == ErrorKind::WouldBlock => Ok(None),
                e => Err(failure("service_io", e)),
            };
        }
        // The lock counts only while the file it is on is still `service.lock`:
        // one replaced between the open and the flock is retried.
        let held = file.metadata().map_err(|e| failure("service_io", e))?;
        match path.symlink_metadata() {
            Ok(now) if (now.dev(), now.ino()) == (held.dev(), held.ino()) => return Ok(Some(file)),
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(failure("service_io", e)),
        }
    }
    Err(failure(
        "service_lock_unstable",
        "service.lock kept changing while this service tried to take it.",
    ))
}

fn open_lock(path: &Path) -> Result<File, CandidateError> {
    let refused = || {
        failure(
            "service_lock_refused",
            "service.lock must be a regular file owned by this user with mode 0600.",
        )
    };
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP) => refused(),
            _ => failure("service_io", e),
        })?;
    // Check what was opened, not the path: an existing file keeps its own mode.
    let m = file.metadata().map_err(|e| failure("service_io", e))?;
    if !m.is_file() || m.uid() != euid() || m.mode() & 0o077 != 0 {
        return Err(refused());
    }
    Ok(file)
}

fn unlink_if(path: &Path, id: (u64, u64)) {
    if let Ok(m) = path.symlink_metadata() {
        if (m.dev(), m.ino()) == id {
            let _ = std::fs::remove_file(path);
        }
    }
}

struct Identity {
    pid: u32,
    epoch: String,
    started_at_ms: u128,
}

impl Identity {
    fn new() -> Result<Self, CandidateError> {
        let mut bytes = [0u8; 16];
        File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .map_err(|e| failure("service_io", e))?;
        Ok(Self {
            pid: std::process::id(),
            epoch: bytes.iter().map(|b| format!("{b:02x}")).collect(),
            started_at_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        })
    }
    fn public(&self) -> Value {
        let _ = std::hint::black_box(&crate::HACK_RUNTIME_BUILD_ID_MARKER);
        json!({
            "pid": self.pid,
            "epoch": self.epoch,
            "build_id": env!("HACK_RUNTIME_BUILD_ID"),
            "version": crate::CANDIDATE_VERSION,
        })
    }
}

/// Advisory only: `hack doctor` may show it; nothing decides from it.
fn write_record(record: &Path, identity: &Identity) -> Result<(), CandidateError> {
    let temporary = record.with_extension(format!("json.{}", identity.pid));
    let _ = std::fs::remove_file(&temporary);
    let written = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temporary)?;
        let mut value = identity.public();
        value["started_at_ms"] = json!(identity.started_at_ms as u64);
        writeln!(file, "{value}")?;
        std::fs::rename(&temporary, record)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(failure("service_io", e));
    }
    Ok(())
}

fn remove_own_record(record: &Path, epoch: &str) {
    // Read it only as a regular file, without following a link or waiting on
    // a FIFO planted in its place, and only as much as a record can be.
    let ours = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(record)
        .ok()
        .filter(|file| file.metadata().is_ok_and(|m| m.is_file()))
        .and_then(|file| {
            let mut bytes = Vec::new();
            file.take(64 * 1024).read_to_end(&mut bytes).ok()?;
            serde_json::from_slice::<Value>(&bytes).ok()
        })
        .is_some_and(|value| value["epoch"] == epoch);
    if ours {
        let _ = std::fs::remove_file(record);
    }
}

struct State {
    sessions: usize,
    busy: usize,
    /// Set once, by idle expiry or retire; every later request is refused.
    stopping: Option<Outcome>,
    /// When stopping began plus `QUEUED_BUDGET`: queued connections are refused
    /// only until then, on every path, and closed after.
    refuse_until: Option<Instant>,
    /// Queued connections given a chance to be refused since stopping began.
    refused: usize,
    /// How long one queued connection may take to deliver its first request
    /// (`QUEUED_WAIT`; tests set it).
    queued_wait: Duration,
    /// The bound on shutdown's waits; `SHUTDOWN_WAIT`, shorter in tests.
    shutdown_wait: Duration,
    last_activity: Instant,
    /// A handle to every live session's socket, to shut it down at exit.
    streams: HashMap<u64, UnixStream>,
    /// Set by shutdown when it closes the sessions; no reply starts after it.
    closing: bool,
    next_session: u64,
}

struct Shared {
    identity: Identity,
    candidate: Option<crate::Candidate>,
    idle: Duration,
    /// This is the one `serve` that stops on signals.
    signals: bool,
    #[cfg(test)]
    hold_idle: Option<Arc<std::sync::atomic::AtomicBool>>,
    socket: PathBuf,
    socket_id: (u64, u64),
    state: Mutex<State>,
    changed: Condvar,
    wake: UnixStream,
}

impl Shared {
    /// Begin a drained stop if this is the signal-handling serve and a stop
    /// signal has arrived. Checked at the top of the accept loop and before
    /// every accept.
    fn take_signal(&self) {
        if self.signals && SIGNALLED.load(std::sync::atomic::Ordering::SeqCst) {
            self.stop(Outcome::Signalled);
        }
    }
    /// Whether a test holds the idle timer. Always false outside tests.
    fn idle_held(&self) -> bool {
        #[cfg(test)]
        if let Some(hold) = &self.hold_idle {
            return hold.load(std::sync::atomic::Ordering::SeqCst);
        }
        false
    }
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    fn wake(&self) {
        // WouldBlock is fine: unread bytes already wake the loop. EINTR is not.
        while let Err(e) = (&self.wake).write(&[1]) {
            if e.kind() != ErrorKind::Interrupted {
                return;
            }
        }
    }
    fn stop(&self, outcome: Outcome) {
        self.stop_until(outcome, Instant::now() + QUEUED_BUDGET);
    }
    /// `stop`, with the instant until which queued connections are refused
    /// given explicitly (tests set it; the first stop decides it).
    fn stop_until(&self, outcome: Outcome, refuse_until: Instant) {
        let mut state = self.state();
        state.stopping.get_or_insert(outcome);
        state.refuse_until.get_or_insert(refuse_until);
        drop(state);
        // Unlink at once so no new client reaches this process. A client that
        // starts a service meanwhile finds the lock still held: that starter
        // reports "lost" and exits, and there is no socket to connect to until
        // this process has exited. Such a client must not wait for a drain. A
        // request it never sent, or one refused before admission, runs on the
        // one-shot path, and its next command starts a fresh service. A request
        // whose frame it may already have written is not known to be refused:
        // it keeps its intent id and follows recovery, never the one-shot path.
        unlink_if(&self.socket, self.socket_id);
        self.wake();
    }
    /// Wait until `done` holds, giving up at `deadline`. Returns whether it holds.
    fn wait_until_by(&self, done: impl Fn(&State) -> bool, deadline: Instant) -> bool {
        let mut state = self.state();
        while !done(&state) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
        true
    }
}

/// The outcome, and whether every request and session finished before exit.
fn run(shared: &Arc<Shared>, listener: UnixListener, wake: &UnixStream) -> (Outcome, bool) {
    loop {
        shared.take_signal();
        let timeout = {
            let state = shared.state();
            if state.stopping.is_some() {
                break;
            }
            (state.sessions == 0 && state.busy == 0)
                .then(|| shared.idle.saturating_sub(state.last_activity.elapsed()))
        };
        if timeout == Some(Duration::ZERO) && !shared.idle_held() {
            shared.stop(Outcome::Idle);
            break;
        }
        let mut fds = [
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            // The process's signal channel, or -1 (ignored by poll).
            libc::pollfd {
                fd: if shared.signals {
                    SIGNAL_READ.load(std::sync::atomic::Ordering::SeqCst)
                } else {
                    -1
                },
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let millis = timeout.map_or(-1, |t| t.as_millis().clamp(1, i32::MAX as u128) as i32);
        // While a test holds the idle timer, poll in short steps to see it released.
        #[cfg(test)]
        let millis = if timeout.is_some() && shared.idle_held() {
            5
        } else {
            millis
        };
        // SAFETY: three initialized pollfd entries that outlive the call. An error
        // (EINTR) simply re-runs the loop.
        unsafe { libc::poll(fds.as_mut_ptr(), 3, millis) };
        let mut sink = [0u8; 64];
        while matches!((&*wake).read(&mut sink), Ok(n) if n > 0) {}
        if fds[2].fd >= 0 {
            // SAFETY: a valid buffer; the descriptor is the never-closed signal channel.
            while unsafe { libc::read(fds[2].fd, sink.as_mut_ptr().cast(), sink.len()) } > 0 {}
        }
        if accept_queued(shared, &listener).is_err() {
            std::thread::sleep(ACCEPT_BACKOFF);
        }
    }
    shut_down(shared, listener)
}

/// `IdleExit` and `ExitDrained`, one path for both.
/// The outcome, and whether every request and session finished in time.
fn shut_down(shared: &Arc<Shared>, listener: UnixListener) -> (Outcome, bool) {
    let budget = shared.state().refuse_until.unwrap_or_else(Instant::now);
    refuse_queued(shared, &listener, budget);
    drop(listener);
    // Both waits are bounded: a request or a session thread that never finishes
    // cannot keep the lock. Past the bound the process exits regardless.
    let deadline = Instant::now() + shared.state().shutdown_wait;
    // Wait for every reply in progress (answers and refusals alike), then, in
    // the same critical section, mark the sessions closing and shut their
    // sockets: no reply can start between the wait and the close. A session
    // whose next request was not read yet sees a close; nothing it sent was
    // admitted.
    let idle = {
        let mut state = shared.state();
        let idle = loop {
            if state.busy == 0 {
                break true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break false;
            }
            state = shared
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        };
        state.closing = true;
        for stream in state.streams.values() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        idle
    };
    let closed = shared.wait_until_by(|s| s.sessions == 0, deadline);
    (
        shared.state().stopping.unwrap_or(Outcome::Idle),
        idle && closed,
    )
}

/// Connections queued when the service stops are never served. One whose whole
/// first request arrives in time gets `E_SERVICE_DRAINING` before admission. Each
/// gets at most `QUEUED_WAIT`, and all of them together end at `budget`; after
/// it, closing the listener resets whatever is still queued.
fn refuse_queued(shared: &Shared, listener: &UnixListener, budget: Instant) {
    while Instant::now() < budget {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::ConnectionAborted => continue,
            Err(_) => return,
        };
        let wait = shared.state().queued_wait;
        refuse(shared, stream, (Instant::now() + wait).min(budget));
    }
}

/// Answer one connection's first request, if it arrives by `by`, with
/// `E_SERVICE_DRAINING`, then close it. Nothing is admitted.
fn refuse(shared: &Shared, mut stream: UnixStream, by: Instant) {
    shared.state().refused += 1;
    if stream.set_nonblocking(false).is_err() || crate::node::peer_uid(&stream).ok() != Some(euid())
    {
        return;
    }
    let Ok(body) = frame::read_by(&mut stream, by, CONTROL_FRAME_LIMIT) else {
        return;
    };
    let id = parse(&body).map_or(Value::Null, |request| json!(request.id));
    let refused = refusal(&id, ("E_SERVICE_DRAINING", "The service is stopping."));
    let _ = frame::write_by(&mut stream, &refused, CONTROL_FRAME_LIMIT, by);
}

/// Accept every queued connection. `Err` only when the process is out of
/// resources; the queue is left for a later attempt.
fn accept_queued(shared: &Arc<Shared>, listener: &UnixListener) -> Result<(), ()> {
    loop {
        // A signal during a busy accept round stops this service before the
        // next connection is handed to a worker.
        shared.take_signal();
        let mut stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(()),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::ConnectionAborted => continue,
            Err(_) => return Err(()),
        };
        // macOS hands out accepted sockets with the listener's O_NONBLOCK.
        if stream.set_nonblocking(false).is_err() {
            continue;
        }
        let Ok(handle) = stream.try_clone() else {
            continue;
        };
        let id = {
            let mut state = shared.state();
            if let Some(budget) = state.refuse_until {
                // Stopped while this connection waited: never hand it to a worker.
                drop(state);
                if Instant::now() >= budget {
                    // Out of budget: close it and leave the rest to shut_down.
                    return Ok(());
                }
                let wait = shared.state().queued_wait;
                refuse(shared, stream, (Instant::now() + wait).min(budget));
                continue;
            }
            if state.sessions >= MAX_SESSIONS {
                None
            } else {
                let id = state.next_session;
                state.next_session += 1;
                state.sessions += 1;
                state.streams.insert(id, handle);
                state.last_activity = Instant::now();
                Some(id)
            }
        };
        let Some(id) = id else {
            let _ = reply(
                &mut stream,
                &Value::Null,
                Err(("E_SESSION_LIMIT", "Too many sessions.")),
            );
            continue;
        };
        let worker = Arc::clone(shared);
        let spawned = std::thread::Builder::new()
            .name("hack-service-session".into())
            .spawn(move || {
                // Released however the session ends, a panic included.
                let _slot = SessionSlot {
                    shared: &worker,
                    id,
                };
                session(&worker, stream);
            });
        if spawned.is_err() {
            // The stream moved into the failed closure and is closed with it.
            end_session(shared, id);
            return Err(());
        }
    }
}

/// A session's slot, given back when the session thread ends for any reason.
struct SessionSlot<'a> {
    shared: &'a Shared,
    id: u64,
}

impl Drop for SessionSlot<'_> {
    fn drop(&mut self) {
        end_session(self.shared, self.id);
    }
}

/// One request in progress, counted until it ends for any reason.
struct Busy<'a>(&'a Shared);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.busy -= 1;
        state.last_activity = Instant::now();
        drop(state);
        self.0.changed.notify_all();
    }
}

fn end_session(shared: &Shared, id: u64) {
    let mut state = shared.state();
    state.sessions -= 1;
    state.streams.remove(&id);
    state.last_activity = Instant::now();
    drop(state);
    shared.changed.notify_all();
    shared.wake();
}

/// Unknown and duplicate fields are refused by the derive.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    v: u64,
    id: String,
    op: String,
    #[serde(default)]
    args: Value,
    #[serde(default, deserialize_with = "text")]
    session: Option<String>,
    /// Field presence, whatever the value, including `null`.
    #[serde(default, rename = "intent", deserialize_with = "present")]
    has_intent: bool,
    #[serde(default, rename = "private", deserialize_with = "present")]
    has_private: bool,
    #[serde(default, deserialize_with = "timings_request")]
    timings: Option<ServiceTimingsRequest>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceTimingsRequest {
    trace: String,
    parent: String,
}

fn timings_request<'de, D: Deserializer<'de>>(
    value: D,
) -> Result<Option<ServiceTimingsRequest>, D::Error> {
    ServiceTimingsRequest::deserialize(value).map(Some)
}

/// A string when present; `null` and other types are refused.
fn text<'de, D: Deserializer<'de>>(value: D) -> Result<Option<String>, D::Error> {
    String::deserialize(value).map(Some)
}

fn present<'de, D: Deserializer<'de>>(value: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(value)?;
    Ok(true)
}

/// A request is a JSON object; the derive would also accept a positional array.
fn parse(body: &[u8]) -> Option<Request> {
    let first = body.iter().find(|byte| !byte.is_ascii_whitespace())?;
    if *first != b'{' {
        return None;
    }
    serde_json::from_slice(body).ok()
}

type Refusal = (&'static str, &'static str);

/// Reserve one refusal reply: counted as busy, so shutdown waits for it before
/// it closes the session's socket. `None` once shutdown has closed the
/// sessions: write nothing then, so the client sees a close at a frame
/// boundary, never a cut frame.
fn reserve_reply(shared: &Shared) -> Option<Busy<'_>> {
    let mut state = shared.state();
    if state.closing {
        return None;
    }
    state.busy += 1;
    drop(state);
    Some(Busy(shared))
}

/// Non-blocking peer disconnect probe for an open client session socket.
/// Returns `true` when the client has closed or reset its side of the socket.
fn peer_disconnected(stream: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let fd = stream.as_raw_fd();
    loop {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
            revents: 0,
        };
        // SAFETY: `pfd` points to a single initialized `pollfd` for the duration of the call.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        if rc < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return true;
        }
        if rc == 0 {
            return false;
        }
        if pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            return true;
        }
        if pfd.revents & libc::POLLIN != 0 {
            let mut byte = 0u8;
            // SAFETY: `byte` is valid writable 1-byte storage; `MSG_PEEK | MSG_DONTWAIT` never consumes data or blocks.
            let peek = unsafe {
                libc::recv(
                    fd,
                    (&mut byte as *mut u8).cast(),
                    1,
                    libc::MSG_PEEK | libc::MSG_DONTWAIT,
                )
            };
            if peek == 0 {
                return true;
            }
            if peek < 0 {
                let err = std::io::Error::last_os_error().raw_os_error();
                if err == Some(libc::EINTR) {
                    continue;
                }
                return !matches!(err, Some(code) if code == libc::EAGAIN || code == libc::EWOULDBLOCK);
            }
        }
        return false;
    }
}

fn session(shared: &Shared, mut stream: UnixStream) {
    if crate::node::peer_uid(&stream).ok() != Some(euid()) {
        return;
    }
    let mut greeted = false;
    loop {
        let body = match frame::read(&mut stream, SESSION_IDLE, CONTROL_FRAME_LIMIT) {
            Ok(body) => Zeroizing::new(body),
            Err(frame::FrameError::TooLarge(_)) => {
                if let Some(_reply) = reserve_reply(shared) {
                    let _ = reply(
                        &mut stream,
                        &Value::Null,
                        Err(("E_FRAME_TOO_LARGE", "Frame too large.")),
                    );
                }
                return;
            }
            Err(_) => return,
        };
        let Some(request) = parse(&body) else {
            if let Some(_reply) = reserve_reply(shared) {
                let _ = reply(
                    &mut stream,
                    &Value::Null,
                    Err(("E_BAD_FRAME", "Unreadable request.")),
                );
            }
            return;
        };
        let id = json!(request.id);
        {
            let mut state = shared.state();
            if state.stopping.is_some() {
                drop(state);
                let Some(refusing) = reserve_reply(shared) else {
                    return;
                };
                let refused = Err(("E_SERVICE_DRAINING", "The service is stopping."));
                let written = reply(&mut stream, &id, refused);
                drop(refusing);
                if written.is_err() {
                    return;
                }
                continue;
            }
            state.busy += 1;
            state.last_activity = Instant::now();
        }
        let busy = Busy(shared);
        let capture = request.timings.as_ref().and_then(|ctx| {
            crate::timings::capture_collector(
                &ctx.trace,
                &ctx.parent,
                crate::timings::Role::Runtime,
            )
        });
        let result = match &capture {
            Some((collector, _)) => crate::timings::observe(
                Some(collector),
                crate::timings::Step::ServiceRequest,
                None,
                |_| answer(shared, &mut greeted, &request, &body, &stream),
            ),
            None => answer(shared, &mut greeted, &request, &body, &stream),
        };
        let timing_lines = capture
            .as_ref()
            .map(|(_, sink)| sink.take_lines())
            .filter(|lines| !lines.is_empty());
        let written = reply_with_timings(
            &mut stream,
            &id,
            result,
            timing_lines.as_deref(),
            response_frame_limit(&request.op),
        );
        drop(busy);
        if written.is_err() {
            return;
        }
    }
}

fn answer(
    shared: &Shared,
    greeted: &mut bool,
    request: &Request,
    raw_body: &[u8],
    stream: &UnixStream,
) -> Result<Value, Refusal> {
    if request.v != u64::from(FRAME_VERSION) {
        return Err(("E_FRAME_VERSION", "Unsupported frame version."));
    }
    if request.id.is_empty()
        || request.id.len() > 64
        || request.session.as_ref().is_some_and(|s| s.len() > 64)
    {
        return Err(("E_BAD_FRAME", "Request id or session out of bounds."));
    }
    let (name, version) = request.op.split_once('@').unwrap_or((&request.op, "1"));
    if request.has_private && name != "graph.exec_private" {
        return Err((
            "E_PRIVATE_REFUSED",
            "This operation takes no private input.",
        ));
    }
    if !OPS.contains(&name) {
        return Err(("E_UNKNOWN_OP", "Unknown operation."));
    }
    if version != "1" {
        return Err(("E_OP_VERSION", "Unsupported operation version."));
    }
    if request.has_intent {
        return Err(("E_BAD_FRAME", "A read operation takes no intent."));
    }
    if name != "hello" && !*greeted {
        return Err(("E_HELLO_REQUIRED", "Send hello first."));
    }
    let identity = shared.identity.public();
    match name {
        "hello" => {
            let kind = request.args.pointer("/client/kind").and_then(Value::as_str);
            if !matches!(kind, Some("cli" | "desktop" | "dashboard")) {
                return Err(("E_BAD_REQUEST", "hello needs client.kind."));
            }
            *greeted = true;
            Ok(json!({
                "schema": "hack.runtime.service.hello.v1",
                "frame": FRAME_VERSION,
                "service": identity,
                "timings": true,
                "ops": OPS.iter().map(|op| json!({"name": op, "versions": [1]})).collect::<Vec<_>>(),
                "limits": {"sessions": MAX_SESSIONS, "control_frame_bytes": CONTROL_FRAME_LIMIT},
            }))
        }
        "service.status" => Ok(json!({
            "schema": "hack.runtime.service.status.v1",
            "service": identity,
            "started_at_ms": shared.identity.started_at_ms as u64,
            "sessions": shared.state().sessions,
            "busy": shared.state().busy,
            "idle_seconds": shared.idle.as_secs(),
        })),
        "runtime.status" => {
            let candidate = require_candidate(shared)?;
            encode_result(crate::provider::status(candidate))
        }
        "runtime.probe" => runtime_probe_rpc(shared, &request.args),
        "runtime.up_warm" => runtime_up_warm_rpc(shared, &request.args),
        "runtime.admit_images" => admit_images_rpc(&request.args),
        "image.ensure_warm" => image_ensure_warm_rpc(shared, &request.args),
        "graph.status" => {
            let run_id = parse_run_id(&request.args)?;
            let candidate = require_candidate(shared)?;
            #[cfg(target_os = "macos")]
            {
                encode_result(crate::provider::graph::status::inspect(candidate, run_id))
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (candidate, run_id);
                Err(("E_UNSUPPORTED_HOST", "This graph operation requires macOS."))
            }
        }
        "graph.status_with_owner" => {
            let run_id = parse_run_id(&request.args)?;
            let candidate = require_candidate(shared)?;
            #[cfg(target_os = "macos")]
            {
                encode_result(crate::provider::graph::status::inspect_with_owner(
                    candidate, run_id,
                ))
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (candidate, run_id);
                Err(("E_UNSUPPORTED_HOST", "This graph operation requires macOS."))
            }
        }
        "graph.observe" => {
            let run_id = parse_run_id(&request.args)?;
            let candidate = require_candidate(shared)?;
            #[cfg(target_os = "macos")]
            {
                encode_result(crate::provider::graph::observe(candidate, run_id))
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (candidate, run_id);
                Err(("E_UNSUPPORTED_HOST", "This graph operation requires macOS."))
            }
        }
        "graph.owner_status" => {
            let run_id = parse_run_id(&request.args)?;
            let candidate = require_candidate(shared)?;
            #[cfg(target_os = "macos")]
            {
                encode_result(crate::provider::graph::foreground::request(
                    candidate, run_id, None,
                ))
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (candidate, run_id);
                Err(("E_UNSUPPORTED_HOST", "This graph operation requires macOS."))
            }
        }
        "runtime.setup_inspect" => setup_inspect_rpc(shared, &request.args),
        "runtime.check_project_share" => check_project_share_rpc(shared, &request.args),
        "runtime.managed_hostname_authority" => {
            parse_empty_args(&request.args)?;
            let candidate = require_candidate(shared)?;
            encode_result(crate::provider::hostname_authority::managed::inspect(
                candidate,
            ))
        }
        "graph.inspect" => graph_inspect_rpc(shared, &request.args),
        "graph.foreground_owner" => {
            let run_id = parse_run_id(&request.args)?;
            let candidate = require_candidate(shared)?;
            #[cfg(target_os = "macos")]
            {
                encode_result(crate::provider::graph::foreground_owner(candidate, run_id))
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (candidate, run_id);
                Err(("E_UNSUPPORTED_HOST", "This graph operation requires macOS."))
            }
        }
        "graph.retained_preflight" => graph_retained_preflight_rpc(shared, &request.args),
        "graph.restore_selection" => graph_restore_selection_rpc(shared, &request.args),
        "graph.refresh_dependencies" => {
            graph_refresh_dependencies_rpc(shared, &request.args, stream)
        }
        "graph.run_selection" => graph_run_selection_rpc(shared, &request.args),
        "graph.logs" => graph_logs_rpc(shared, raw_body, &request.args),
        "graph.exec" => graph_exec_rpc(shared, raw_body, &request.args, stream),
        "graph.exec_private" => {
            if !request.has_private {
                return Err((
                    "E_BAD_REQUEST",
                    "graph.exec_private requires private environment input.",
                ));
            }
            graph_exec_private_rpc(shared, raw_body, &request.args, stream)
        }
        "graph.source_compatibility" => graph_source_compatibility_rpc(shared, &request.args),
        "graph.sleep" => {
            let run_id = parse_run_id(&request.args)?;
            let candidate = require_candidate(shared)?;
            #[cfg(target_os = "macos")]
            {
                encode_result(crate::provider::graph::sleep(candidate, run_id))
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (candidate, run_id);
                Err(("E_UNSUPPORTED_HOST", "This graph operation requires macOS."))
            }
        }
        "graph.wake" => {
            let args = parse_graph_wake_args(&request.args)?;
            let candidate = require_candidate(shared)?;
            #[cfg(target_os = "macos")]
            {
                encode_result(crate::provider::graph::wake_with_expected(
                    candidate,
                    &args.run_id,
                    args.expected_containers.as_ref(),
                ))
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (candidate, args);
                Err(("E_UNSUPPORTED_HOST", "This graph operation requires macOS."))
            }
        }
        "graph.cleanup" => {
            let run_id = parse_run_id(&request.args)?;
            let candidate = require_candidate(shared)?;
            #[cfg(target_os = "macos")]
            {
                match crate::provider::graph::foreground_owned(candidate, run_id) {
                    Ok(true) => encode_result(crate::provider::graph::foreground::cleanup_request(
                        candidate, run_id, false,
                    )),
                    Ok(false) => {
                        encode_result(crate::provider::graph::cleanup(candidate, run_id, false))
                    }
                    Err(error) => encode_result::<()>(Err(error)),
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (candidate, run_id);
                Err(("E_UNSUPPORTED_HOST", "This graph operation requires macOS."))
            }
        }
        "project.plan" => project_plan_rpc(shared, &request.args),
        "project.source_size" => project_source_size_rpc(shared, &request.args),
        #[cfg(feature = "service-test-hooks")]
        "test.hold" => {
            std::thread::sleep(TEST_HOLD);
            Ok(json!({"held": true}))
        }
        #[cfg(feature = "service-test-hooks")]
        "test.env" => {
            let mut names: Vec<String> = std::env::vars_os()
                .map(|(name, _)| name.to_string_lossy().into_owned())
                .collect();
            names.sort();
            Ok(json!({"names": names}))
        }
        "service.retire" => {
            // `Retire`: everything after this reply is refused.
            shared.stop(Outcome::Retired);
            Ok(json!({"schema": "hack.runtime.service.retire.v1", "draining": true}))
        }
        _ => Err(("E_UNKNOWN_OP", "Unknown operation.")),
    }
}

const RPC_PATH_LIMIT: usize = 4096;
const RPC_BRIDGE_DEMAND_LIMIT: usize = 16 * 1024;
const RPC_NORMALIZED_FILE_LIMIT: usize = 256 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

fn parse_empty_args(args: &Value) -> Result<(), Refusal> {
    if args.is_null() {
        return Ok(());
    }
    serde_json::from_value::<EmptyArgs>(args.clone())
        .map(|_| ())
        .map_err(|_| ("E_BAD_REQUEST", "Operation accepts no arguments."))
}

fn validate_path_arg(value: &str, require_absolute: bool) -> Result<&Path, Refusal> {
    if value.is_empty() || value.len() > RPC_PATH_LIMIT || value.as_bytes().contains(&0) {
        return Err(("E_BAD_REQUEST", "Path argument is empty or out of bounds."));
    }
    let path = Path::new(value);
    if require_absolute && !path.is_absolute() {
        return Err(("E_BAD_REQUEST", "Path argument must be absolute."));
    }
    Ok(path)
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetupInspectArgs {
    #[serde(default)]
    quiescence: bool,
}

fn setup_inspect_rpc(shared: &Shared, args: &Value) -> Result<Value, Refusal> {
    let parsed = if args.is_null() {
        SetupInspectArgs { quiescence: false }
    } else {
        serde_json::from_value::<SetupInspectArgs>(args.clone()).map_err(|_| {
            (
                "E_BAD_REQUEST",
                "runtime.setup_inspect accepts only an optional boolean quiescence flag.",
            )
        })?
    };
    let candidate = require_candidate(shared)?;
    if candidate.channel == "installed-candidate" {
        if parsed.quiescence {
            encode_result(crate::provider::setup::inspect_home_quiescence(
                &candidate.checkout,
            ))
        } else {
            encode_result(crate::provider::setup::inspect_home(&candidate.checkout))
        }
    } else if parsed.quiescence {
        Err((
            "E_BAD_REQUEST",
            "runtime.setup_inspect quiescence requires an installed candidate.",
        ))
    } else {
        encode_result(crate::provider::setup::inspect_candidate(candidate))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckProjectShareArgs {
    project_share: String,
    unfiltered_source: bool,
    #[serde(default)]
    bridge_demand: Option<Value>,
}

fn check_project_share_rpc(shared: &Shared, args: &Value) -> Result<Value, Refusal> {
    let parsed: CheckProjectShareArgs = serde_json::from_value(args.clone()).map_err(|_| {
        (
            "E_BAD_REQUEST",
            "runtime.check_project_share requires project_share, unfiltered_source, and optional bridge_demand.",
        )
    })?;
    if !parsed.unfiltered_source {
        return Err((
            "E_BAD_REQUEST",
            "runtime.check_project_share requires unfiltered_source=true.",
        ));
    }
    let project = validate_path_arg(&parsed.project_share, true)?;
    let bridges = match parsed.bridge_demand {
        None => None,
        Some(value) => {
            let encoded = serde_json::to_string(&value).map_err(|_| {
                (
                    "E_BAD_REQUEST",
                    "runtime.check_project_share bridge_demand could not be encoded.",
                )
            })?;
            if encoded.len() > RPC_BRIDGE_DEMAND_LIMIT {
                return Err((
                    "E_BAD_REQUEST",
                    "runtime.check_project_share bridge_demand exceeds its input bound.",
                ));
            }
            match serde_json::from_value::<crate::provider::graph::BridgeDemand>(value) {
                Ok(demand) => Some(demand),
                Err(_) => {
                    return encode_result::<()>(Err(CandidateError::new(
                        "invalid_arguments",
                        "Invalid project bridge demand.",
                    )));
                }
            }
        }
    };
    let candidate = require_candidate(shared)?;
    let share = match crate::provider::ProjectShareIntent::approve(project, true) {
        Ok(share) => share,
        Err(error) => return encode_result::<()>(Err(error)),
    };
    encode_result(crate::provider::check_project_share_with_bridges(
        candidate,
        &share,
        bridges.as_ref(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectPlanArgs {
    project: String,
    file: String,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    profiles: Vec<String>,
    #[serde(default)]
    start_managed_services: Vec<String>,
    #[serde(default)]
    normalized_file: Option<String>,
    #[serde(default)]
    expect_original: Option<String>,
    #[serde(default)]
    expect_namespace: Option<String>,
}

fn load_normalized_file(path: &Path) -> Result<Vec<u8>, CandidateError> {
    let invalid = || {
        CandidateError::new(
            "normalized_cli_input",
            "Normalized input requires --normalized-file, --expect-original and --expect-namespace together; only project plan/capture/publish-source/verify-source and fresh graph run/serve support it. Public input must be a bounded, unchanged regular file; values omitted.",
        )
    };
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| invalid())?;
    let before = file.metadata().map_err(|_| invalid())?;
    if !before.is_file()
        || before.nlink() != 1
        || before.len() == 0
        || before.len() > RPC_NORMALIZED_FILE_LIMIT as u64
    {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take((RPC_NORMALIZED_FILE_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    let after = file.metadata().map_err(|_| invalid())?;
    if bytes.len() as u64 != before.len()
        || after.len() != before.len()
        || after.mtime() != before.mtime()
        || after.mtime_nsec() != before.mtime_nsec()
        || after.ctime() != before.ctime()
        || after.ctime_nsec() != before.ctime_nsec()
    {
        return Err(invalid());
    }
    Ok(bytes)
}

fn project_plan_rpc(shared: &Shared, args: &Value) -> Result<Value, Refusal> {
    let parsed: ProjectPlanArgs = serde_json::from_value(args.clone()).map_err(|_| {
        (
            "E_BAD_REQUEST",
            "project.plan requires project and file with optional bounded review fields.",
        )
    })?;
    let project = validate_path_arg(&parsed.project, true)?;
    let compose_file = validate_path_arg(&parsed.file, false)?;
    if parsed.profiles.len() > 64
        || parsed.start_managed_services.len() > crate::project::MAX_COMPOSE_SERVICES
    {
        return Err((
            "E_BAD_REQUEST",
            "project.plan arguments exceed input bounds.",
        ));
    }
    let normalized = match (
        parsed.normalized_file.as_deref(),
        parsed.expect_original.as_deref(),
        parsed.expect_namespace.as_deref(),
    ) {
        (None, None, None) => None,
        (Some(file), Some(original), Some(namespace))
            if is_sha256_hex(original) && is_sha256_hex(namespace) =>
        {
            Some((validate_path_arg(file, true)?, original, namespace))
        }
        _ => {
            return Err((
                "E_BAD_REQUEST",
                "project.plan requires normalized_file, expect_original, and expect_namespace together.",
            ));
        }
    };
    let candidate = require_candidate(shared)?;
    if let Some(branch) = parsed.branch.as_deref()
        && let Err(error) = crate::validate_branch(branch)
    {
        return encode_result::<()>(Err(error));
    }
    let options = crate::project::PlanOptions {
        branch: parsed.branch.as_deref(),
        project,
        compose_file,
        profiles: &parsed.profiles,
    };
    let report = match normalized {
        Some((file, original, namespace)) => {
            let bytes = match load_normalized_file(file) {
                Ok(bytes) => bytes,
                Err(error) => return encode_result::<()>(Err(error)),
            };
            crate::project::plan_normalized(
                candidate,
                crate::project::NormalizedComposeOptions {
                    branch: options.branch,
                    project: options.project,
                    compose_file: options.compose_file,
                    profiles: options.profiles,
                    expected_namespace: namespace,
                    expected_compose_sha256: original,
                    compose_bytes: &bytes,
                },
            )
        }
        None => crate::project::plan(candidate, options),
    };
    let mut report = match report {
        Ok(report) => report,
        Err(error) => return encode_result::<()>(Err(error)),
    };
    if let Err(error) =
        crate::project::review_start_delivery(&mut report, &parsed.start_managed_services)
    {
        return encode_result::<()>(Err(error));
    }
    encode_result(Ok(report))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectSourceSizeArgs {
    project: String,
}

fn project_source_size_rpc(shared: &Shared, args: &Value) -> Result<Value, Refusal> {
    let parsed: ProjectSourceSizeArgs = serde_json::from_value(args.clone()).map_err(|_| {
        (
            "E_BAD_REQUEST",
            "project.source_size requires an absolute project path.",
        )
    })?;
    let project = validate_path_arg(&parsed.project, true)?;
    let candidate = require_candidate(shared)?;
    let preview = match candidate.plan(project) {
        Ok(preview) => preview,
        Err(error) => return encode_result::<()>(Err(error)),
    };
    encode_result(crate::project::source_budget::report(&preview.source))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdmitImagesArgs {
    references: Vec<String>,
    #[serde(default)]
    policy_flags: Vec<String>,
}

fn admit_images_rpc(args: &Value) -> Result<Value, Refusal> {
    let parsed: AdmitImagesArgs = serde_json::from_value(args.clone()).map_err(|_| {
        (
            "E_BAD_REQUEST",
            "runtime.admit_images requires references and optional policy_flags arrays.",
        )
    })?;
    if parsed.references.len() > 64 || parsed.policy_flags.len() > 64 {
        return Err((
            "E_BAD_REQUEST",
            "runtime.admit_images batch exceeds its input bound.",
        ));
    }
    let flags: Vec<&str> = parsed.policy_flags.iter().map(String::as_str).collect();
    let policy = match crate::provider::image_policy::ImagePolicy::from_flags(&flags) {
        Ok(policy) => policy,
        Err(error) => return encode_result::<()>(Err(error)),
    };
    encode_result(crate::provider::registry_image::admit_batch(
        &parsed.references,
        &policy,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeUpWarmArgs {
    profile: String,
    #[serde(default)]
    bridges: Option<u8>,
    #[serde(default)]
    minimum_bridges: Option<u8>,
    #[serde(default)]
    dependencies: Option<u8>,
    #[serde(default)]
    minimum_dependencies: Option<u8>,
    #[serde(default)]
    internet: bool,
    #[serde(default)]
    allow_hosts: Vec<String>,
    #[serde(default)]
    project_share: Option<String>,
    #[serde(default)]
    unfiltered_source: bool,
    #[serde(default)]
    retained_run: Option<String>,
    #[serde(default)]
    retained_selection: Option<String>,
    #[serde(default)]
    prepared_base: Option<String>,
    #[serde(default)]
    prepared_base_store: Option<String>,
    #[serde(default)]
    amd64_emulation: bool,
    #[serde(default)]
    report_lease_wait: bool,
}

fn runtime_up_warm_rpc(shared: &Shared, args: &Value) -> Result<Value, Refusal> {
    use crate::provider::{
        BridgeIntent, DependencySocketIntent, NetworkIntent, Profile, ProjectShareIntent,
        SocketRequests, WarmUpOutcome, prepared_start,
    };
    let parsed: RuntimeUpWarmArgs = serde_json::from_value(args.clone()).map_err(|_| {
        (
            "E_BAD_REQUEST",
            "runtime.up_warm requires profile and bounded startup options.",
        )
    })?;
    let profile = match parsed.profile.as_str() {
        "research" => Profile::Research,
        "development" => Profile::Development,
        _ => {
            return Err((
                "E_BAD_REQUEST",
                "runtime.up_warm profile must be research or development.",
            ));
        }
    };
    if (parsed.bridges.is_some() && parsed.minimum_bridges.is_some())
        || (parsed.dependencies.is_some() && parsed.minimum_dependencies.is_some())
        || (parsed.internet && !parsed.allow_hosts.is_empty())
        || parsed.allow_hosts.len() > 64
        || parsed.unfiltered_source != parsed.project_share.is_some()
        || (parsed.project_share.is_some() && profile != Profile::Development)
        || (parsed.prepared_base_store.is_some() && parsed.prepared_base.is_none())
    {
        return Err((
            "E_BAD_REQUEST",
            "runtime.up_warm arguments violate startup option constraints.",
        ));
    }
    if let Some(mode) = parsed.prepared_base.as_deref()
        && prepared_start::Mode::parse(mode).is_none()
    {
        return Err((
            "E_BAD_REQUEST",
            "runtime.up_warm prepared_base must be prefer or require.",
        ));
    }
    if let Some(store) = parsed.prepared_base_store.as_deref() {
        validate_path_arg(store, true)?;
    }
    let retained = match (
        parsed.retained_run.as_deref(),
        parsed.retained_selection.as_deref(),
    ) {
        (None, None) => None,
        (Some(run), Some(selection))
            if is_sha256_hex(selection)
                && parsed.project_share.is_some()
                && profile == Profile::Development =>
        {
            Some((validate_run_id_str(run)?, selection))
        }
        _ => {
            return Err((
                "E_BAD_REQUEST",
                "runtime.up_warm retained startup requires run, selection, development profile, and project_share.",
            ));
        }
    };
    let project_share_path = match parsed.project_share.as_deref() {
        Some(path) => Some(validate_path_arg(path, true)?),
        None => None,
    };
    let candidate = require_candidate(shared)?;
    if parsed.prepared_base.is_some()
        && parsed.prepared_base_store.is_none()
        && candidate.channel != "installed-candidate"
    {
        return encode_result::<()>(Err(CandidateError::new(
            "invalid_arguments",
            "A development checkout needs an explicit absolute prepared-base store.",
        )));
    }
    let bridges = match parsed.bridges.map(BridgeIntent::new).transpose() {
        Ok(value) => value,
        Err(error) => return encode_result::<()>(Err(error)),
    };
    let minimum_bridges = match parsed.minimum_bridges.map(BridgeIntent::new).transpose() {
        Ok(value) => value,
        Err(error) => return encode_result::<()>(Err(error)),
    };
    let dependencies = match parsed
        .dependencies
        .map(DependencySocketIntent::new)
        .transpose()
    {
        Ok(value) => value,
        Err(error) => return encode_result::<()>(Err(error)),
    };
    let minimum_dependencies = match parsed
        .minimum_dependencies
        .map(DependencySocketIntent::new)
        .transpose()
    {
        Ok(value) => value,
        Err(error) => return encode_result::<()>(Err(error)),
    };
    let network = if parsed.internet {
        Some(NetworkIntent::Internet)
    } else if parsed.allow_hosts.is_empty() {
        None
    } else {
        match NetworkIntent::approved_hosts(parsed.allow_hosts) {
            Ok(intent) => Some(intent),
            Err(error) => return encode_result::<()>(Err(error)),
        }
    };
    let share = match project_share_path
        .map(|project| ProjectShareIntent::approve(project, true))
        .transpose()
    {
        Ok(share) => share,
        Err(error) => return encode_result::<()>(Err(error)),
    };
    let sockets = SocketRequests {
        bridges,
        minimum_bridges,
        dependencies,
        minimum_dependencies,
    };
    let run = || {
        crate::provider::up_warm(
            candidate,
            profile,
            sockets,
            network,
            share,
            prepared_start::Start {
                retained,
                prepared: None,
                amd64_emulation: parsed.amd64_emulation,
            },
        )
    };
    let result = if parsed.report_lease_wait {
        crate::provider::state::with_lease_wait_fallback(LEASE_WAIT_FALLBACK_AFTER, run)
    } else {
        run()
    };
    match result {
        Ok(WarmUpOutcome::Running(status)) => encode_result(Ok(*status)),
        Ok(WarmUpOutcome::NeedsFullUp) => Err((
            "E_NEEDS_FULL_UP",
            "Runtime requires full startup or recovery.",
        )),
        Err(error) if error.code == crate::provider::state::SERVICE_LEASE_WAIT_FALLBACK_CODE => {
            Err((
                "E_LEASE_WAIT_FALLBACK",
                "Provider lease contention requires direct client wait reporting.",
            ))
        }
        Err(error) => encode_result::<()>(Err(error)),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageEnsureWarmArgs {
    jobs: Vec<(String, crate::provider::image_platform::PlatformPolicy)>,
    #[serde(default)]
    policy_flags: Vec<String>,
    #[serde(default)]
    single: bool,
}

fn image_ensure_warm_rpc(shared: &Shared, args: &Value) -> Result<Value, Refusal> {
    use crate::provider::image_ensure::{self, WarmEnsureOutcome};
    let parsed: ImageEnsureWarmArgs = serde_json::from_value(args.clone()).map_err(|_| {
        (
            "E_BAD_REQUEST",
            "image.ensure_warm requires jobs array with optional policy_flags and single boolean.",
        )
    })?;
    if parsed.jobs.len() > 64 || parsed.policy_flags.len() > 64 {
        return Err((
            "E_BAD_REQUEST",
            "image.ensure_warm batch exceeds its input bound.",
        ));
    }
    if parsed.single && parsed.jobs.len() != 1 {
        return Err((
            "E_BAD_REQUEST",
            "image.ensure_warm single mode requires exactly one job.",
        ));
    }
    if parsed
        .jobs
        .iter()
        .any(|(reference, _)| reference.is_empty() || reference.len() > 1024)
    {
        return Err((
            "E_BAD_REQUEST",
            "image.ensure_warm image reference is empty or out of bounds.",
        ));
    }
    let flags: Vec<&str> = parsed.policy_flags.iter().map(String::as_str).collect();
    let policy = match crate::provider::image_policy::ImagePolicy::from_flags(&flags) {
        Ok(policy) => policy,
        Err(error) => return encode_result::<()>(Err(error)),
    };
    let candidate = require_candidate(shared)?;
    if parsed.single {
        let (reference, platform) = &parsed.jobs[0];
        match image_ensure::ensure_warm(candidate, reference, &policy, *platform) {
            Ok(WarmEnsureOutcome::Verified(image)) => encode_result(Ok(image)),
            Ok(WarmEnsureOutcome::NeedsFullEnsure) => {
                Err(("E_NEEDS_FULL_IMAGE_ENSURE", "Image requires full ensure."))
            }
            Err(error) => encode_result::<()>(Err(error)),
        }
    } else {
        match image_ensure::ensure_batch_warm(candidate, &parsed.jobs, &policy) {
            Ok(WarmEnsureOutcome::Verified(entries)) => encode_result(Ok(entries)),
            Ok(WarmEnsureOutcome::NeedsFullEnsure) => Err((
                "E_NEEDS_FULL_IMAGE_ENSURE",
                "Image batch requires full ensure.",
            )),
            Err(error) => encode_result::<()>(Err(error)),
        }
    }
}

fn require_candidate(shared: &Shared) -> Result<&crate::Candidate, Refusal> {
    shared.candidate.as_ref().ok_or((
        "E_SERVICE_UNAVAILABLE",
        "This service has no candidate context.",
    ))
}

fn validate_run_id_str(run_id: &str) -> Result<&str, Refusal> {
    if run_id.len() == 32
        && run_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(run_id)
    } else {
        Err((
            "E_BAD_REQUEST",
            "Operation requires a 32-character hexadecimal run_id.",
        ))
    }
}

fn parse_run_id(args: &Value) -> Result<&str, Refusal> {
    let object = args
        .as_object()
        .ok_or(("E_BAD_REQUEST", "Operation requires an object with run_id."))?;
    if object.len() != 1 {
        return Err((
            "E_BAD_REQUEST",
            "Operation accepts only a 32-character hexadecimal run_id.",
        ));
    }
    let run_id = object.get("run_id").and_then(Value::as_str).ok_or((
        "E_BAD_REQUEST",
        "Operation requires a 32-character hexadecimal run_id.",
    ))?;
    validate_run_id_str(run_id)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphWakeArgs {
    run_id: String,
    #[serde(default)]
    expected_containers: Option<std::collections::BTreeMap<String, String>>,
}

fn parse_graph_wake_args(args: &Value) -> Result<GraphWakeArgs, Refusal> {
    let parsed: GraphWakeArgs = serde_json::from_value(args.clone()).map_err(|_| {
        (
            "E_BAD_REQUEST",
            "graph.wake requires run_id and optional expected_containers map.",
        )
    })?;
    validate_run_id_str(&parsed.run_id)?;
    if let Some(expected) = &parsed.expected_containers {
        if expected.is_empty() || expected.len() > 32 {
            return Err((
                "E_BAD_REQUEST",
                "graph.wake expected_containers must contain between 1 and 32 entries.",
            ));
        }
        for (service, id) in expected {
            let valid_service = !service.is_empty()
                && service.len() <= 128
                && service
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
            let valid_id = id.len() == 64
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
            if !valid_service || !valid_id {
                return Err((
                    "E_BAD_REQUEST",
                    "graph.wake expected_containers requires valid service names and 64-hex container IDs.",
                ));
            }
        }
    }
    Ok(parsed)
}

/// Cap silent lease contention for service reads whose caller wants `onLeaseWait`
/// progress lines: well below `state::LEASE_WAIT_REPORT_AFTER` (3 s) so the client
/// falls back to the direct CLI path before a long wait would otherwise report.
const LEASE_WAIT_FALLBACK_AFTER: Duration = Duration::from_millis(200);

fn encode_lease_read<T: serde::Serialize>(
    report_lease_wait: bool,
    run: impl FnOnce() -> Result<T, CandidateError>,
) -> Result<Value, Refusal> {
    let result = if report_lease_wait {
        crate::provider::state::with_lease_wait_fallback(LEASE_WAIT_FALLBACK_AFTER, run)
    } else {
        run()
    };
    if let Err(error) = &result
        && error.code == crate::provider::state::SERVICE_LEASE_WAIT_FALLBACK_CODE
    {
        return Err((
            "E_LEASE_WAIT_FALLBACK",
            "Provider lease contention requires direct client wait reporting.",
        ));
    }
    encode_result(result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphInspectArgs {
    run_id: String,
    #[serde(default)]
    startup_wait: bool,
    #[serde(default)]
    report_lease_wait: bool,
}

fn graph_inspect_rpc(shared: &Shared, args: &Value) -> Result<Value, Refusal> {
    let parsed: GraphInspectArgs = serde_json::from_value(args.clone()).map_err(|_| {
        (
            "E_BAD_REQUEST",
            "graph.inspect requires run_id with optional startup_wait and report_lease_wait flags.",
        )
    })?;
    let run_id = validate_run_id_str(&parsed.run_id)?;
    let candidate = require_candidate(shared)?;
    encode_lease_read(parsed.report_lease_wait, || {
        crate::provider::graph::inspect_with_startup_wait(candidate, run_id, parsed.startup_wait)
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphLeaseReadArgs {
    run_id: String,
    #[serde(default)]
    report_lease_wait: bool,
}

fn graph_retained_preflight_rpc(shared: &Shared, args: &Value) -> Result<Value, Refusal> {
    let parsed: GraphLeaseReadArgs = serde_json::from_value(args.clone()).map_err(|_| {
        (
            "E_BAD_REQUEST",
            "graph.retained_preflight requires run_id with optional report_lease_wait flag.",
        )
    })?;
    let run_id = validate_run_id_str(&parsed.run_id)?;
    let candidate = require_candidate(shared)?;
    #[cfg(target_os = "macos")]
    {
        encode_lease_read(parsed.report_lease_wait, || {
            crate::provider::graph::retained_startup_preflight(candidate, run_id)
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (candidate, run_id, parsed.report_lease_wait);
        Err(("E_UNSUPPORTED_HOST", "This graph operation requires macOS."))
    }
}

fn graph_refresh_dependencies_rpc(
    shared: &Shared,
    args: &Value,
    stream: &UnixStream,
) -> Result<Value, Refusal> {
    let parsed: GraphLeaseReadArgs = serde_json::from_value(args.clone()).map_err(|_| {
        (
            "E_BAD_REQUEST",
            "graph.refresh_dependencies requires run_id with optional report_lease_wait flag.",
        )
    })?;
    let run_id = validate_run_id_str(&parsed.run_id)?;
    let candidate = require_candidate(shared)?;
    #[cfg(target_os = "macos")]
    {
        encode_lease_read(parsed.report_lease_wait, || {
            crate::provider::graph::foreground::refresh_dependencies_request_checked(
                candidate,
                run_id,
                Some(stream),
            )
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (candidate, run_id, parsed.report_lease_wait, stream);
        Err(("E_UNSUPPORTED_HOST", "This graph operation requires macOS."))
    }
}

fn graph_restore_selection_rpc(shared: &Shared, args: &Value) -> Result<Value, Refusal> {
    let parsed: GraphLeaseReadArgs = serde_json::from_value(args.clone()).map_err(|_| {
        (
            "E_BAD_REQUEST",
            "graph.restore_selection requires run_id with optional report_lease_wait flag.",
        )
    })?;
    let run_id = validate_run_id_str(&parsed.run_id)?;
    let candidate = require_candidate(shared)?;
    #[cfg(target_os = "macos")]
    {
        encode_lease_read(parsed.report_lease_wait, || {
            crate::provider::graph::foreground::restore_selection(candidate, run_id)
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (candidate, run_id, parsed.report_lease_wait);
        Err(("E_UNSUPPORTED_HOST", "This graph operation requires macOS."))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphSourceCompatibilityArgs {
    run_id: String,
    expect_plan: String,
    project: String,
    file: String,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    profiles: Vec<String>,
    normalized_file: String,
    expect_original: String,
    expect_namespace: String,
    #[serde(default)]
    report_lease_wait: bool,
}

fn graph_source_compatibility_rpc(shared: &Shared, args: &Value) -> Result<Value, Refusal> {
    let parsed: GraphSourceCompatibilityArgs =
        serde_json::from_value(args.clone()).map_err(|_| {
            (
                "E_BAD_REQUEST",
                "graph.source_compatibility requires reviewed normalized project arguments, expect_plan, and run_id.",
            )
        })?;
    let run_id = validate_run_id_str(&parsed.run_id)?;
    if !is_sha256_hex(&parsed.expect_plan)
        || !is_sha256_hex(&parsed.expect_original)
        || !is_sha256_hex(&parsed.expect_namespace)
    {
        return Err((
            "E_BAD_REQUEST",
            "graph.source_compatibility requires 64-character hexadecimal digest arguments.",
        ));
    }
    let project = validate_path_arg(&parsed.project, true)?;
    let compose_file = validate_path_arg(&parsed.file, false)?;
    let normalized_file = validate_path_arg(&parsed.normalized_file, true)?;
    if parsed.profiles.len() > 64 {
        return Err((
            "E_BAD_REQUEST",
            "graph.source_compatibility profiles exceed input bounds.",
        ));
    }
    let candidate = require_candidate(shared)?;
    if let Some(branch) = parsed.branch.as_deref()
        && let Err(error) = crate::validate_branch(branch)
    {
        return encode_result::<()>(Err(error));
    }
    let bytes = match load_normalized_file(normalized_file) {
        Ok(bytes) => bytes,
        Err(error) => return encode_result::<()>(Err(error)),
    };
    let report = match crate::project::plan_normalized(
        candidate,
        crate::project::NormalizedComposeOptions {
            branch: parsed.branch.as_deref(),
            project,
            compose_file,
            profiles: &parsed.profiles,
            expected_namespace: &parsed.expect_namespace,
            expected_compose_sha256: &parsed.expect_original,
            compose_bytes: &bytes,
        },
    ) {
        Ok(report) => report,
        Err(error) => return encode_result::<()>(Err(error)),
    };
    if report.plan_id != parsed.expect_plan {
        return encode_result::<()>(Err(CandidateError::new(
            "stale_plan",
            "Normalized graph requires its current reviewed plan ID.",
        )));
    }
    encode_lease_read(parsed.report_lease_wait, || {
        crate::provider::graph::source_compatibility(
            candidate,
            run_id,
            &report.plan_id,
            &report.plan,
            &crate::provider::graph::NormalizedInputIdentity {
                namespace: report.plan.namespace.clone(),
                original_compose_sha256: parsed.expect_original.clone(),
                normalized_compose_sha256: report.plan.compose_sha256.clone(),
            },
        )
    })
}

pub(super) fn response_frame_limit(op: &str) -> usize {
    let name = op.split_once('@').map_or(op, |(name, _)| name);
    if matches!(name, "graph.exec" | "graph.exec_private") {
        frame::EXEC_RESPONSE_FRAME_LIMIT
    } else {
        CONTROL_FRAME_LIMIT
    }
}

fn is_valid_service_name(service: &str) -> bool {
    !service.is_empty()
        && service.len() <= 128
        && service
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeProbeArgs {
    #[serde(default)]
    profile: Option<String>,
}

fn runtime_probe_rpc(shared: &Shared, args: &Value) -> Result<Value, Refusal> {
    let parsed = if args.is_null() {
        RuntimeProbeArgs { profile: None }
    } else {
        serde_json::from_value::<RuntimeProbeArgs>(args.clone()).map_err(|_| {
            (
                "E_BAD_REQUEST",
                "runtime.probe accepts only an optional profile argument.",
            )
        })?
    };
    let candidate = require_candidate(shared)?;
    match parsed.profile.as_deref() {
        None => encode_result(crate::provider::probe(candidate)),
        Some("research") => encode_result(
            crate::provider::probe_with_profile(candidate, crate::provider::Profile::Research)
                .map(crate::provider::admission::Report::from),
        ),
        Some("development") => encode_result(
            crate::provider::probe_with_profile(candidate, crate::provider::Profile::Development)
                .map(crate::provider::admission::Report::from),
        ),
        Some(_) => Err((
            "E_BAD_REQUEST",
            "runtime.probe profile must be research or development.",
        )),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphServiceArgs {
    run_id: String,
    service: String,
}

fn graph_run_selection_rpc(shared: &Shared, args: &Value) -> Result<Value, Refusal> {
    let parsed: GraphServiceArgs = serde_json::from_value(args.clone()).map_err(|_| {
        (
            "E_BAD_REQUEST",
            "graph.run_selection requires run_id and service.",
        )
    })?;
    let run_id = validate_run_id_str(&parsed.run_id)?;
    if !is_valid_service_name(&parsed.service) {
        return Err((
            "E_BAD_REQUEST",
            "graph.run_selection requires a valid service name.",
        ));
    }
    let candidate = require_candidate(shared)?;
    #[cfg(target_os = "macos")]
    {
        encode_result(crate::provider::graph::foreground::jobs::selection(
            candidate,
            run_id,
            &parsed.service,
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (candidate, run_id, &parsed.service);
        Err(("E_UNSUPPORTED_HOST", "This graph operation requires macOS."))
    }
}

#[derive(Deserialize)]
struct TypedArgsEnvelope<T> {
    args: T,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphLogsArgs {
    run_id: String,
    service: String,
    tail: u16,
}

/// Finite tails keep the same bounded, ownership-checked read as the command
/// line. The caller receives both streams and ordered lines within the control
/// frame. No output or selection is retained on the session.
fn graph_logs_rpc(shared: &Shared, raw_body: &[u8], args: &Value) -> Result<Value, Refusal> {
    const BAD_ARGS: Refusal = (
        "E_BAD_REQUEST",
        "graph.logs requires run_id, service and tail (1 to 1000).",
    );
    if !args.is_object() {
        return Err(BAD_ARGS);
    }
    // Decode the original bytes so duplicate selectors cannot collapse to one.
    let parsed = serde_json::from_slice::<TypedArgsEnvelope<GraphLogsArgs>>(raw_body)
        .map_err(|_| BAD_ARGS)?
        .args;
    let run_id = validate_run_id_str(&parsed.run_id)?;
    if !is_valid_service_name(&parsed.service) || !(1..=1000).contains(&parsed.tail) {
        return Err(BAD_ARGS);
    }
    encode_result(crate::provider::graph::current_service_logs(
        require_candidate(shared)?,
        run_id,
        &parsed.service,
        parsed.tail,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphExecArgs {
    run_id: String,
    service: String,
    expect_plan: String,
    expect_container: String,
    expect_generation: String,
    argv: Vec<String>,
    #[serde(default)]
    workdir: Option<String>,
    #[serde(default)]
    timeout_seconds: Option<u64>,
    #[serde(default)]
    report_lease_wait: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphExecPrivateInput {
    environment_stdin_base64: String,
}

impl Drop for GraphExecPrivateInput {
    fn drop(&mut self) {
        self.environment_stdin_base64.zeroize();
    }
}

#[derive(Deserialize)]
struct GraphExecPrivateEnvelope {
    args: GraphExecArgs,
    private: GraphExecPrivateInput,
}

fn validate_graph_exec_args(parsed: &GraphExecArgs) -> Result<(&str, u64), Refusal> {
    let run_id = validate_run_id_str(&parsed.run_id)?;
    if !is_valid_service_name(&parsed.service) {
        return Err(("E_BAD_REQUEST", "graph.exec requires a valid service name."));
    }
    if !is_sha256_hex(&parsed.expect_plan)
        || !is_sha256_hex(&parsed.expect_container)
        || !is_sha256_hex(&parsed.expect_generation)
    {
        return Err((
            "E_BAD_REQUEST",
            "graph.exec requires 64-character hexadecimal expect_plan, expect_container, and expect_generation.",
        ));
    }
    if parsed.argv.is_empty()
        || parsed.argv.len() > 256
        || parsed.argv[0].is_empty()
        || parsed
            .argv
            .iter()
            .any(|value| value.contains('\0') || value.len() > 16 * 1024)
        || parsed.argv.iter().map(String::len).sum::<usize>() > 65536
    {
        return Err((
            "E_BAD_REQUEST",
            "graph.exec argv is empty or out of bounds.",
        ));
    }
    let seconds = parsed.timeout_seconds.unwrap_or(30);
    if !(1..=120).contains(&seconds) {
        return Err((
            "E_BAD_REQUEST",
            "graph.exec timeout_seconds must be between 1 and 120.",
        ));
    }
    if parsed.workdir.as_deref().is_some_and(|path| {
        !path.starts_with('/') || path.len() > RPC_PATH_LIMIT || path.contains('\0')
    }) {
        return Err((
            "E_BAD_REQUEST",
            "graph.exec workdir must be an absolute path within bounds.",
        ));
    }
    Ok((run_id, seconds))
}

fn graph_exec_rpc(
    shared: &Shared,
    raw_body: &[u8],
    args: &Value,
    stream: &UnixStream,
) -> Result<Value, Refusal> {
    if !args.is_object() {
        return Err((
            "E_BAD_REQUEST",
            "graph.exec requires run_id, service, expect_plan, expect_container, expect_generation, and argv.",
        ));
    }
    // Deserialize `args` directly from the original wire bytes so duplicate keys
    // inside the args object (such as repeated pins or argv) are rejected before
    // any serde_json::Value map normalization could collapse them.
    let parsed: GraphExecArgs = serde_json::from_slice::<TypedArgsEnvelope<GraphExecArgs>>(raw_body)
        .map(|envelope| envelope.args)
        .map_err(|_| {
            (
                "E_BAD_REQUEST",
                "graph.exec requires run_id, service, expect_plan, expect_container, expect_generation, and argv.",
            )
        })?;
    let (run_id, seconds) = validate_graph_exec_args(&parsed)?;
    let candidate = require_candidate(shared)?;
    let client_live = || {
        if peer_disconnected(stream) {
            Err(CandidateError::new(
                "service_client_disconnected",
                "Service client disconnected before graph.exec began.",
            ))
        } else {
            Ok(())
        }
    };
    encode_lease_read(parsed.report_lease_wait, || {
        crate::provider::graph::service_exec_pinned_checked(
            candidate,
            crate::provider::graph::PinnedServiceExecOptions {
                run: run_id,
                service: &parsed.service,
                expected_plan: &parsed.expect_plan,
                expected_container: &parsed.expect_container,
                expected_generation: &parsed.expect_generation,
                argv: &parsed.argv,
                workdir: parsed.workdir.as_deref(),
                timeout: Duration::from_secs(seconds),
            },
            &client_live,
        )
    })
}

fn graph_exec_private_rpc(
    shared: &Shared,
    raw_body: &[u8],
    args: &Value,
    stream: &UnixStream,
) -> Result<Value, Refusal> {
    let received_at = Instant::now();
    if !args.is_object() {
        return Err((
            "E_BAD_REQUEST",
            "graph.exec_private requires run_id, service, expect_plan, expect_container, expect_generation, argv, and private input.",
        ));
    }
    let envelope: GraphExecPrivateEnvelope = serde_json::from_slice(raw_body).map_err(|_| {
        (
            "E_BAD_REQUEST",
            "graph.exec_private requires valid args and private.environment_stdin_base64.",
        )
    })?;
    let (run_id, seconds) = validate_graph_exec_args(&envelope.args)?;
    let mut decoded = Zeroizing::new(Vec::with_capacity(
        (envelope.private.environment_stdin_base64.len() / 4)
            .saturating_mul(3)
            .saturating_add(3),
    ));
    if base64::engine::general_purpose::STANDARD
        .decode_vec(
            envelope.private.environment_stdin_base64.as_bytes(),
            &mut decoded,
        )
        .is_err()
    {
        return Err((
            "E_BAD_REQUEST",
            "graph.exec_private requires valid base64 private environment input.",
        ));
    }
    let candidate = require_candidate(shared)?;
    let managed = match crate::provider::managed_environment::receive_service_exec_bytes(
        &decoded,
        &envelope.args.expect_plan,
        run_id,
        received_at,
    ) {
        Ok(managed) => managed,
        Err(error) => return encode_result::<()>(Err(error)),
    };
    drop(decoded);
    let client_live = || {
        if peer_disconnected(stream) {
            Err(CandidateError::new(
                "service_client_disconnected",
                "Service client disconnected before graph.exec began.",
            ))
        } else {
            Ok(())
        }
    };
    encode_lease_read(envelope.args.report_lease_wait, || {
        crate::provider::graph::service_exec_pinned_with_environment_checked(
            candidate,
            crate::provider::graph::PinnedServiceExecOptions {
                run: run_id,
                service: &envelope.args.service,
                expected_plan: &envelope.args.expect_plan,
                expected_container: &envelope.args.expect_container,
                expected_generation: &envelope.args.expect_generation,
                argv: &envelope.args.argv,
                workdir: envelope.args.workdir.as_deref(),
                timeout: Duration::from_secs(seconds),
            },
            &managed,
            &client_live,
        )
    })
}

fn encode_result<T: serde::Serialize>(result: Result<T, CandidateError>) -> Result<Value, Refusal> {
    match result {
        Ok(value) => serde_json::to_value(value)
            .map(|value| json!({"ok": true, "value": value}))
            .map_err(|_| ("E_INTERNAL", "Could not encode response.")),
        Err(error) => serde_json::to_value(error)
            .map(|error| json!({"ok": false, "error": error}))
            .map_err(|_| ("E_INTERNAL", "Could not encode error.")),
    }
}

fn reply(stream: &mut UnixStream, id: &Value, result: Result<Value, Refusal>) -> Result<(), ()> {
    reply_with_timings(stream, id, result, None, CONTROL_FRAME_LIMIT)
}

fn reply_with_timings(
    stream: &mut UnixStream,
    id: &Value,
    result: Result<Value, Refusal>,
    timings: Option<&[String]>,
    limit: usize,
) -> Result<(), ()> {
    let bytes = match result {
        Ok(result) => {
            if let Some(lines) = timings
                && let Ok(with_timings) = serde_json::to_vec(
                    &json!({"id": id, "ok": true, "result": result, "timings": lines}),
                )
                && with_timings.len() <= limit
            {
                with_timings
            } else {
                serde_json::to_vec(&json!({"id": id, "ok": true, "result": result}))
                    .map_err(|_| ())?
            }
        }
        Err(refused) => {
            if let Some(lines) = timings
                && let Ok(with_timings) = serde_json::to_vec(&json!({
                    "id": id,
                    "ok": false,
                    "error": {"code": refused.0, "message": refused.1, "admitted": false},
                    "timings": lines,
                }))
                && with_timings.len() <= limit
            {
                with_timings
            } else {
                refusal(id, refused)
            }
        }
    };
    frame::write(stream, &bytes, limit).map_err(|_| ())
}

/// A refusal reply. Nothing in this slice has effects, so none is ever admitted.
fn refusal(id: &Value, (code, message): Refusal) -> Vec<u8> {
    let value = json!({
        "id": id, "ok": false,
        "error": {"code": code, "message": message, "admitted": false},
    });
    serde_json::to_vec(&value).unwrap_or_default()
}

#[cfg(test)]
mod tests;
