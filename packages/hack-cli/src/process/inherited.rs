//! Foreground children that share the caller's group and terminal.
//! A login shell or Docker CLI receives the original standard streams.
use signal_hook::{
    consts::signal::{SIGCHLD, SIGHUP, SIGINT, SIGQUIT, SIGTERM},
    iterator::Signals,
};
use std::{
    io::{self, IsTerminal},
    os::unix::process::ExitStatusExt,
    process::Child,
};

pub struct Inherited(Signals);

impl Inherited {
    /// Subscribe before spawning so even an immediate exit wakes wait().
    pub fn listen() -> io::Result<Self> {
        Signals::new([SIGCHLD, SIGINT, SIGQUIT, SIGHUP, SIGTERM]).map(Self)
    }

    pub fn wait(mut self, mut child: Child) -> io::Result<u8> {
        loop {
            if let Some(status) = child.try_wait()? {
                let code = status.code().or_else(|| status.signal().map(|s| 128 + s));
                return Ok(code.unwrap_or(1) as u8);
            }
            for signal in self.0.wait() {
                // The terminal already delivers keyboard signals to its foreground
                // job. Never signal a shared group or a PID after reaping it.
                if signal == SIGCHLD
                    || (matches!(signal, SIGINT | SIGQUIT) && io::stdin().is_terminal())
                {
                    continue;
                }
                if let Ok(pid) = i32::try_from(child.id())
                    && pid > 1
                {
                    // SAFETY: this thread alone waits for the child.
                    unsafe {
                        libc::kill(pid, signal);
                    }
                }
            }
        }
    }
}
