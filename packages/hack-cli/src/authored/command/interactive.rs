//! Terminal exec uses the bundled Rust runtime as the terminal owner. The
//! foreground CLI can restore its tty and inspect durable evidence even if
//! that process dies before reporting. It never repeats a command.
mod control;
mod report;
mod terminal;

use super::{ServiceCommand, Session, environment, interactive_exec};
use crate::{
    native, output,
    process::{self, QuitSignals, Task},
};
use control::Control;
use hack_runtime_core::provider::interactive_evidence::Listing;
use report::{Diagnostics, Report};
use std::{
    io,
    process::{Command, ExitCode, Stdio},
    sync::{Arc, atomic::AtomicUsize},
    time::Duration,
};
use terminal::Terminal;

const LIMIT: &str = "session_receipt_limit: the native home has 1024 retained interactive sessions; list with hack exec-sessions, then try hack exec-sessions --reconcile. Use hack down for the affected project if evidence remains.";
const RESTORE: &str = "interactive_terminal_restore_failed: run stty sane in this terminal.";

struct Request<'a> {
    session: &'a Arc<Session>,
    options: interactive_exec::Options<'a>,
    branch: Option<&'a str>,
}
impl Request<'_> {
    fn command(&self) -> Option<Command> {
        native::runtime_command(
            &self.session.candidate.executable,
            &self.session.candidate.checkout,
            &["graph"],
        )
        .ok()
    }

    fn child(&self) -> Option<Command> {
        let o = &self.options;
        let mut cmd = self.command()?;
        cmd.current_dir(&self.session.project.root)
            .stdin(Stdio::inherit())
            .args([
                "exec-interactive",
                "--session-id",
                o.session,
                "--run-id",
                o.run,
                "--service",
                o.service,
                "--expect-owner",
                o.owner,
                "--expect-plan",
                o.plan,
                "--expect-namespace",
                o.namespace,
                "--native",
            ]);
        if let Some(dir) = o.workdir {
            cmd.args(["--workdir", dir]);
        }
        cmd.arg("--").args(o.argv);
        Some(cmd)
    }

    /// Only correlation evidence for this invocation is admissible. A
    /// concurrent project stop can legitimately retire its saved selection,
    /// so a post-exit probe checks the runtime and home, not the ready file.
    fn retained(&self) -> Option<bool> {
        let session = self.session;
        let o = &self.options;
        let mut cmd = self.command()?;
        cmd.current_dir(&session.project.root).args([
            "interactive-sessions",
            "--session",
            o.session,
            "--run-id",
            o.run,
            "--service",
            o.service,
            "--json",
        ]);
        let check = || {
            session.saved.log_roots_unchanged()?;
            session.binary.check(&session.candidate.executable)
        };
        check()?;
        // Cancellation must not turn an uncertain admission into a claim
        // of absence. Give the read-only probe its own five-second budget.
        let reply =
            Task::capture(&mut cmd, &[], &AtomicUsize::new(0), Duration::from_secs(5)).ok()?;
        check()?;
        if !reply.status.success() {
            return None;
        }
        let listing = Listing::parse(&reply.stdout).ok()?;
        if listing.reconciled.is_some() {
            return None;
        }
        match listing.sessions.as_slice() {
            [] => Some(false),
            [s] if s.session == o.session && s.run == o.run && s.service == o.service => Some(true),
            _ => None,
        }
    }

    fn evidence(&self) -> String {
        fn quote(s: &str) -> String {
            format!("'{}'", s.replace('\'', "'\\''"))
        }
        let id = self.options.session;
        let message = match self.retained() {
            Some(false) => {
                return format!("No receipt is currently retained for session {id}.");
            }
            Some(true) => "session",
            None => "evidence unavailable for session",
        };
        let path = quote(&self.session.project.root.to_string_lossy());
        let branch = self
            .branch
            .map(|s| format!(" --branch {}", quote(s)))
            .unwrap_or_default();
        format!(
            "session_cleanup_uncertain: {message} {id}; cleanup: hack exec-sessions --reconcile; if still retained, hack down --path {path}{branch}"
        )
    }

    fn finish(
        &self,
        report: Option<Report>,
        exit: u8,
        restored: bool,
        messages: &Diagnostics,
    ) -> u8 {
        match report {
            Some(Report::Completed(code)) => {
                if code == 0 && !restored {
                    1
                } else {
                    code
                }
            }
            Some(Report::Refused {
                code,
                holder,
                retained,
            }) => {
                if code == "session_receipt_limit" {
                    messages.line(LIMIT);
                } else {
                    if retained {
                        messages.line(self.evidence());
                    }
                    messages.line(report::refusal(&code, holder.as_deref(), retained));
                }
                1
            }
            None => {
                messages.line(self.evidence());
                exit.max(1)
            }
        }
    }

    fn run(
        &self,
        inputs: environment::Inputs,
        signals: &QuitSignals,
    ) -> Option<io::Result<ExitCode>> {
        let mut tty = Terminal::open()?;
        let mut cmd = self.child()?;
        let control = Control::prepare(&mut cmd).ok()?;
        let messages = Diagnostics::open().ok()?;
        let interrupted = || super::cancellation(&signals.status);
        inputs.check(&self.session.project, &signals.status)?;
        self.session.check()?;
        if let Some(code) = interrupted() {
            return Some(Ok(code));
        }
        if !tty.foreground() {
            return None;
        }
        // The spawn is the irrevocable boundary. Drop Command immediately:
        // the pre_exec closure holds the last parent copy of the child's fd.
        let child = cmd.spawn();
        drop(cmd);
        let Ok(child) = child else {
            return Some(output::failure(
                false,
                "E_LIFECYCLE_FAILED",
                super::Kind::Exec.unknown(),
            ));
        };
        tty.armed();
        let (report, exit) = control.wait(
            child,
            &self.options,
            inputs.private,
            &signals.status,
            &messages,
        );
        let restored = tty.restore();
        drop(tty);
        if !restored {
            messages.line(RESTORE);
        }
        if matches!(report, Some(Report::Completed(_)))
            && let Some(warning) =
                environment::warning(self.session, self.branch, self.options.service, signals)
        {
            messages.line(warning);
        }
        let code = self.finish(report, exit, restored, &messages);
        messages.flush();
        Some(Ok(interrupted().unwrap_or_else(|| ExitCode::from(code))))
    }
}

pub(super) fn start(
    command: &ServiceCommand,
    session: &Arc<Session>,
    inputs: environment::Inputs,
    branch: Option<&str>,
    signals: &QuitSignals,
) -> Option<io::Result<ExitCode>> {
    native::standard_transport()?;
    let id = process::uuid().ok()?;
    let namespace = session
        .candidate
        .plan_with_branch(&session.project.root, branch)
        .ok()?
        .namespace;
    let receipt = session.saved.receipt.as_ref()?;
    let options = interactive_exec::Options {
        session: &id,
        run: receipt.ready_run(&namespace).ok()?,
        service: &command.service,
        owner: receipt.owner(),
        plan: receipt.review().review_id(),
        namespace: &namespace,
        native: true,
        argv: &command.argv,
        workdir: command.workdir.as_deref(),
        expected_container: None,
        expected_generation: None,
    };
    options.validate().ok()?;
    Request {
        session,
        options,
        branch,
    }
    .run(inputs, signals)
}
