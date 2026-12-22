//! The parent spawns the program itself, after a separate leader has
//! established a fresh foreground group. Keep the leader unreaped until
//! every group signal and terminal operation has finished.
use super::{events::Events, leader};
use crate::{
    process::{PendingExit, exit_ready, pending_exit},
    terminal::Device,
};
use signal_hook::consts::signal::{
    SIGCHLD, SIGCONT, SIGHUP, SIGINT, SIGKILL, SIGQUIT, SIGSTOP, SIGTERM,
};
use std::{
    io::{self, Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const HANDSHAKE: Duration = Duration::from_secs(5);

pub(super) enum Event {
    Signal(i32),
    Suspend,
    Complete,
}

fn lost() -> io::Error {
    io::Error::other("terminal group unavailable")
}

pub(super) struct Foreground {
    tty: Device,
    original: libc::termios,
    owner: i32,
    leader: Child,
    peer: UnixStream,
    ready: bool,
    armed: bool,
    sent: Option<Instant>,
    ack: bool,
    eof: bool,
    settled: bool,
    restore_on_success: bool,
}

impl Foreground {
    pub fn prepare(tty: Device, exe: &Path, events: &mut Events) -> io::Result<Self> {
        if !tty.ours() {
            return Err(lost());
        }
        let original = tty.attributes()?;
        // SAFETY: getpgrp returns this wrapper's own process group.
        let owner = unsafe { libc::getpgrp() };
        let (mut peer, child) = UnixStream::pair()?;
        peer.write_all(leader::HELLO)?;
        peer.set_nonblocking(true)?;
        let leader = Command::new(exe)
            .arg(leader::ARG)
            .env_clear()
            .stdin(Stdio::from(OwnedFd::from(child)))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let mut job = Self {
            tty,
            original,
            owner,
            leader,
            peer,
            ready: false,
            armed: false,
            sent: None,
            ack: false,
            eof: false,
            settled: false,
            restore_on_success: false,
        };
        let deadline = Instant::now() + HANDSHAKE;
        loop {
            if Instant::now() >= deadline || events.pending().any(|s| s != SIGCHLD) {
                return Err(lost());
            }
            if let Some(byte) = job.byte()? {
                let pid = job.group();
                // SAFETY: the unreaped helper owns its PID. Confirm the
                // actual group before transferring any terminal ownership.
                if byte != leader::READY
                    || pid <= 1
                    || pid == owner
                    || unsafe { libc::getpgid(pid) } != pid
                {
                    return Err(lost());
                }
                job.ready = true;
                return Ok(job);
            }
            events.wait(Some(deadline), Some(&job.peer))?;
        }
    }

    /// A container client may leave the local terminal in raw mode even
    /// on an ordinary exit. Only local host jobs may intentionally keep
    /// terminal settings (for example, an explicit stty command).
    pub fn restore_on_success(&mut self) {
        self.restore_on_success = true;
    }

    pub fn group(&self) -> i32 {
        self.leader.id() as i32
    }

    pub fn enter(&mut self) -> io::Result<()> {
        if !self.tty.ours() || exit_ready(&self.leader)? {
            return Err(lost());
        }
        self.armed = true;
        self.tty.set_foreground(self.group())
    }

    pub fn send(&self, signal: i32) {
        if self.ready && !self.settled && exit_ready(&self.leader).is_ok() {
            // SAFETY: only this wrapper can reap the child that established
            // this private group. No external process identity is accepted.
            unsafe {
                libc::kill(-self.group(), signal);
            }
        }
    }

    fn release(&self, restore: bool) -> io::Result<()> {
        let foreground = self.tty.foreground()?;
        if foreground != self.group() && foreground != self.owner {
            // Another job has already taken the device. Never seize it.
            return Ok(());
        }
        let mode = if restore {
            self.tty.restore(&self.original)
        } else {
            Ok(())
        };
        if foreground == self.group() {
            self.tty.set_foreground(self.owner)?;
        }
        mode
    }

    pub fn suspend(&self) -> io::Result<()> {
        self.send(SIGSTOP);
        // An out-of-band stop can arrive after another job has already
        // taken the terminal. Never import that job's modes on resume.
        let suspended = if self.tty.foreground()? == self.group() {
            self.tty.attributes()?
        } else {
            self.original
        };
        self.release(true)?;
        // Keep only the private relay awake to detect wrapper loss during
        // suspension. The program and its descendants stay stopped.
        // SAFETY: this is the unreaped helper this wrapper spawned.
        if unsafe { libc::kill(self.group(), SIGCONT) } != 0 {
            return Err(lost());
        }
        // SAFETY: pause the wrapper alone. The shell resumes it with
        // SIGCONT, after which we recheck who owns the foreground.
        if unsafe { libc::raise(SIGSTOP) } != 0 {
            return Err(lost());
        }
        if self.tty.ours() {
            self.tty.set_foreground(self.group())?;
            self.tty.restore(&suspended)?;
        }
        self.send(SIGCONT);
        Ok(())
    }

    fn byte(&mut self) -> io::Result<Option<u8>> {
        let mut byte = [0];
        loop {
            match self.peer.read(&mut byte) {
                Ok(1) => return Ok(Some(byte[0])),
                Ok(_) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }

    fn completion(&self) -> io::Result<Option<Event>> {
        match pending_exit(&self.leader)? {
            None => Ok(None),
            Some(PendingExit::Success) => Ok(Some(Event::Complete)),
            Some(PendingExit::Failure) => Err(lost()),
        }
    }

    pub fn next(&mut self) -> io::Result<Option<Event>> {
        if self.eof {
            return self.completion();
        }
        let byte = match self.byte() {
            Ok(Some(byte)) => byte,
            Ok(None) => return Ok(None),
            Err(err) if self.ack && err.kind() == io::ErrorKind::UnexpectedEof => {
                self.eof = true;
                return self.completion();
            }
            Err(err) => return Err(err),
        };
        if self.ack {
            return Err(lost());
        }
        match byte {
            leader::STOP => Ok(Some(Event::Suspend)),
            leader::ACK if self.sent.is_some() => {
                self.ack = true;
                Ok(None)
            }
            value if matches!(i32::from(value), SIGINT | SIGTERM | SIGHUP | SIGQUIT) => {
                Ok(Some(Event::Signal(value.into())))
            }
            _ => Err(lost()),
        }
    }

    pub fn done(&mut self) -> io::Result<()> {
        if self.sent.is_none() {
            self.peer.write_all(&[leader::DONE])?;
            self.sent = Some(Instant::now() + HANDSHAKE);
        }
        Ok(())
    }

    pub fn wait(&self, events: &Events, deadline: Option<Instant>) -> io::Result<()> {
        let end = self.sent.into_iter().chain(deadline).min();
        if self.sent.is_some_and(|d| d <= Instant::now()) {
            return Err(lost());
        }
        // After EOF only SIGCHLD or a deadline can finish the handshake.
        // A closed stream would keep poll awake until the kernel reports exit.
        events.wait(end, (!self.eof).then_some(&self.peer))
    }

    pub fn settle(&mut self, clean: bool) -> io::Result<()> {
        if !clean {
            self.send(SIGKILL);
        }
        let restore = self.release(!clean || self.restore_on_success);
        if !clean && !exit_ready(&self.leader)? {
            self.leader.kill().ok();
        }
        let status = self.leader.wait()?;
        self.settled = true;
        if clean && !status.success() {
            return Err(lost());
        }
        restore
    }
}

impl Drop for Foreground {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        self.send(SIGKILL);
        if self.armed {
            let _ = self.release(true);
        }
        let _ = self.leader.kill();
        let _ = self.leader.wait();
    }
}
