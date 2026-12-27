mod replacement;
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
pub(super) use replacement::prepare;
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

pub(super) fn detached(
    paths: &Paths,
    signal: &AtomicUsize,
    service_path: Option<&str>,
) -> Checked<u32> {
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
    // Both the tool boundary and hack-v5 clear the pending selection. Give
    // the foreground child the same concrete homes the parent will probe.
    if settings::pending_candidate() {
        crate::native::lifecycle_child(&mut cmd).ok_or(CHANGED)?;
    }
    if let Some(path) = service_path {
        if !replacement::unchanged(&exe, path, signal) {
            return Err(
                "The service PATH or executable changed after shutdown. Check the installation before starting hackd again.",
            );
        }
        cmd.env("PATH", path);
    }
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
) -> Result<String, String> {
    let state = State::read(paths)?;
    if foreground && settings::var(FRESH).is_some_and(|v| v == "1") {
        state.require_vacant()?;
        if interrupted_exit(signal).is_some() {
            return Err(FAILED.into());
        }
        // Endpoint::bind creates the pid file exclusively. This child
        // must never run the normal foreground cleanup on newer state.
        return server::foreground(paths, signal).map_err(str::to_owned);
    }
    let mut replaced = false;
    let mut service_path = None;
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
        let id = i32::try_from(pid).map_err(|_| CHANGED)?;
        let peer = match capture(id, &state.sockets) {
            Ok(owner) => owner.map(|owner| (owner, Api::owned(paths, id as u32, signal))),
            #[cfg(target_os = "linux")]
            Err(_) if !foreground && !reconcile => Some(super::installation::replaced_owner(
                paths, &state, id, signal,
            )?),
            Err(_) => return Err(CHANGED.into()),
        };
        if let Some((owner, api)) = peer {
            if reconcile && (!api.ok || api.pid != Some(pid) || api.version.is_none()) {
                return Err(CHANGED.into());
            }
            if super::candidate::active() && !api.compatible() {
                return Err(CHANGED.into());
            }
            if api.reachable && !api.compatible() {
                trace.stale.push("version-mismatch");
            } else if !restart {
                return Ok(format!("hackd already running (pid {pid})"));
            }
            if !foreground && !super::candidate::active() {
                service_path = Some(prepare(signal)?);
            }
            terminate(paths, &state, &owner, id, signal)?;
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
        return Err(FAILED.into());
    }
    if !replaced {
        clear(paths, signal)?;
    }
    let active = Paths::resolve(paths.root.parent().ok_or(CHANGED)?).ok_or(CHANGED)?;
    if interrupted_exit(signal).is_some() {
        return Err(FAILED.into());
    }
    if !foreground || !server::login::enabled() {
        skip_notice(&active);
    }
    if foreground {
        return server::foreground(&active, signal).map_err(str::to_owned);
    }
    detached(&active, signal, service_path.as_deref())?;
    trace.action = if restart || replaced {
        "restarted"
    } else {
        "started"
    };
    Ok("hackd started".into())
}
