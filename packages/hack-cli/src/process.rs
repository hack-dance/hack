//! Bounded, independently drained stdout and stderr for owned command groups.
//! Output is read nonblocking on the UI thread, including after view teardown.
//! No background reader can occupy the tty or outlive the selected executable.
pub(crate) mod check;
pub(crate) mod http;
mod inherited;
pub(crate) mod unix;
pub use inherited::Inherited;
use signal_hook::{
    consts::signal::{SIGHUP, SIGINT, SIGQUIT, SIGTERM},
    flag,
};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::{
        io::{AsRawFd, OwnedFd},
        process::CommandExt,
    },
    process::{Child, Command, ExitCode, ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) fn session(command: &mut Command) {
    // SAFETY: setsid is async-signal-safe and uses no shared memory.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
}

pub(crate) fn terminate(child: &Child) {
    // WNOWAIT keeps the direct child's pid pinned until we reap it.
    if matches!(exit_ready(child), Ok(false)) {
        // SAFETY: no wait or pid reuse can occur while we own this child.
        unsafe {
            libc::kill(child.id() as i32, libc::SIGTERM);
        }
    }
}

/// A fresh correlation ID for one process request or activity lock.
pub fn uuid() -> io::Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("request identity"))?;
    bytes[6] = bytes[6] & 15 | 64;
    bytes[8] = bytes[8] & 63 | 128;
    let hex = format!("{:032x}", u128::from_be_bytes(bytes));
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

pub const KEY_MATERIAL: &[&str] = &[
    "HACK_ENV_SECRET_KEY",
    "HACK_SECRETS_FILE_KEY",
    "HACK_GATEWAY_TOKEN",
    "HACK_GATEWAY_STATIC_TOKEN",
    "HACK_TAILSCALE_AUTH_KEY",
];

/// Only a deliberate Hack re-exec may carry the login identity.
pub(crate) fn login_context(cmd: &mut Command) {
    use std::env;
    cmd.env_remove("HACK_DAEMON_LOGIN_SERVICE");
    if env::var("HACK_AUTOSTART_LOGIN").as_deref() != Ok("1") {
        cmd.env_remove("HACK_AUTOSTART_LOGIN")
            .env_remove("HACK_AUTOSTART_PROJECT_ID");
    } else {
        if env::var_os("HACK_AUTOSTART_PROJECT_ID").is_some_and(|id| id.is_empty()) {
            cmd.env_remove("HACK_AUTOSTART_PROJECT_ID");
        }
        restrict_login_git(cmd);
    }
}

/// During login, prevent ambient Git configuration from enabling hooks or
/// a filesystem monitor. The runner receives no login identity.
pub(crate) fn restrict_login_git(cmd: &mut Command) {
    use std::env;
    for (key, _) in env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_CONFIG_") {
            cmd.env_remove(key);
        }
    }
    cmd.envs([
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_COUNT", "2"),
        ("GIT_CONFIG_KEY_0", "core.fsmonitor"),
        ("GIT_CONFIG_VALUE_0", "false"),
        ("GIT_CONFIG_KEY_1", "core.hooksPath"),
        ("GIT_CONFIG_VALUE_1", "/dev/null"),
    ]);
}

/// A file on PATH can still fail to start. Name that error as the
/// reference client does. None is a failure after the program started.
pub(crate) fn spawn_failure(error: &io::Error, program: &str) -> Option<String> {
    let reason = match error.raw_os_error()? {
        libc::ENOENT => "ENOENT: no such file or directory",
        libc::EACCES => "EACCES: permission denied",
        libc::ENOEXEC => "ENOEXEC: unknown error",
        _ => return None,
    };
    Some(format!("{reason}, posix_spawn '{program}'"))
}

pub fn tool(name: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(name);
    for key in KEY_MATERIAL {
        cmd.env_remove(key);
    }
    for key in [
        "HACK_AUTOSTART_LOGIN",
        "HACK_AUTOSTART_PROJECT_ID",
        "HACK_DAEMON_LOGIN_SERVICE",
        "HACK_CANDIDATE_DEFAULT",
        "HACK_CANDIDATE_CLI_HOME",
        "HACK_CANDIDATE_NATIVE_HOME",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

// Register before touching the terminal. This is a process entry point. The
// registry removes individual callbacks, not the OS signal disposition.
#[derive(Default)]
pub struct QuitSignals {
    pub status: Arc<AtomicUsize>,
    ids: Vec<signal_hook::SigId>,
}

impl QuitSignals {
    pub fn listen() -> io::Result<Self> {
        let mut signals = Self::default();
        for signal in [SIGINT, SIGTERM, SIGHUP, SIGQUIT] {
            signals.ids.push(flag::register_usize(
                signal,
                signals.status.clone(),
                signal as usize,
            )?);
        }
        Ok(signals)
    }
}

impl Drop for QuitSignals {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

pub fn interrupted_exit(signal: &AtomicUsize) -> Option<ExitCode> {
    let seen = signal.load(Ordering::Relaxed);
    (seen != 0).then(|| ExitCode::from(128 + seen as u8))
}

/// Only for observations. No worker may dispatch a mutation, own a TTY
/// or write output. The CLI can then exit on a signal or deadline even
/// while the provider is still checking a slow host resource.
pub fn bounded_read<T: Send + 'static>(
    signal: &AtomicUsize,
    limit: Duration,
    read: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    if interrupted_exit(signal).is_some() {
        return None;
    }
    let (send, receive) = mpsc::sync_channel(1);
    let deadline = Instant::now() + limit;
    thread::Builder::new()
        .name("native-read".into())
        .spawn(move || {
            let _ = send.send(read());
        })
        .ok()?;
    loop {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        if interrupted_exit(signal).is_some() {
            return None;
        }
        match receive.recv_timeout(remaining.min(Duration::from_millis(40))) {
            Ok(value) if Instant::now() < deadline && interrupted_exit(signal).is_none() => {
                return Some(value);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            _ => return None,
        }
    }
}

/// Keep the group leader unreaped until its streams reach EOF or the
/// owner cancels the group. Otherwise an inherited pipe can outlive the
/// leader and the numeric process group cannot safely be signalled.
pub fn exit_ready(child: &Child) -> io::Result<bool> {
    Ok(pending_exit(child)?.is_some())
}

/// Inspect the outcome without giving up the PID. A helper that closed
/// its channel and then failed must still be pinned during group cleanup.
#[derive(Debug, PartialEq, Eq)]
pub enum PendingExit {
    Success,
    Failure,
}

pub fn pending_exit(child: &Child) -> io::Result<Option<PendingExit>> {
    loop {
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: the buffer is writable and initialized. WNOWAIT leaves
        // the direct child's exit status for Child::wait.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id() as libc::id_t,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == 0 {
            // SAFETY: successful waitid above, with a zero-filled buffer
            // for kernels that leave it untouched when no exit is ready.
            let info = unsafe { info.assume_init() };
            // Darwin can return CLD_STOPPED with WEXITED | WNOWAIT. A
            // populated PID alone would let a paused job give up its
            // terminal and leader before the program has actually exited.
            #[cfg(target_os = "macos")]
            let pid = info.si_pid;
            #[cfg(not(target_os = "macos"))]
            // SAFETY: waitid initialized this siginfo for the child above.
            let pid = unsafe { info.si_pid() };
            if pid != child.id() as i32 {
                return Ok(None);
            }
            return Ok(match info.si_code {
                // SAFETY: CLD_EXITED identifies the waitid status field.
                libc::CLD_EXITED if unsafe { info.si_status() } == 0 => Some(PendingExit::Success),
                libc::CLD_EXITED | libc::CLD_KILLED | libc::CLD_DUMPED => {
                    Some(PendingExit::Failure)
                }
                _ => None,
            });
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

const DRAIN_AFTER_EXIT: Duration = Duration::from_secs(5);
const STATUS_LIMIT: usize = 4 * 1024 * 1024;
const LINE_LIMIT: usize = 128 * 1024;
const BURST: usize = 128 * 1024;
const READ_GRACE: Duration = Duration::from_millis(300);

/// Once started, actions must be allowed to finish even if the view closes.
/// Reads belong only to the view and can be canceled on its behalf.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Kind {
    Status,
    /// A short-lived client with two finite, byte-preserving pipes.
    Capture,
    Follow,
    /// A piped reader whose client otherwise tries to claim the caller's tty.
    RetainedFollow,
    Attached,
    Action,
    Install,
}

struct Pipe {
    file: Option<File>,
    pending: Vec<u8>,
    document_limit: usize,
    overflow: bool,
}

fn nonblocking(fd: &impl AsRawFd) -> io::Result<()> {
    let raw = fd.as_raw_fd();
    // SAFETY: The caller owns this end of a fresh pipe. The other end
    // has a distinct open file description and keeps its blocking mode.
    let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl Pipe {
    fn new(fd: impl Into<OwnedFd>) -> io::Result<Self> {
        let file = File::from(fd.into());
        nonblocking(&file)?;
        Ok(Self {
            file: Some(file),
            pending: Vec::new(),
            document_limit: STATUS_LIMIT,
            overflow: false,
        })
    }
    /// Deliver each chunk directly, then exactly one EOF. A temporarily
    /// empty descriptor must not flush the caller's line buffer.
    fn chunks(
        &mut self,
        mut consume: impl FnMut(&mut Self, Option<&[u8]>) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut chunk = [0u8; 8192];
        let mut left = BURST;
        while left > 0 {
            let Some(file) = self.file.as_mut() else {
                break;
            };
            match file.read(&mut chunk) {
                Ok(0) => {
                    self.file = None;
                    return consume(self, None);
                }
                Ok(n) => {
                    left = left.saturating_sub(n);
                    consume(self, Some(&chunk[..n]))?;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => {
                    self.file = None;
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    fn pump(&mut self, document: bool, mut consume: impl FnMut(&[u8])) -> io::Result<()> {
        let limit = if document {
            self.document_limit
        } else {
            LINE_LIMIT
        };
        self.chunks(|pipe, bytes| {
            let Some(bytes) = bytes else {
                if !document && !pipe.pending.is_empty() {
                    pipe.finish(&mut consume);
                }
                return Ok(());
            };
            for part in bytes.split_inclusive(|b| !document && *b == b'\n') {
                if !pipe.overflow && pipe.pending.len() + part.len() <= limit {
                    pipe.pending.extend_from_slice(part);
                } else {
                    pipe.overflow = true;
                }
                if !document && part.ends_with(b"\n") {
                    pipe.finish(&mut consume);
                }
            }
            Ok(())
        })
    }
    fn finish(&mut self, consume: &mut impl FnMut(&[u8])) {
        if self.overflow {
            consume(b"[oversized line omitted]");
        } else {
            consume(self.pending.strip_suffix(b"\n").unwrap_or(&self.pending));
        }
        self.pending.clear();
        self.overflow = false;
    }
}

pub struct Task {
    _terminal: Option<crate::terminal::Restore>,
    kind: Kind,
    child: Child,
    sample: Option<crate::cpu::Sample>,
    stdout: Pipe,
    stderr: Pipe,
    started: Instant,
    observed_exit: Option<Instant>,
    exited: Option<ExitStatus>,
    failure: bool,
    sweep: bool,
    read_grace: Duration,
}

impl Task {
    pub fn start(cmd: &mut Command, kind: Kind) -> io::Result<Self> {
        Self::with_input(
            cmd,
            kind,
            if kind == Kind::Attached {
                Stdio::inherit()
            } else {
                Stdio::null()
            },
        )
    }

    pub(crate) fn with_input(cmd: &mut Command, kind: Kind, input: Stdio) -> io::Result<Self> {
        // Prepare both pipes first. Failure to set nonblocking must never leave
        // a partly-started mutation behind or let a child inherit a reader.
        let (out_reader, out_writer) = io::pipe()?;
        let (err_reader, err_writer) = io::pipe()?;
        let stdout = Pipe::new(out_reader)?;
        let stderr = Pipe::new(err_reader)?;
        let terminal = if kind == Kind::Attached {
            crate::terminal::Restore::stdin()?
        } else {
            None
        };
        // Attached commands start a new session inside Program::into_session.
        match kind {
            Kind::Attached => {}
            Kind::RetainedFollow => session(cmd),
            _ => {
                cmd.process_group(0);
            }
        }
        let child = cmd
            .stdin(input)
            .stdout(out_writer)
            .stderr(err_writer)
            .spawn()?;
        // Command retains piped handles until dropped or replaced. EOF belongs
        // to the producer, never to the lifetime of the argument builder.
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Ok(Self {
            _terminal: terminal,
            kind,
            child,
            sample: crate::cpu::Sample::begin(cmd),
            stdout,
            stderr,
            started: Instant::now(),
            observed_exit: None,
            exited: None,
            failure: false,
            sweep: false,
            read_grace: READ_GRACE,
        })
    }

    pub fn document(&self) -> Option<&[u8]> {
        self.exited.filter(|status| status.success())?;
        self.completed_output()
    }

    /// Exit and EOF are both required, but a batch inspection can return
    /// records for the IDs it found alongside a non-zero exit for missing IDs.
    pub fn completed_output(&self) -> Option<&[u8]> {
        (matches!(self.kind, Kind::Status | Kind::Install)
            && self.exited.is_some()
            && !self.failure
            && !self.stdout.overflow
            && self.stdout.file.is_none())
        .then_some(&self.stdout.pending)
    }

    /// Capture a bounded document, accounting for cancellation, deadlines and
    /// inherited writers. Only use for an idempotent inspection.
    pub fn inspect(
        command: &mut Command,
        signal: &AtomicUsize,
        limit: Duration,
    ) -> Option<Vec<u8>> {
        if signal.load(Ordering::Relaxed) != 0 {
            return None;
        }
        Self::start(command, Kind::Status)
            .ok()?
            .inspection(signal, limit)
            .ok()
    }

    /// A bundle handshake distinguishes failure to start the tool from
    /// malformed output, a timeout or an incompatible protocol.
    pub fn inspection(mut self, signal: &AtomicUsize, limit: Duration) -> io::Result<Vec<u8>> {
        loop {
            if signal.load(Ordering::Relaxed) != 0 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if self.elapsed() >= limit {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match self.poll(|_, _| {})? {
                Some(false) => return Err(io::ErrorKind::InvalidData.into()),
                Some(true) => {
                    self.document().ok_or(io::ErrorKind::InvalidData)?;
                    return Ok(std::mem::take(&mut self.stdout.pending));
                }
                None => thread::sleep(Duration::from_millis(2)),
            }
        }
    }

    /// Docker identity reads share a single output budget across a phase.
    /// Keep the smaller generic status cap for other callers.
    pub(crate) fn docker_observation(
        command: &mut Command,
        signal: &AtomicUsize,
        limit: Duration,
        remaining: usize,
    ) -> io::Result<Vec<u8>> {
        if signal.load(Ordering::Acquire) != 0 || limit.is_zero() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut task = Self::start(command, Kind::Capture)?;
        task.stdout.document_limit = remaining.min(8 * 1024 * 1024);
        task.stderr.document_limit = 16 * 1024;
        let result = task.wait_capture(signal, limit)?;
        if !result.status.success() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(result.stdout)
    }

    /// Wait for the client and both EOFs. Cancelling a client does not
    /// establish whether a request was applied by its server.
    pub fn capture(
        command: &mut Command,
        input: &[u8],
        signal: &AtomicUsize,
        limit: Duration,
    ) -> io::Result<std::process::Output> {
        Self::capture_bounded(command, input, signal, limit, STATUS_LIMIT, STATUS_LIMIT)
    }

    /// Reject a truncated reply even when the command exited successfully.
    /// Enforce each byte budget during the read, including hidden stderr.
    pub fn capture_bounded(
        command: &mut Command,
        input: &[u8],
        signal: &AtomicUsize,
        limit: Duration,
        stdout_limit: usize,
        stderr_limit: usize,
    ) -> io::Result<std::process::Output> {
        if signal.load(Ordering::Relaxed) != 0 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let (stdin, writer) = if input.is_empty() {
            (Stdio::null(), None)
        } else {
            let (reader, writer) = io::pipe()?;
            nonblocking(&writer)?;
            (reader.into(), Some(writer))
        };
        let mut client = Self::with_input(command, Kind::Capture, stdin)?;
        client.stdout.document_limit = stdout_limit.min(STATUS_LIMIT);
        client.stderr.document_limit = stderr_limit.min(STATUS_LIMIT);
        client.drain_capture(signal, limit, input, writer)
    }

    /// A lifecycle action commits its mutation receipt as soon as start
    /// returns. Keep that boundary separate from the fallible wait.
    pub(crate) fn wait_stdout(
        mut self,
        signal: &AtomicUsize,
        limit: Duration,
        bytes: usize,
    ) -> io::Result<std::process::Output> {
        self.stdout.document_limit = bytes.min(STATUS_LIMIT);
        self.wait_capture(signal, limit)
    }
    pub fn wait_capture(
        self,
        signal: &AtomicUsize,
        limit: Duration,
    ) -> io::Result<std::process::Output> {
        if self.kind != Kind::Capture {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.drain_capture(signal, limit, &[], None)
    }

    fn drain_capture(
        mut self,
        signal: &AtomicUsize,
        limit: Duration,
        mut input: &[u8],
        mut writer: Option<io::PipeWriter>,
    ) -> io::Result<std::process::Output> {
        loop {
            if signal.load(Ordering::Relaxed) != 0 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if self.elapsed() >= limit {
                return Err(io::ErrorKind::TimedOut.into());
            }
            // Drain both response pipes even when the server is slow to
            // accept stdin. Never retry a write on another connection.
            if let Some(pipe) = writer.as_mut() {
                match pipe.write(input) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => input = &input[n..],
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    Err(_) => return Err(io::Error::other("client closed its input")),
                }
                if input.is_empty() {
                    writer = None;
                }
            }
            let done = self.poll(|_, _| {})?.is_some();
            if self.stdout.overflow || self.stderr.overflow {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if done {
                if !input.is_empty() {
                    return Err(io::Error::other("incomplete client request"));
                }
                if self.failure {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                return Ok(std::process::Output {
                    status: self.exited.ok_or(io::ErrorKind::InvalidData)?,
                    stdout: std::mem::take(&mut self.stdout.pending),
                    stderr: std::mem::take(&mut self.stderr.pending),
                });
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    pub(crate) fn id(&self) -> u32 {
        self.child.id()
    }
    pub(crate) fn finished(&self) -> io::Result<bool> {
        Ok(self.exited.is_some() || exit_ready(&self.child)?)
    }
    /// After cancellation the child pins its own group until the last
    /// sweep, including when descendants close both pipes before it exits.
    pub(crate) fn sweep_on_exit(&mut self) {
        self.sweep = true;
    }
    /// A tmux interrupt or hangup stops a persistent command with TERM. Its
    /// shell can exit immediately while the workers finish their handlers.
    /// Keep the leader unreaped and keep draining both pipes during that grace.
    pub(crate) fn terminate_group(&mut self, grace: Duration) {
        self.signal_owned_group(libc::SIGTERM);
        let until = Instant::now() + grace;
        while Instant::now() < until {
            for pipe in [&mut self.stdout, &mut self.stderr] {
                let _ = pipe.chunks(|_, _| Ok(()));
            }
            if self.finished().unwrap_or(false)
                && self.stdout.file.is_none()
                && self.stderr.file.is_none()
            {
                // A descendant can close its output before finishing cleanup.
                let stopped = crate::host::processes::Snapshot::read(None, &AtomicUsize::new(0))
                    .is_some_and(|ps| ps.group(self.id()).iter().all(|pid| *pid == self.id()));
                if stopped {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(30));
        }
        self.signal_owned_group(libc::SIGKILL);
    }
    pub(crate) fn stop_and_sweep(&mut self) {
        self.sweep = true;
        self.signal_owned_group(libc::SIGTERM)
    }
    /// Synchronous cancellation forwards one signal and gives the leader a
    /// single grace period. Drop must not inject an additional SIGTERM.
    pub(crate) fn cancel_and_sweep(&mut self, signal: i32) {
        self.sweep = true;
        self.cancel_read(signal)
    }

    pub fn exit_status(&self) -> Option<ExitStatus> {
        self.exited
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// An exit is not EOF. Drain both streams while live, then give a writer
    /// inherited by a descendant a bounded grace period after the actual exit.
    pub fn poll(&mut self, mut output: impl FnMut(bool, &[u8])) -> io::Result<Option<bool>> {
        if self
            .stdout
            .pump(
                matches!(self.kind, Kind::Status | Kind::Install | Kind::Capture),
                |s| output(false, s),
            )
            .is_err()
        {
            self.failure = true;
        }
        if self
            .stderr
            .pump(self.kind == Kind::Capture, |s| output(true, s))
            .is_err()
        {
            self.failure = true;
        }
        self.poll_exit()
    }

    /// Stream both sides of a transient reader without the dashboard's
    /// per-line elision. The consumer owns framing and output backpressure.
    /// Success requires the leader's exit and two real pipe EOFs.
    pub fn poll_stream(
        &mut self,
        consume: impl FnMut(bool, Option<&[u8]>) -> io::Result<()>,
    ) -> io::Result<Option<ExitStatus>> {
        let (exit, progress) = self.try_stream(consume)?;
        if exit.is_some() {
            return Ok(exit);
        }
        if !progress {
            let mut fds = [&self.stdout, &self.stderr].map(|pipe| libc::pollfd {
                fd: pipe.file.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: libc::POLLIN,
                revents: 0,
            });
            // SAFETY: both slots are initialized. The files live through
            // poll. Negative descriptors have already reached EOF.
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, 20) } < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
        Ok(None)
    }

    /// One bounded drain without sleeping. Callers multiplexing several
    /// readers can block on the primary command once per iteration.
    pub(crate) fn try_stream(
        &mut self,
        mut consume: impl FnMut(bool, Option<&[u8]>) -> io::Result<()>,
    ) -> io::Result<(Option<ExitStatus>, bool)> {
        debug_assert!(matches!(
            self.kind,
            Kind::Follow | Kind::RetainedFollow | Kind::Attached
        ));
        let mut progress = false;
        for (stderr, pipe) in [(false, &mut self.stdout), (true, &mut self.stderr)] {
            pipe.chunks(|_, bytes| {
                progress = true;
                consume(stderr, bytes)
            })?;
        }
        // Once exit has been observed a descendant cannot extend the
        // drain deadline by continuing to trickle data into either pipe.
        if self.poll_exit()?.is_some() {
            if self.failure {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            return Ok((self.exited, progress));
        }
        Ok((None, progress))
    }

    fn poll_exit(&mut self) -> io::Result<Option<bool>> {
        if self.exited.is_none() {
            let drained = self.stdout.file.is_none() && self.stderr.file.is_none();
            if self.sweep {
                if exit_ready(&self.child)? {
                    self.signal_owned_group(libc::SIGKILL);
                    self.sweep = false;
                } else if drained {
                    return Ok(None);
                }
            }
            if drained {
                self.exited = crate::cpu::reap(&mut self.child, self.sample.as_ref(), false)?;
            } else {
                if self.observed_exit.is_none() && exit_ready(&self.child)? {
                    self.observed_exit = Some(Instant::now());
                }
                if self
                    .observed_exit
                    .is_some_and(|at| at.elapsed() >= DRAIN_AFTER_EXIT)
                {
                    // The operation is over but another writer still holds the pipe.
                    // Only transient reads own the lifetime of their helpers.
                    self.failure = true;
                    if !matches!(self.kind, Kind::Action | Kind::Install) {
                        self.signal_owned_group(libc::SIGKILL);
                    }
                    self.exited = crate::cpu::reap(&mut self.child, self.sample.as_ref(), true)?;
                }
            }
        }
        Ok(self
            .exited
            .map(|status| status.success() && !self.failure && !self.stdout.overflow))
    }

    /// If a child tried to use the terminal between spawn and tcsetpgrp,
    /// resume that stop only. A running hook must not receive a stray
    /// SIGCONT, and an intentional SIGSTOP is never ours to undo.
    pub(crate) fn resume_terminal_stop(&self) -> io::Result<()> {
        if self.exited.is_some() {
            return Ok(());
        }
        loop {
            let mut event = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
            // SAFETY: this Task still owns this unreaped process. WNOWAIT
            // leaves all final status available to the regular exit path.
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    self.child.id() as libc::id_t,
                    event.as_mut_ptr(),
                    libc::WSTOPPED | libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
                )
            };
            if rc == 0 {
                let info = unsafe { event.assume_init() };
                if info.si_code == libc::CLD_STOPPED
                    && matches!(unsafe { info.si_status() }, libc::SIGTTIN | libc::SIGTTOU)
                {
                    self.signal_owned_group(libc::SIGCONT);
                }
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    /// The Docker client relays signals to its plugin. Signalling the group
    /// as well can turn a single interrupt into a forced shutdown.
    pub(crate) fn signal_leader(&self, signal: i32) {
        if let Ok(pid) = i32::try_from(self.child.id())
            && pid > 1
            && matches!(self.finished(), Ok(false))
        {
            // SAFETY: this Task is the sole waiter. Its unreaped child pins
            // this positive PID until we return to the wait loop.
            unsafe { libc::kill(pid, signal) };
        }
    }

    pub fn signal_owned_group(&self, signal: i32) {
        // SAFETY: process_group(0) created this exact child's group. The
        // unreaped child pins its PID. Never use a PID from a project or ps.
        if self.exited.is_none()
            && let Ok(pid) = i32::try_from(self.child.id())
            && pid > 1
            && exit_ready(&self.child).is_ok()
        {
            unsafe {
                libc::kill(-pid, signal);
            }
        }
    }

    /// A retained log reader owns a foreground client (two seconds
    /// to stop) and must still release its mutation lease afterwards.
    pub(crate) fn allow_lease_cleanup(&mut self) {
        self.read_grace = Duration::from_secs(3);
    }

    fn cancel_read(&mut self, signal: i32) {
        if self.exited.is_some() {
            return;
        }
        self.signal_owned_group(signal);
        let end = Instant::now() + self.read_grace;
        while Instant::now() < end {
            if self.poll(|_, _| {}).is_ok_and(|r| r.is_some()) || self.exited.is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.signal_owned_group(libc::SIGKILL);
        self.exited = crate::cpu::reap(&mut self.child, self.sample.as_ref(), true)
            .ok()
            .flatten();
    }

    fn drain_action(&mut self) {
        loop {
            match self.poll(|_, _| {}) {
                Ok(Some(_)) => break,
                Err(e) if e.kind() != io::ErrorKind::Interrupted => break,
                _ => thread::sleep(Duration::from_millis(5)),
            }
        }
    }
}
impl Drop for Task {
    fn drop(&mut self) {
        match self.kind {
            Kind::Action | Kind::Install => self.drain_action(),
            Kind::Status | Kind::Follow | Kind::RetainedFollow | Kind::Attached | Kind::Capture => {
                self.cancel_read(libc::SIGTERM)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn shell(script: &str, kind: Kind) -> Task {
        Task::start(Command::new("/bin/sh").args(["-c", script]), kind).unwrap()
    }
    #[test]
    fn a_stopped_process_is_not_an_exit_even_when_waitid_reports_its_pid() {
        let mut task = shell("kill -STOP $$; exit 23", Kind::Capture);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut event = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
            // SAFETY: observe this retained child, leaving its stop pending.
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    task.child.id() as libc::id_t,
                    event.as_mut_ptr(),
                    libc::WSTOPPED | libc::WNOWAIT | libc::WNOHANG,
                )
            };
            assert!(rc == 0 || io::Error::last_os_error().kind() == io::ErrorKind::Interrupted);
            // SAFETY: either zero-filled or populated by a successful waitid.
            if rc == 0 && unsafe { event.assume_init() }.si_code == libc::CLD_STOPPED {
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!exit_ready(&task.child).unwrap());
        task.signal_owned_group(libc::SIGCONT);
        while !exit_ready(&task.child).unwrap() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            pending_exit(&task.child).unwrap(),
            Some(PendingExit::Failure)
        );
        task.exited = Some(task.child.wait().unwrap());
        assert_eq!(task.exited.unwrap().code(), Some(23));
    }

    #[test]
    fn finite_input_makes_progress_while_both_response_pipes_are_full() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "head -c 262144 /dev/zero; head -c 262144 /dev/zero >&2; cat",
        ]);
        let input = vec![b'x'; 262144];
        let response = Task::capture(
            &mut cmd,
            &input,
            &AtomicUsize::new(0),
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(response.status.success());
        assert_eq!(response.stderr, vec![0; 262144]);
        assert_eq!(&response.stdout[..262144], &vec![0; 262144]);
        assert_eq!(&response.stdout[262144..], &input);
    }

    #[test]
    fn capture_enforces_independent_limits_including_before_eof() {
        let capture = |script| {
            Task::capture_bounded(
                Command::new("/bin/sh").args(["-c", script]),
                &[],
                &AtomicUsize::new(0),
                Duration::from_secs(3),
                4,
                2,
            )
        };
        let good = capture("printf 1234; printf ab >&2").unwrap();
        assert_eq!(good.stdout, b"1234");
        assert_eq!(good.stderr, b"ab");
        for script in [
            "printf 12345; exec sleep 10",
            "printf abc >&2; exec sleep 10",
        ] {
            assert_eq!(
                capture(script).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn an_action_drains_both_chatty_pipes_even_after_quit() {
        let mut child = shell(
            "head -c 4194304 /dev/zero >&2 && head -c 4194304 /dev/zero && printf '\\nlast\\n'",
            Kind::Action,
        );
        child.drain_action();
        assert!(child.exited.unwrap().success());
        assert!(child.stderr.file.is_none() && child.stdout.file.is_none());
        assert!(child.stderr.pending.is_empty() && child.stdout.pending.is_empty());
    }
    #[test]
    fn overflow_is_bounded_and_the_next_record_survives() {
        let mut child = shell(
            "head -c 1048576 /dev/zero; printf '\\nok\\npartial'",
            Kind::Follow,
        );
        let mut records = vec![];
        let end = Instant::now() + Duration::from_secs(8);
        while child
            .poll(|_, v| records.push(String::from_utf8_lossy(v).into_owned()))
            .unwrap()
            .is_none()
        {
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(records, ["[oversized line omitted]", "ok", "partial"]);
    }
    #[test]
    fn a_successful_action_with_an_inherited_writer_is_incomplete() {
        // Keep one pipe open ourselves. There is no unsupervised descendant
        // to reap, and a clean exit alone is insufficient for success.
        let mut task = shell("exit 0", Kind::Action);
        let (reader, writer) = io::pipe().unwrap();
        task.stderr = Pipe::new(reader).unwrap();
        let end = Instant::now() + Duration::from_secs(4);
        while task.observed_exit.is_none() || task.stdout.file.is_some() {
            assert!(task.poll(|_, _| {}).unwrap().is_none());
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(5));
        }
        assert!(task.exited.is_none());
        // Use the real wait if this monotonic clock just started.
        if let Some(expired) = Instant::now().checked_sub(DRAIN_AFTER_EXIT) {
            task.observed_exit = Some(expired);
        }
        task.drain_action();
        assert!(task.exit_status().unwrap().success());
        assert_eq!(task.poll(|_, _| {}).unwrap(), Some(false));
        assert!(task.stderr.file.is_some());
        drop(writer);
    }

    #[test]
    fn output_after_exit_cannot_restart_the_stream_drain_deadline() {
        let mut task = shell("exit 0", Kind::Follow);
        let (reader, mut writer) = io::pipe().unwrap();
        task.stderr = Pipe::new(reader).unwrap();
        let end = Instant::now() + Duration::from_secs(4);
        while task.observed_exit.is_none() || task.stdout.file.is_some() {
            assert!(task.poll_stream(|_, _| Ok(())).unwrap().is_none());
            assert!(Instant::now() < end);
        }
        if let Some(expired) = Instant::now().checked_sub(DRAIN_AFTER_EXIT) {
            task.observed_exit = Some(expired);
        } else {
            thread::sleep(DRAIN_AFTER_EXIT);
        }
        writer.write_all(b"late").unwrap();
        let mut seen = Vec::new();
        let err = task
            .poll_stream(|stderr, bytes| {
                assert!(stderr);
                seen.extend_from_slice(bytes.unwrap());
                Ok(())
            })
            .unwrap_err();
        assert_eq!(seen, b"late");
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert!(task.exit_status().unwrap().success());
    }

    #[test]
    fn persistent_shutdown_waits_for_a_term_handler_after_its_shell_exits() {
        use std::{fs, os::unix::fs::DirBuilderExt};
        let dir = std::env::temp_dir().join(uuid().unwrap());
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let mut task = Task::start(
            Command::new("/bin/sh").current_dir(&dir).args([
                "-c",
                r#"(
                    trap 'sleep 1; touch clean; exit 0' TERM
                    touch ready
                    while :;do sleep .1;done
                ) &
                wait"#,
            ]),
            Kind::Follow,
        )
        .unwrap();
        task.sweep_on_exit();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dir.join("ready").exists() {
            assert!(!task.finished().unwrap() && Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        task.terminate_group(Duration::from_secs(3));
        assert!(dir.join("clean").is_file());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_read_group_remains_owned_until_its_last_writer_closes() {
        let mut read = shell("sleep 15 & exit 0", Kind::Status);
        let end = Instant::now() + Duration::from_secs(4);
        while read.observed_exit.is_none() {
            assert!(read.poll(|_, _| {}).unwrap().is_none());
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(5));
        }
        assert!(read.exited.is_none());
        read.cancel_read(libc::SIGTERM);
        assert!(read.exited.is_some());
        // EOF on both descriptors proves the background writer actually left.
        while read.stdout.file.is_some() || read.stderr.file.is_some() {
            read.poll(|_, _| {}).unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn stalled_reader_does_not_hold_the_terminal_open() {
        let task = shell("exec sleep 30", Kind::Status);
        let began = Instant::now();
        drop(task);
        assert!(began.elapsed() < Duration::from_secs(3));
    }
}
