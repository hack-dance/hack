//! A duplex socket on fd 3 carries one private frame, stays open as the
//! frontend lifetime signal, and returns one bounded receipt. Terminal bytes
//! never pass through this descriptor. The child stays in our foreground
//! process group, so cancellation can address only the unreaped child PID.
use super::report::{Decoder, Diagnostics, Report};
use hack_runtime_core::provider::{graph::interactive_exec, managed_environment::ServiceInput};
use std::{
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{
        io::AsRawFd,
        net::UnixStream,
        process::{CommandExt, ExitStatusExt},
    },
    process::{Child, Command, ExitStatus},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

pub(super) struct Control(UnixStream);

impl Control {
    pub fn prepare(command: &mut Command) -> io::Result<Self> {
        let (parent, child) = UnixStream::pair()?;
        parent.set_nonblocking(true)?;
        // SAFETY: the closure retains the source until spawn returns. dup2
        // and fcntl are async-signal-safe. If 3 was already the source fd,
        // dup2 would be a no-op, leaving FD_CLOEXEC set.
        unsafe {
            command.pre_exec(move || {
                let fd = child.as_raw_fd();
                let rc = if fd == 3 {
                    libc::fcntl(fd, libc::F_SETFD, 0)
                } else {
                    libc::dup2(fd, 3)
                };
                if rc < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(Self(parent))
    }

    fn receive(&mut self, decoder: &mut Decoder) -> io::Result<bool> {
        let mut buf = [0u8; 1024];
        loop {
            match self.0.read(&mut buf) {
                Ok(0) => return Ok(true),
                Ok(n) if decoder.push(&buf[..n]) => (),
                Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }

    fn wait_readable(&self) -> io::Result<()> {
        let mut fd = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one initialized entry with a live borrowed descriptor.
        if unsafe { libc::poll(&mut fd, 1, 25) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
        Ok(())
    }

    pub fn wait(
        mut self,
        child: Child,
        options: &interactive_exec::Options<'_>,
        private: Option<ServiceInput>,
        signal: &AtomicUsize,
        messages: &Diagnostics,
    ) -> (Option<Report>, u8) {
        let mut child = Owned(child);
        let mut decoder = Decoder::new(messages);
        let mut eof = None;
        // fd 3 is private and the child cannot enter raw mode or dispatch
        // until it has consumed a complete frame. Never wait for a reader
        // before spawn, or send an empty frame after a failed delivery.
        let sent = signal.load(Ordering::Relaxed) == 0
            && match private {
                Some(input) => input
                    .send_interactive(
                        &mut self.0,
                        options.plan,
                        options.run,
                        options.service,
                        signal,
                    )
                    .is_ok(),
                None => self.0.write_all(&0u32.to_be_bytes()).is_ok(),
            };
        let mut cancel = (!sent).then(|| self.cancel(&child.0));
        loop {
            if cancel.is_none() && eof.is_none() {
                match self.receive(&mut decoder) {
                    Ok(true) => eof = Some(Instant::now()),
                    Ok(false) => (),
                    Err(_) => cancel = Some(self.cancel(&child.0)),
                }
            }
            match child.0.try_wait() {
                Ok(Some(status)) => {
                    // Drain any final bytes already queued. Never wait for a
                    // descendant which kept the descriptor after its owner died.
                    let complete = cancel.is_none()
                        && (eof.is_some() || self.receive(&mut decoder).unwrap_or(false));
                    return (
                        if complete {
                            decoder.finish(options.session)
                        } else {
                            None
                        },
                        exit(status),
                    );
                }
                Ok(None) => (),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return (None, 1),
            }
            if let Some(since) = cancel {
                if since.elapsed() >= Duration::from_secs(2) {
                    let _ = child.0.kill();
                    return (None, child.0.wait().map(exit).unwrap_or(1));
                }
            } else if signal.load(Ordering::Relaxed) != 0
                || eof.is_some_and(|t| t.elapsed() >= Duration::from_secs(2))
            {
                cancel = Some(self.cancel(&child.0));
            }
            if cancel.is_some() || eof.is_some() {
                std::thread::sleep(Duration::from_millis(15));
            } else if self.wait_readable().is_err() {
                cancel = Some(self.cancel(&child.0));
            }
        }
    }

    fn cancel(&self, child: &Child) -> Instant {
        let _ = self.0.shutdown(Shutdown::Both);
        // SAFETY: child is owned and not reaped; never signal the shared group.
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
        Instant::now()
    }
}

fn exit(status: ExitStatus) -> u8 {
    match (status.code(), status.signal()) {
        (Some(code), _) => code as u8,
        (_, Some(libc::SIGINT)) => 130,
        _ => 1,
    }
}

struct Owned(Child);
impl Drop for Owned {
    fn drop(&mut self) {
        // try_wait returns the cached status after a successful reap.
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
