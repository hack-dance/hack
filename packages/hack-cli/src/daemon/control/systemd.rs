//! Handling an unavailable manager is itself a complete command. In
//! particular, a detached launch cannot fall through to a second installer.
mod actions;
mod direct;
mod loaded;
mod unit;
use super::{Paths, Plan, Trace, launch, status};
use crate::{
    cli::Invocation,
    daemon::service::systemd::{self, unavailable},
    inputs,
    process::interrupted_exit,
};
use std::sync::atomic::AtomicUsize;

type Outcome = Result<String, String>;
const UNIT: &str = "hackd.service";
const INFO: &str = "--property=LoadState,ActiveState,UnitFileState,MainPID,NeedDaemonReload";

fn query(args: &[&str], signal: &AtomicUsize) -> (i32, String, String) {
    systemd::query("systemctl", args, signal)
}

fn property<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let mut values = text.lines().filter_map(|line| {
        let (name, value) = line.split_once('=')?;
        (name == key).then(|| value.trim())
    });
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

fn disconnected(paths: &Paths, signal: &AtomicUsize, why: &str) -> Outcome {
    let problem = format!("Cannot install the hackd systemd user service: {why}");
    if interrupted_exit(signal).is_some()
        || status::read_pid(&paths.root).is_some_and(status::running)
    {
        return Err(problem);
    }
    launch::detached(paths, signal, None).map_err(str::to_owned)?;
    Err(problem)
}

pub(super) fn configure(
    plan: &Plan,
    cmd: &Invocation,
    paths: &Paths,
    trace: &mut Trace,
    signal: &AtomicUsize,
) -> Option<Outcome> {
    let install = cmd.path == "daemon install";
    let missing = inputs::absent(&plan.path);
    if !install && !missing {
        return actions::run(
            plan,
            paths,
            signal,
            trace,
            cmd.path.strip_prefix("daemon ")?,
        );
    }
    if !install && cmd.path != "daemon uninstall" {
        return None;
    }
    if !install && !inputs::absent(&paths.root.join("hackd.service.restart-pending")) {
        return None;
    }
    let (code, _, stderr) = query(
        &["--user", "--no-pager", "show", "--property=Version"],
        signal,
    );
    if interrupted_exit(signal).is_some() {
        return Some(Err(super::CHANGED.into()));
    }
    if install {
        if code != 0 {
            let (reason, _) = unavailable(code, &stderr);
            return Some(disconnected(paths, signal, &reason));
        }
        return actions::run(plan, paths, signal, trace, "install");
    }
    if code == 0 {
        let (rc, props, _) = query(&["--user", "--no-pager", "show", UNIT, INFO], signal);
        if rc != 0 || !matches!(property(&props, "ActiveState"), Some("inactive" | "failed")) {
            return None;
        }
    }
    Some(Ok("hackd.service was not installed".into()))
}
