//! The prompt belongs to the project command. Only the explicitly
//! requested global start may run outside it, never another project start.
use super::*;
use crate::{process::KEY_MATERIAL, terminal::Restore};
use std::{env, os::unix::process::ExitStatusExt, sync::atomic::Ordering, thread};

const QUESTION: &str =
    "Global DNS/TLS is not running. Start it now? (runs `hack global up`, may prompt for sudo)";
fn canceled() -> Error {
    Error::Prerequisite {
        code: "E_CANCELLED",
        message: "ERROR: Canceled".into(),
        detail: None,
    }
}

fn start(signal: &AtomicUsize) -> io::Result<bool> {
    let _terminal = Restore::stdin()?;
    let mut command = Command::new(env::current_exe()?);
    command.args(["global", "up"]);
    for name in KEY_MATERIAL {
        command.env_remove(name);
    }
    if interrupted_exit(signal).is_some() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let mut child = command.spawn()?;
    let mut sent = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.signal().is_some() || matches!(status.code(), Some(130 | 143)) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                return Ok(status.success());
            }
            Ok(None) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
        let seen = signal.load(Ordering::Relaxed);
        if seen != 0 && !sent {
            // SAFETY: Only the unreaped direct child is addressed. It shares
            // the caller's terminal, including its ordinary interrupt signals.
            unsafe {
                libc::kill(child.id() as i32, seen as i32);
            }
            sent = true;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

impl Start {
    pub(super) fn offer_global(&mut self, scope: &Scope) -> Result<(), Error> {
        if !self.interactive_dns {
            return Ok(());
        }
        let sel = scope.selection;
        let inputs = self.files.cache.inputs.clone();
        let valid = || {
            scope.initial()?;
            inputs.current(sel)?;
            plain(sel)
        };
        valid().ok_or_else(conflict)?;
        if self
            .files
            .internal
            .live_dns(sel, scope.cmd, scope.signal)
            .ok_or_else(conflict)?
        {
            return Ok(());
        }
        let held = scope.held.ok_or_else(conflict)?;
        let accepted = scope.confirm(QUESTION, true)?.ok_or_else(canceled)?;
        valid().ok_or_else(conflict)?;
        if !accepted {
            return Ok(());
        }
        scope.engine()?;
        self.files.internal.recheck(sel).ok_or_else(conflict)?;
        held.outside(&|| {
            let ready = start(scope.signal).map_err(|e| {
                if e.kind() == io::ErrorKind::Interrupted {
                    canceled()
                } else {
                    Error::compose("Unable to start the global DNS/TLS command.")
                }
            })?;
            if !ready {
                let warning="WARN: Global infra failed to start. Run `hack global up` to restore internal DNS/TLS.";
                stream::line(io::stderr(),warning,scope.signal).map_err(|_| conflict())?;
            }
            Ok(())
        })?;
        valid().ok_or_else(conflict)?;
        // A successful start changes the stack generation and may install
        // certificates. Take a new view even after a partial failure.
        self.files.internal.reload(sel).ok_or_else(conflict)?;
        self.files
            .internal
            .live_dns(sel, scope.cmd, scope.signal)
            .ok_or_else(conflict)?;
        Ok(())
    }
}
