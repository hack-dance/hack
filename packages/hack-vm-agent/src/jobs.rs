use hack_vm_protocol::{Response, Signal, Stream};
use std::{
    collections::VecDeque,
    io::{self, PipeReader, PipeWriter, Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    process::{Child, Command},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

pub const CAP: usize = 65536;

/// Owned reference keeping a polled file descriptor open for the duration of `poll(2)`.
pub enum PollHandle {
    Reader(Arc<PipeReader>),
    Writer(Arc<PipeWriter>),
    Exit(Arc<OwnedFd>),
}

impl PollHandle {
    /// Returns true if this handle watches for child process exit rather than pipe I/O.
    pub fn is_exit(&self) -> bool {
        matches!(self, Self::Exit(_))
    }
}

/// Create a pollable CLOEXEC file descriptor that becomes readable (`POLLIN`) when `pid` exits.
///
/// On Linux this uses `pidfd_open(2)` (which sets `O_CLOEXEC` atomically). Returns `None` if
/// unavailable or if `pid` cannot be watched, in which case the supervisor falls back to a
/// bounded poll timeout for that job.
#[cfg(target_os = "linux")]
fn open_exit_fd(pid: u32) -> Option<OwnedFd> {
    use std::os::fd::{FromRawFd, RawFd};

    let pid = libc::pid_t::try_from(pid).ok()?;
    // SAFETY: `pidfd_open(2)` takes a PID and flags (`0`) and returns a fresh CLOEXEC fd or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0 as libc::c_uint) };
    if fd < 0 {
        return None;
    }
    // SAFETY: `fd` is a newly created valid pidfd owned exclusively by this `OwnedFd`.
    Some(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

/// Create a pollable CLOEXEC `kqueue(2)` descriptor watching `EVFILT_PROC | NOTE_EXIT` for `pid`.
///
/// On macOS, a `kqueue` descriptor is pollable via `poll(2)` and wakes immediately when the
/// child exits, avoiding periodic polling in both unit tests and local runs.
#[cfg(target_os = "macos")]
fn open_exit_fd(pid: u32) -> Option<OwnedFd> {
    use std::os::fd::FromRawFd;

    // SAFETY: `kqueue(2)` takes no pointers and returns a fresh descriptor or -1.
    let raw = unsafe { libc::kqueue() };
    if raw < 0 {
        return None;
    }
    // SAFETY: `raw` is a newly created valid kqueue descriptor owned exclusively here.
    let kq = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: `kq` is a valid open descriptor owned by this scope.
    unsafe {
        let _ = libc::fcntl(kq.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
    }
    let change = libc::kevent {
        ident: pid as usize,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: `kq` is valid and `change` points to one initialized `libc::kevent`.
    let rc = unsafe {
        libc::kevent(
            kq.as_raw_fd(),
            &change,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    };
    if rc < 0 {
        return None;
    }
    Some(kq)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn open_exit_fd(_pid: u32) -> Option<OwnedFd> {
    None
}

// Set only the agent end nonblocking. The child gets ordinary blocking pipes.
fn nonblocking(fd: &impl AsRawFd) -> io::Result<()> {
    let fd = fd.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[derive(Default)]
struct Output {
    reader: Option<Arc<PipeReader>>,
    data: VecDeque<u8>,
    first: u64,
    failed: bool,
}
impl Output {
    fn pipe(&mut self) -> io::Result<PipeWriter> {
        let (reader, writer) = io::pipe()?;
        nonblocking(&reader)?;
        self.reader = Some(Arc::new(reader));
        Ok(writer)
    }
    /// Drain up to 64 KiB of readable bytes from the nonblocking pipe.
    /// Returns `true` if the pipe reader transitioned to closed (EOF or error).
    fn drain(&mut self) -> bool {
        let Some(reader) = &self.reader else {
            return false;
        };
        let mut r: &PipeReader = reader.as_ref();
        let mut chunk = [0; 4096];
        // Bound work under the lock even if a child writes continuously.
        for _ in 0..16 {
            match r.read(&mut chunk) {
                Ok(0) => {
                    self.reader = None;
                    return true;
                }
                Ok(n) => {
                    let lost = (self.data.len() + n).saturating_sub(CAP);
                    self.data.drain(..lost);
                    self.first += lost as u64;
                    self.data.extend(&chunk[..n]);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return false,
                Err(_) => {
                    self.failed = true;
                    self.reader = None;
                    return true;
                }
            }
        }
        // A full burst may still have bytes pending. Close only on EOF/error.
        false
    }
    fn read(&self, offset: u64) -> Response {
        let start_offset = offset.max(self.first);
        let diff = start_offset - self.first;
        if diff > self.data.len() as u64 {
            return Response::Invalid {};
        }
        let index = diff as usize;
        let bytes: Vec<_> = self.data.range(index..).take(4096).copied().collect();
        Response::Output {
            start_offset,
            eof: self.reader.is_none() && index + bytes.len() == self.data.len(),
            truncated: self.first != 0 || self.failed,
            bytes,
        }
    }
}

pub struct Job {
    leader: Option<Child>,
    exit_fd: Option<Arc<OwnedFd>>,
    status: Response,
    input: Option<(Arc<PipeWriter>, Vec<u8>, usize)>,
    stdout: Output,
    stderr: Output,
}
impl Job {
    pub fn start(
        argv: Vec<String>,
        env: Vec<(String, String)>,
        cwd: String,
        input: Vec<u8>,
    ) -> Self {
        let mut job = Self {
            leader: None,
            exit_fd: None,
            status: Response::SpawnFailed {},
            input: None,
            stdout: Output::default(),
            stderr: Output::default(),
        };
        let spawn = || -> io::Result<_> {
            let (stdin, writer) = io::pipe()?;
            nonblocking(&writer)?;
            let stdout = job.stdout.pipe()?;
            let stderr = job.stderr.pipe()?;
            let exe = argv.first().ok_or(io::ErrorKind::InvalidInput)?;
            let child = Command::new(exe)
                .args(&argv[1..])
                .current_dir(cwd)
                .env_clear()
                .envs(env)
                .process_group(0)
                .stdin(stdin)
                .stdout(stdout)
                .stderr(stderr)
                .spawn()?;
            Ok((child, writer))
        };
        if let Ok((child, writer)) = spawn() {
            let exit_fd = open_exit_fd(child.id()).map(Arc::new);
            job.leader = Some(child);
            job.exit_fd = exit_fd;
            job.status = Response::Running {};
            if !input.is_empty() {
                job.input = Some((Arc::new(writer), input, 0));
                // Eagerly write small stdin payloads into the kernel pipe before returning from
                // Start so the child observes data + EOF immediately without waiting for a
                // supervisor poll wakeup cycle.
                job.refresh();
            }
        } else {
            job.stdout.reader = None;
            job.stderr.reader = None;
        }
        job
    }

    pub fn needs_refresh(&self) -> bool {
        !self.finished()
            || self.input.is_some()
            || self.stdout.reader.is_some()
            || self.stderr.reader.is_some()
    }

    /// Append owned poll handles and matching `pollfd` entries for this job's active pipe FDs
    /// and exit watcher FD.
    ///
    /// Returns `true` if this job is still running without a pollable exit watcher FD and
    /// therefore requires a bounded fallback timeout in `poll(2)`.
    pub fn collect_poll_targets(
        &self,
        handles: &mut Vec<PollHandle>,
        pfds: &mut Vec<libc::pollfd>,
    ) -> bool {
        if let Some((writer, _, _)) = &self.input {
            let fd = writer.as_raw_fd();
            handles.push(PollHandle::Writer(writer.clone()));
            pfds.push(libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            });
        }
        if let Some(reader) = &self.stdout.reader {
            let fd = reader.as_raw_fd();
            handles.push(PollHandle::Reader(reader.clone()));
            pfds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
        }
        if let Some(reader) = &self.stderr.reader {
            let fd = reader.as_raw_fd();
            handles.push(PollHandle::Reader(reader.clone()));
            pfds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
        }
        if !self.finished() {
            if let Some(exit_fd) = &self.exit_fd {
                let fd = exit_fd.as_raw_fd();
                handles.push(PollHandle::Exit(exit_fd.clone()));
                pfds.push(libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                });
                return false;
            }
            return self.leader.is_some();
        }
        false
    }

    /// Pump nonblocking stdin, drain bounded stdout/stderr bursts, and observe leader exit
    /// without reaping (`WNOWAIT`). Returns `true` if any monitored FD was closed/dropped.
    pub fn refresh(&mut self) -> bool {
        let mut fds_changed = false;
        if let Some((writer, data, pos)) = &mut self.input {
            let mut w: &PipeWriter = writer.as_ref();
            match w.write(&data[*pos..]) {
                Ok(n) => {
                    *pos += n;
                    if *pos == data.len() {
                        self.input = None;
                        fds_changed = true;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) => {}
                Err(_) => {
                    self.input = None;
                    fds_changed = true;
                }
            }
        }
        fds_changed |= self.stdout.drain();
        fds_changed |= self.stderr.drain();
        if !matches!(self.status, Response::Running {}) {
            return fds_changed;
        }
        let Some(child) = &self.leader else {
            return fds_changed;
        };
        // WNOWAIT pins both the leader pid and its process group through Release.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id(),
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if rc == -1 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD) {
                self.leader = None;
                self.exit_fd = None;
                self.status = Response::Unknown {};
                fds_changed = true;
            }
        } else if unsafe { info.si_pid() } != 0 {
            let code = unsafe { info.si_status() };
            self.status = if info.si_code == libc::CLD_EXITED {
                Response::Exited { code }
            } else {
                Response::Signaled { signal: code }
            };
            self.exit_fd = None;
            fds_changed = true;
        }
        fds_changed
    }
    pub fn inspect(&self) -> Response {
        self.status.clone()
    }
    pub fn signal(&self, signal: Signal) -> Response {
        let Some(child) = &self.leader else {
            return self.inspect();
        };
        let sig = match signal {
            Signal::Interrupt => libc::SIGINT,
            Signal::Terminate => libc::SIGTERM,
            Signal::Kill => libc::SIGKILL,
        };
        let rc = unsafe { libc::kill(-(child.id() as i32), sig) };
        if self.finished() {
            self.inspect()
        } else if rc == 0 {
            Response::Ack {}
        } else {
            Response::Unknown {}
        }
    }
    pub fn finished(&self) -> bool {
        !matches!(self.status, Response::Running {})
    }
    pub fn release(&mut self) -> io::Result<()> {
        if let Some(child) = &mut self.leader {
            // Only a terminal, unreaped child can reach here. Keep ownership
            // across a failed kill so that the host can reconcile and retry.
            if unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) } < 0 {
                let err = io::Error::last_os_error();
                // On macOS/XNU, `kill(-pgid, SIGKILL)` returns `EPERM` when the process group
                // contains only the unreaped zombie leader. Keep strict `ESRCH`-only on Linux.
                #[cfg(target_os = "macos")]
                let tolerable = matches!(err.raw_os_error(), Some(libc::ESRCH | libc::EPERM));
                #[cfg(not(target_os = "macos"))]
                let tolerable = err.raw_os_error() == Some(libc::ESRCH);
                if !tolerable {
                    return Err(err);
                }
            }
            match child.wait() {
                Err(e) if e.raw_os_error() != Some(libc::ECHILD) => return Err(e),
                _ => {
                    self.leader = None;
                    self.exit_fd = None;
                }
            }
        }
        Ok(())
        // Removing this Job closes all agent pipe ends, including those held
        // open at the other end by descendants that escaped the process group.
    }
    pub fn output(&self, stream: Stream, offset: u64) -> Response {
        match stream {
            Stream::Stdout => self.stdout.read(offset),
            Stream::Stderr => self.stderr.read(offset),
        }
    }

    /// Terminate the job's process group (`SIGTERM`, escalating to `SIGKILL` after `grace`)
    /// and synchronously reap the leader child before returning.
    pub fn terminate_and_reap(&mut self, grace: Duration) {
        self.refresh();
        if !self.finished() {
            let _ = self.signal(Signal::Terminate);
            let deadline = Instant::now() + grace;
            while !self.finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
                self.refresh();
            }
        }
        let _ = self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn already_reaped_leader_loses_signal_authority() {
        let true_bin = if std::path::Path::new("/bin/true").exists() {
            "/bin/true"
        } else {
            "/usr/bin/true"
        };
        let mut job = Job::start(vec![true_bin.into()], vec![], "/".into(), vec![]);
        job.leader.as_mut().unwrap().wait().unwrap();
        job.refresh();
        assert_eq!(job.inspect(), Response::Unknown {});
        assert!(job.leader.is_none() && job.finished());
        assert_eq!(job.signal(Signal::Kill), Response::Unknown {});
        job.release().unwrap();
    }

    #[test]
    fn start_eagerly_drains_small_stdin_before_returning() {
        let cat_bin = if std::path::Path::new("/bin/cat").exists() {
            "/bin/cat"
        } else {
            "/usr/bin/cat"
        };
        let mut job = Job::start(
            vec![cat_bin.into()],
            vec![],
            "/".into(),
            b"eager-stdin\n".to_vec(),
        );
        // Small payload fits in the OS pipe buffer and is written + closed synchronously in start.
        assert!(job.input.is_none());
        let deadline = Instant::now() + Duration::from_secs(2);
        while !job.finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
            job.refresh();
        }
        job.refresh();
        assert_eq!(job.inspect(), Response::Exited { code: 0 });
        assert_eq!(
            job.output(Stream::Stdout, 0),
            Response::Output {
                start_offset: 0,
                bytes: b"eager-stdin\n".to_vec(),
                eof: true,
                truncated: false,
            }
        );
        job.release().unwrap();
    }
}
