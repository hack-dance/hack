//! Commands that run in the checkout on the host. A login shell shares
//! the foreground group and inherits the original standard streams.
mod events;
mod exec;
pub(crate) use exec::client as run_client;
mod foreground;
pub(crate) mod leader;
mod observe;
pub(crate) mod processes;
mod program;
pub(crate) use program::Program;
mod ps;
mod record;
mod store;
pub(crate) mod usage;
mod wait;
use crate::{
    cli::Invocation,
    config::HostEnv,
    output,
    process::{Inherited, QuitSignals, interrupted_exit},
    settings,
};
use std::{io, os::unix::fs::PermissionsExt, path::Path, process::ExitCode};

pub fn run(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    if matches!(cmd.path.as_str(), "host exec" | "env exec") {
        return exec::run(cmd, exe);
    }
    if cmd.path == "host ps" {
        return ps::show(cmd);
    }
    if !cmd.only(&[
        "path",
        "project",
        "env",
        "scope",
        "service",
        "target",
        "no-interactive",
    ]) {
        return None;
    }
    let shell = settings::var("SHELL")?;
    let program = if shell.is_empty() { "/bin/sh" } else { &shell };
    let file = Path::new(program);
    if !file.is_absolute()
        || !file
            .metadata()
            .ok()
            .is_some_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    {
        return None;
    }
    let events = Inherited::listen().ok()?;
    let signals = QuitSignals::listen().ok()?;
    let status = &signals.status;
    let result = HostEnv::with_selection(cmd, exe, status, |selected| {
        if let Some(exit) = interrupted_exit(status) {
            return Some(Ok(exit));
        }
        if let Some(result) = selected.bundle_error(exe, status) {
            return Some(result);
        }
        let mut child = selected.child(program);
        child.arg("-l");
        let verified = selected.recheck(cmd, status);
        if let Some(exit) = interrupted_exit(status) {
            return Some(Ok(exit));
        }
        verified?;
        selected.warn_permissions();
        let outcome = child.spawn().and_then(|child| events.wait(child));
        Some(match outcome {
            Ok(status) => Ok(ExitCode::from(status)),
            Err(_) => output::failure(false, "E_UNEXPECTED", "Unable to run the host shell."),
        })
    });
    interrupted_exit(status).map(Ok).or(result)
}
