//! Keep the reader lease separate from both mutations. A later stop must
//! claim exactly the receipt the start published, even if another writer
//! replaced it while we were following logs.
use super::{Error, Invocation, Snapshot, Start, State, stream};
use crate::{cli::CLI, process::interrupted_exit, saved::compose::observe};
use std::{
    io,
    process::ExitCode,
    sync::atomic::{AtomicUsize, Ordering},
};

fn command(path: &str, branch: Option<&str>) -> Invocation {
    let mut args = vec![path.into()];
    if path == "logs" {
        args.push("--follow".into());
    }
    if let Some(branch) = branch {
        args.push(format!("--branch={branch}").into());
    }
    CLI.parse(&args).expect("valid internal Compose command")
}

impl Start {
    pub(super) fn attach(
        &self,
        cmd: &Invocation,
        snapshot: &Snapshot,
        signal: &AtomicUsize,
    ) -> (io::Result<ExitCode>, Option<&'static str>) {
        let State::Generation(g) = &snapshot.state else {
            return (
                Error::State.show(cmd, signal),
                Some(Error::State.diagnostics().0),
            );
        };
        let branch = cmd.value("branch");
        let current = || self.slot.check(signal).is_some();
        let followed = (|| {
            if interrupted_exit(signal).is_some() {
                return Ok(ExitCode::FAILURE);
            }
            self.report(cmd, Some(snapshot), signal)?;
            stream::line(
                io::stderr(),
                "Following logs. Ctrl-C stops the project; hack up --detach leaves it running.",
                signal,
            )?;
            super::super::run(&command("logs", branch), g, signal, || {
                current() && observe(&g.root, branch, signal).as_ref() == Some(snapshot)
            })
        })();
        // The CLI stays in the terminal's foreground group. The log
        // reader has its own group. Exit 130 from the reader alone is
        // not a request to stop services.
        let seen = signal.swap(0, Ordering::SeqCst);
        if seen == 0 {
            return (followed, None);
        }
        let exit = ExitCode::from(128 + seen as u8);
        if !matches!(seen as i32, libc::SIGINT | libc::SIGTERM) {
            return (Ok(exit), None);
        }
        let (stopped, failure) = super::super::down(
            &command("down", branch),
            &self.project,
            snapshot,
            signal,
            current,
        );
        let pending_stop = || {
            let quiet = AtomicUsize::new(0);
            let latest = observe(&g.root, branch, &quiet)?;
            let State::Generation(after) = latest.state else {
                return None;
            };
            (after.owner == g.owner
                && after.generation == g.generation
                && after.pending.as_deref() == Some("down"))
            .then_some(())
        };
        match stopped {
            Ok(ExitCode::SUCCESS) => (Ok(exit), None),
            // A second interrupt can leave an owned stop unfinished. Preserve the
            // pending operation and the same recovery diagnostic as the reference.
            Ok(code) if interrupted_exit(signal) == Some(code) && pending_stop().is_some() => (
                Error::Uncertain.show(cmd, signal),
                Some(Error::Uncertain.diagnostics().0),
            ),
            _ => (stopped, failure),
        }
    }
}
