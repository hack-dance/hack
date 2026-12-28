//! A candidate can manage its own direct daemon only. In particular a
//! release mismatch is not permission to replace the stable daemon.
use super::{
    Api, Paths, Trace,
    state::{CHANGED, Checked, State},
};
use crate::{cli::VERSION, launcher, output, settings};
use std::{
    env, io, os::unix::fs::MetadataExt, path::PathBuf, process::ExitCode, sync::atomic::AtomicUsize,
};

pub(in crate::daemon) fn active() -> bool {
    settings::var("HACK_CANDIDATE_ENTRYPOINT")
        .is_none_or(|entry| !settings::trim(&entry).is_empty())
}

pub(super) fn executable() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    if !active() {
        return Some(exe);
    }
    let launcher = exe.parent()?.join("hack-v5");
    let m = launcher.metadata().ok()?;
    (m.is_file() && m.mode() & 0o111 != 0).then_some(launcher)
}

pub(super) fn refuse(
    action: &str,
    json: bool,
    paths: &Paths,
    signal: &AtomicUsize,
    message: &str,
) -> io::Result<ExitCode> {
    output::diagnostic(&format!("ERROR: {message}"));
    if json {
        Trace::default().show(action, Err(message), paths, signal)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

pub(super) fn service_message(command: &str) -> Option<String> {
    let entry = launcher::launcher_name(&env::current_exe().ok()?)?;
    let launcher = launcher::quote(&entry);
    Some(format!(
        "A candidate run does not {command} the hackd login service, which runs the stable hack; start this candidate's hackd with: {launcher} daemon start"
    ))
}

pub(super) fn check(paths: &Paths, launch: bool, signal: &AtomicUsize) -> Result<(), String> {
    if launch && executable().is_none() {
        let path = env::current_exe().map_err(|_| CHANGED)?;
        return Err(format!(
            "Not starting hackd: this candidate run has no executable hack-v5 launcher next to {}, so it cannot prove which hackd it would start.",
            path.display()
        ));
    }
    let state = State::read(paths)?;
    let mut owners = state.listeners()?;
    if let Some(pid) = state.pid.and_then(|v| i32::try_from(v).ok())
        && owners.remove(&pid)
    {
        let api = Api::owned(paths, pid as u32, signal);
        if !api.compatible() {
            return Err(match api.version {
                None => format!(
                    "hackd (pid {pid}) runs for this Hack home but did not report its version, so this candidate ({VERSION}) leaves it alone; check it with: hack daemon status"
                ),
                Some(version) => format!(
                    "hackd version {} (pid {pid}) runs for this Hack home and this candidate ({VERSION}) does not stop or replace it; stop it with the Hack that started it, then run this command again.",
                    output::label(&version)
                ),
            });
        }
    }
    if !owners.is_empty() {
        let pids = owners
            .iter()
            .map(i32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "hackd process {pids} holds this Hack home without its pid file, and this candidate does not stop a hackd it cannot identify; stop it with the Hack that started it, then run this command again."
        ));
    }
    state.check(false)?;
    Ok(())
}
pub(super) fn require_current(paths: &Paths, pid: i32, signal: &AtomicUsize) -> Checked<()> {
    if active() && !Api::owned(paths, pid as u32, signal).compatible() {
        return Err(CHANGED);
    }
    Ok(())
}
