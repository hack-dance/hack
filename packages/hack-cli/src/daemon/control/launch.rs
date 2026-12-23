use super::{
    Api, Paths, Trace, clear, server,
    state::{CHANGED, Checked, State},
    status, terminate,
};
use crate::{
    output,
    process::{self, interrupted_exit},
    project::registry,
    settings,
};
use hack_runtime_core::provider::DaemonProcess;
use std::{
    process::Stdio,
    sync::{Arc, atomic::AtomicUsize},
    thread,
    time::{Duration, Instant},
};

const FRESH: &str = "HACK_DAEMON_FRESH_START";
const FAILED: &str = "Unable to verify the selected hackd after launch | Check: hack daemon logs";

fn skip_notice(paths: &Paths) {
    if let Some(root) = paths.root.parent()
        && let Some(data) = registry::read(&root.join("projects.json"))
        && registry::entries(&data).any(|(row, _)| !row["autostart"].is_null())
    {
        output::diagnostic(
            "INFO: This manual daemon launch did not run the login autostart pass. Run it intentionally with: hack autostart run --no-interactive",
        );
    }
}

pub(super) fn detached(paths: &Paths, signal: &AtomicUsize) -> Checked<u32> {
    let active = Paths::resolve(paths.root.parent().ok_or(CHANGED)?).ok_or(CHANGED)?;
    if paths.socket != active.socket || interrupted_exit(signal).is_some() {
        return Err(CHANGED);
    }
    State::read(&active)?.require_vacant()?;
    if interrupted_exit(signal).is_some() {
        return Err(CHANGED);
    }
    let exe = super::candidate::executable().ok_or(FAILED)?;
    let mut cmd = process::tool(exe.to_str().ok_or(FAILED)?);
    cmd.args(["daemon", "start", "--foreground"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env(FRESH, "1")
        .env_remove("HACK_DAEMON_RECONCILE_ONLY")
        .env_remove("HACK_DAEMON_SERVICE_READ_ONLY")
        .env_remove("HACK_DAEMON_LOGIN_SERVICE");
    process::session(&mut cmd);
    let mut child = cmd.spawn().map_err(|_| FAILED)?;
    let pid = i64::from(child.id());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if child.try_wait().map_err(|_| FAILED)?.is_some() {
            return Err(FAILED);
        }
        if Instant::now() >= deadline || interrupted_exit(signal).is_some() {
            break;
        }
        if status::read_pid(&paths.root) == Some(pid)
            && paths.can_probe()
            && Api::owned(paths, pid as u32, signal).compatible()
            && let Ok(state) = State::read(paths)
            && state.pid == Some(pid)
            && matches!(
                DaemonProcess::capture(pid as i32, &state.sockets),
                Ok(Some(_))
            )
            && state.check(false).is_ok()
            && interrupted_exit(signal).is_none()
        {
            // A waiting client may address only this verified child.
            return Ok(child.id());
        }
        thread::sleep(Duration::from_millis(50));
    }
    // No successful handoff. This is still our unreaped child.
    process::terminate(&child);
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until && matches!(child.try_wait(), Ok(None)) {
        thread::sleep(Duration::from_millis(40));
    }
    if matches!(child.try_wait(), Ok(None)) {
        let _ = child.kill();
        let _ = child.wait();
    }
    Err(FAILED)
}

pub(super) fn start(
    paths: &Paths,
    trace: &mut Trace,
    signal: &Arc<AtomicUsize>,
    foreground: bool,
    restart: bool,
) -> Checked<String> {
    let state = State::read(paths)?;
    if foreground && settings::var(FRESH).is_some_and(|v| v == "1") {
        state.require_vacant()?;
        if interrupted_exit(signal).is_some() {
            return Err(FAILED);
        }
        // Endpoint::bind creates the pid file exclusively. This child
        // must never run the normal foreground cleanup on newer state.
        return server::foreground(paths, signal);
    }
    let mut replaced = false;
    let live = state.pid.filter(|p| status::running(*p));
    let reconcile = !foreground
        && !restart
        && settings::var("HACK_DAEMON_RECONCILE_ONLY").is_some_and(|v| v.trim() == "1");
    if reconcile && (live.is_none() || !paths.can_probe()) {
        return Ok("hackd is not running; nothing to bring up to date".into());
    }
    if let Some(pid) = live {
        let capture = if reconcile {
            DaemonProcess::capture_installation
        } else {
            DaemonProcess::capture
        };
        let owner =
            capture(pid.try_into().map_err(|_| CHANGED)?, &state.sockets).map_err(|_| CHANGED)?;
        if let Some(owner) = owner {
            let api = Api::owned(paths, pid as u32, signal);
            if reconcile && (!api.ok || api.pid != Some(pid) || api.version.is_none()) {
                return Err(CHANGED);
            }
            if super::candidate::active() && !api.compatible() {
                return Err(CHANGED);
            }
            if api.reachable && !api.compatible() {
                trace.stale.push("version-mismatch");
            } else if !restart {
                return Ok(format!("hackd already running (pid {pid})"));
            }
            terminate(paths, &state, &owner, pid as i32, signal)?;
            state.cleanup(false)?;
            replaced = true;
        } else if reconcile {
            return Ok("hackd is not running; nothing to bring up to date".into());
        } else {
            state.cleanup(true)?;
        }
    } else {
        state.check(false)?;
    }
    if interrupted_exit(signal).is_some() {
        return Err(FAILED);
    }
    if !replaced {
        clear(paths, signal)?;
    }
    let active = Paths::resolve(paths.root.parent().ok_or(CHANGED)?).ok_or(CHANGED)?;
    if interrupted_exit(signal).is_some() {
        return Err(FAILED);
    }
    if !foreground || !server::login::enabled() {
        skip_notice(&active);
    }
    if foreground {
        return server::foreground(&active, signal);
    }
    detached(&active, signal)?;
    trace.action = if restart || replaced {
        "restarted"
    } else {
        "started"
    };
    Ok("hackd started".into())
}
