//! A terminal job needs a group leader separate from the program. This
//! tiny copy of the CLI never receives a command, its arguments or its
//! environment. It relays keyboard events even if the parent is stopped.
//! An unacknowledged disconnect kills only the group it created itself.
use super::events::Events;
use crate::terminal::Device;
use signal_hook::consts::signal::{
    SIGHUP, SIGINT, SIGKILL, SIGQUIT, SIGTERM, SIGTSTP, SIGTTIN, SIGTTOU,
};
use std::{
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::net::UnixStream,
    },
    process::ExitCode,
};

pub(crate) const ARG: &str = "--internal-host-group";
pub(super) const HELLO: &[u8] = b"hack host group v1\n";
pub(super) const READY: u8 = b'R';
pub(super) const DONE: u8 = b'D';
pub(super) const ACK: u8 = b'A';
pub(super) const STOP: u8 = b'S';

fn relay(peer: &mut UnixStream, mut events: Events) -> io::Result<()> {
    peer.write_all(&[READY])?;
    let mut cancelled = false;
    loop {
        events.wait(None, Some(peer))?;
        let mut message = [0];
        let done = match peer.read(&mut message) {
            Ok(1) if message[0] == DONE => true,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                false
            }
            _ => return Err(io::ErrorKind::BrokenPipe.into()),
        };
        // A terminal interrupt may already be waiting when the wrapper
        // observes the program's exit. It wins over a normal acknowledgment.
        for signal in events.pending() {
            match signal {
                SIGTSTP | SIGTTIN | SIGTTOU if !cancelled => peer.write_all(&[STOP])?,
                SIGINT | SIGTERM | SIGHUP | SIGQUIT if !cancelled => {
                    cancelled = true;
                    peer.write_all(&[signal as u8])?;
                }
                _ => {}
            }
        }
        if done && !cancelled {
            return peer.write_all(&[ACK]);
        }
    }
}

fn run() -> io::Result<()> {
    let mut peer = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    let mut hello = [0; HELLO.len()];
    // SAFETY: recv requires a socket, never waits here and writes at most
    // the size of this buffer. A direct invocation cannot read a terminal.
    let n = unsafe {
        libc::recv(
            peer.as_raw_fd(),
            hello.as_mut_ptr().cast(),
            hello.len(),
            libc::MSG_DONTWAIT,
        )
    };
    if n != hello.len() as isize || hello != HELLO {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let events = Events::listen(&[SIGINT, SIGTERM, SIGHUP, SIGQUIT, SIGTSTP, SIGTTIN, SIGTTOU])?;
    peer.set_nonblocking(true)?;
    // Take an independent snapshot before leaving the wrapper's group. A
    // disconnected wrapper cannot put the shell's device back itself.
    let tty = Device::open()?
        .filter(Device::ours)
        .ok_or(io::ErrorKind::NotConnected)?;
    let original = tty.attributes()?;
    // SAFETY: the caller cannot supply a foreground or process group ID.
    let owner = unsafe { libc::getpgrp() };
    // SAFETY: reject existing leaders. setpgid may only create the new
    // group named by this helper's own PID. No input can name a group.
    if owner <= 1 || unsafe { owner == libc::getpid() || libc::setpgid(0, 0) != 0 } {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let result = relay(&mut peer, events);
    if result.is_err() {
        // Don't disturb the shell or another foreground job if control
        // has already passed to it (e.g. while this job is suspended).
        if tty.ours() {
            let _ = tty.restore(&original);
            if tty.ours() {
                let _ = tty.set_foreground(owner);
            }
        }
        // SAFETY: we remain the leader of the new group until exit.
        unsafe {
            libc::kill(0, SIGKILL);
        }
    }
    result
}

pub(crate) fn main() -> ExitCode {
    if run().is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
