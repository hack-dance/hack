//! Resolve service ownership before taking over a command. No transfer after a
//! local operation starts, even when a peer vanishes or a check times out.
mod candidate;
pub(super) use candidate::active as candidate_run;
pub(crate) mod installation;
mod launch;
#[cfg(any(test, target_os = "macos"))]
mod launchd;
mod server;
mod state;
#[cfg(target_os = "linux")]
mod systemd;

use super::{api::Api, paths::Paths, service::Plan, status};
use crate::{
    cli::{Invocation, VERSION},
    output,
    process::{QuitSignals, interrupted_exit},
    settings,
};
use hack_runtime_core::provider::DaemonProcess;
use state::{CHANGED, Checked, State};
use std::{
    io,
    process::ExitCode,
    sync::atomic::AtomicUsize,
    thread,
    time::{Duration, Instant},
};

const STOP_FAILED: &str =
    "Could not confirm hackd stopped; preserved daemon state | Check: hack daemon status";

pub(super) struct Trace {
    pub manager: &'static str,
    pub action: &'static str,
    pub stale: Vec<&'static str>,
    pub blocked: Option<&'static str>,
    pub fallback: Option<&'static str>,
}
impl Default for Trace {
    fn default() -> Self {
        Self {
            manager: "none",
            action: "none",
            stale: Vec::new(),
            blocked: None,
            fallback: None,
        }
    }
}
impl Trace {
    fn show(
        &self,
        command: &str,
        result: Result<String, &str>,
        paths: &Paths,
        signal: &AtomicUsize,
    ) -> io::Result<ExitCode> {
        let pid = status::read_pid(&paths.root).filter(|p| status::running(*p));
        let version = pid.and_then(|_| Api::probe(paths, Duration::from_secs(1), signal).version);
        if let Some(code) = interrupted_exit(signal) {
            return Ok(code);
        }
        #[derive(serde::Serialize)]
        struct Daemon {
            running: bool,
            pid: Option<i64>,
            version: Option<String>,
            compatible: bool,
        }
        #[derive(serde::Serialize)]
        struct Data<'a> {
            schema: String,
            manager: &'static str,
            action: &'static str,
            stale: bool,
            stale_reasons: &'a [&'static str],
            blocked: Option<&'static str>,
            fallback: Option<&'static str>,
            cli_version: &'static str,
            daemon: Daemon,
        }
        let compatible = version.as_deref() == Some(VERSION);
        let data = Data {
            schema: format!("hack.daemon-{command}.v1"),
            manager: self.manager,
            action: self.action,
            stale: !self.stale.is_empty(),
            stale_reasons: &self.stale,
            blocked: self.blocked,
            fallback: self.fallback,
            cli_version: VERSION,
            daemon: Daemon {
                running: pid.is_some(),
                pid,
                version,
                compatible,
            },
        };
        match result {
            Ok(_) => {
                output::result(data)?;
                Ok(ExitCode::SUCCESS)
            }
            Err(message) => output::with_detail(true, "E_DAEMON_SERVICE", message, data),
        }
    }
}

fn terminate(
    paths: &Paths,
    state: &State,
    owner: &DaemonProcess,
    pid: i32,
    signal: &AtomicUsize,
) -> Checked<()> {
    for (force, seconds) in [(false, 2), (true, 1)] {
        state.check(false)?;
        if interrupted_exit(signal).is_some() {
            return Err(STOP_FAILED);
        }
        if !status::running(pid.into()) {
            return Ok(());
        }
        candidate::require_current(paths, pid, signal)?;
        #[cfg(target_os = "linux")]
        if owner.holds_unlinked_image().map_err(|_| CHANGED)?
            && !super::service::systemd::outside_unit(pid)
        {
            return Err(CHANGED);
        }
        if owner.request_stop(force).is_err() && status::running(pid.into()) {
            return Err(STOP_FAILED);
        }
        let until = Instant::now() + Duration::from_secs(seconds);
        loop {
            if !status::running(pid.into()) {
                return Ok(());
            }
            if interrupted_exit(signal).is_some() {
                return Err(STOP_FAILED);
            }
            if Instant::now() >= until {
                break;
            }
            thread::sleep(Duration::from_millis(40));
        }
    }
    Err(STOP_FAILED)
}

fn stop(paths: &Paths, trace: &mut Trace, signal: &AtomicUsize) -> Checked<String> {
    let state = State::read(paths)?;
    let Some(pid) = state.pid else {
        return Ok("hackd is not running".into());
    };
    if !status::running(pid) {
        state.cleanup(false)?;
        return Ok("Removed stale hackd pid/socket files".into());
    }
    let id = i32::try_from(pid).map_err(|_| CHANGED)?;
    let owner = match DaemonProcess::capture(id, &state.sockets) {
        Ok(owner) => owner,
        #[cfg(target_os = "linux")]
        Err(_) => Some(installation::replaced_owner(paths, &state, id, signal)?.0),
        #[cfg(not(target_os = "linux"))]
        Err(_) => return Err(CHANGED),
    };
    let Some(owner) = owner else {
        state.cleanup(true)?;
        return Ok(format!(
            "Removed a stale hackd pid file (pid {pid} is not hackd); that process was left running"
        ));
    };
    terminate(paths, &state, &owner, id, signal)?;
    state.cleanup(false)?;
    trace.action = "stopped";
    Ok("hackd stopped".into())
}

fn clear(paths: &Paths, signal: &AtomicUsize) -> Checked<String> {
    let state = State::read(paths)?;
    if state.pid.is_some_and(status::running) {
        return Err("hackd is running; stop it before clearing state");
    }
    let owners = state.listeners()?;
    if candidate::active() && !owners.is_empty() {
        return Err(CHANGED);
    }
    let mut stopped = false;
    for pid in owners {
        let owner = DaemonProcess::capture(pid, &state.sockets)
            .map_err(|_| CHANGED)?
            .ok_or(CHANGED)?;
        output::diagnostic(&format!(
            "WARN: Stopping orphaned hackd process not tracked by the pid file: {pid}"
        ));
        terminate(paths, &state, &owner, pid, signal)?;
        stopped = true;
    }
    let removed = state.cleanup(false)?;
    Ok(if removed {
        "Cleared stale hackd state"
    } else if stopped {
        "Cleared orphaned hackd process(es); no stale files found"
    } else {
        "No stale hackd state found"
    }
    .into())
}

fn text(result: Result<String, &str>) -> io::Result<ExitCode> {
    match result {
        Ok(message) => {
            output::text(&message)?;
            Ok(ExitCode::SUCCESS)
        }
        Err(problem) => {
            output::diagnostic(&format!("WARN: {problem}"));
            Ok(ExitCode::FAILURE)
        }
    }
}

fn managed(
    plan: &Plan,
    cmd: &Invocation,
    paths: &Paths,
    signal: &AtomicUsize,
) -> Option<io::Result<ExitCode>> {
    let action = cmd.path.strip_prefix("daemon ")?;
    let mut trace = Trace::default();
    #[cfg(target_os = "macos")]
    let result = launchd::configure(plan, cmd, paths, &mut trace, signal)?;
    #[cfg(target_os = "linux")]
    let result = systemd::configure(plan, cmd, paths, &mut trace, signal)?;
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    let result = result.as_ref().cloned().map_err(String::as_str);
    Some(if cmd.flag("json") {
        trace.show(action, result, paths, signal)
    } else {
        text(result)
    })
}
/// Only a fresh, directly managed daemon may be started from a read.
/// Leave installed services and stale-state recovery to their owners
/// before spawning a child or making a request.
pub(super) fn start_for_read(
    paths: &Paths,
    signal: &AtomicUsize,
) -> Option<Result<u32, &'static str>> {
    if candidate::active()
        || Plan::resolve(paths.root.parent()?)?.allowed
        || settings::var("HACK_DAEMON_RECONCILE_ONLY")? == "1"
        || settings::var("HACK_DAEMON_SERVICE_READ_ONLY")? == "1"
        || paths.refusal.is_some()
        || !crate::inputs::absent(&paths.root.join("hackd.pid"))
        || !crate::inputs::absent(&paths.root.join("hackd.socket-path"))
        || !paths.sockets()?.iter().all(|p| crate::inputs::absent(p))
    {
        return None;
    }
    Some(launch::detached(paths, signal, None))
}

pub(crate) fn control(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    let action = cmd.path.strip_prefix("daemon ")?;
    let clearing = action == "clear";
    let service_command = matches!(action, "install" | "uninstall");
    let starting = matches!(action, "start" | "restart");
    let foreground = action == "start" && cmd.flag("foreground");
    if !(cmd.only(&["no-interactive", "json", "foreground"])
        || service_command
            && cmd.only(&[
                "no-interactive",
                "json",
                "run-at-load",
                "no-run-at-load",
                "gui-only",
                "no-gui-only",
            ]))
        || (clearing && cmd.flag("json"))
    {
        return None;
    }
    if foreground && cmd.flag("json") {
        return Some(output::usage(
            true,
            "daemon start",
            "--json cannot be used with --foreground",
        ));
    }
    let candidate = !settings::trim(&settings::var("HACK_CANDIDATE_ENTRYPOINT")?).is_empty();
    let home = settings::absolute(
        &settings::activated_cli_home()
            .ok()?
            .or_else(settings::home)?,
    )?;
    let paths = Paths::resolve(&home)?;
    let quit = QuitSignals::listen().ok()?;
    let signal = &quit.status;
    if service_command {
        if candidate {
            let error = candidate::service_message(action)?;
            return Some(candidate::refuse(
                action,
                cmd.flag("json"),
                &paths,
                signal,
                &error,
            ));
        }
        let plan = Plan::resolve(&home)?;
        if let Some((reason, message)) = plan.denial() {
            return Some(output::with_detail(
                cmd.flag("json"),
                "E_PERMISSION",
                &message,
                serde_json::json!({"reason":reason}),
            ));
        }
        return managed(&plan, cmd, &paths, signal);
    }
    if candidate
        && !clearing
        && let Err(reason) = candidate::check(&paths, starting && !foreground, signal)
    {
        return Some(candidate::refuse(
            action,
            cmd.flag("json"),
            &paths,
            signal,
            &reason,
        ));
    }
    if !candidate && !clearing && !foreground {
        let plan = Plan::resolve(&home)?;
        let pid = status::read_pid(&paths.root);
        let service = plan
            .clone()
            .observe(pid, pid.is_some_and(status::running), signal);
        if service
            .service
            .as_ref()
            .is_some_and(|s| s.requires_manager())
        {
            return managed(&plan, cmd, &paths, signal);
        }
    }
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    let mut trace = Trace::default();
    let result = match action {
        "clear" => clear(&paths, signal).map_err(str::to_owned),
        "stop" => stop(&paths, &mut trace, signal).map_err(str::to_owned),
        "start" | "restart" => {
            launch::start(&paths, &mut trace, signal, foreground, action == "restart")
        }
        _ => return None,
    };
    let result = result.as_ref().cloned().map_err(String::as_str);
    if foreground && result.as_deref() == Ok("") {
        return Some(Ok(ExitCode::SUCCESS));
    }
    if !foreground && let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    Some(if cmd.flag("json") {
        trace.show(action, result, &paths, signal)
    } else {
        text(result)
    })
}
