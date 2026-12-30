use super::{
    api::Api,
    paths::Paths,
    service::{Launchd, Observation, Plan, Service},
};
use crate::{
    cli::VERSION,
    host::Program,
    output,
    process::{self, Task, interrupted_exit},
    settings,
};
use serde::Serialize;
use std::{io, path::Path, process::ExitCode, sync::atomic::AtomicUsize, time::Duration};

// The candidate control path refuses to signal an incompatible daemon.
// No command using the selected launcher alone can replace that owner.
const OWNER_STOP: &str = "Use the Hack installation that started hackd to run `daemon stop`. Then run `daemon start` with this preview.";

pub(super) fn read_pid(root: &Path) -> Option<i64> {
    let contents = settings::read_regular(&root.join("hackd.pid"), 4096).ok()?;
    let value = settings::trim(std::str::from_utf8(&contents).ok()?);
    let word = value.strip_prefix('+').unwrap_or(value);
    let digits = word.bytes().take_while(u8::is_ascii_digit).count();
    word[..digits]
        .parse()
        .ok()
        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
}

pub(super) fn running(pid: i64) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    // The PID file grants no signaling authority. kill(pid, 0) checks only
    // existence and permissions. Never let a malformed PID name a group.
    if pid <= 0 || unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    if let Ok(stat) = std::fs::read(format!("/proc/{pid}/stat"))
        && stat
            .rsplit(|b| *b == b')')
            .next()
            .is_some_and(|tail| tail.starts_with(b" Z "))
    {
        return false;
    }
    true
}

#[derive(Serialize)]
struct Report<'a> {
    status: &'static str,
    running: bool,
    api_ok: bool,
    api_reachable: bool,
    api_compatible: bool,
    version: Option<String>,
    cli_version: &'static str,
    process_running: bool,
    stale: bool,
    stale_reason: Option<&'static str>,
    issue: Option<&'static str>,
    next_step: Option<&'static str>,
    start_refusal: Option<&'a str>,
    pid: Option<i64>,
    socket_path: &'a Path,
    socket_exists: bool,
    log_path: std::path::PathBuf,
    log_exists: bool,
    managed_by: Option<&'static str>,
    service: Option<&'a Service>,
    launchd: Option<&'a Launchd>,
}

fn docker_hint(signal: &AtomicUsize) -> Option<&'static str> {
    let docker = Program::on_path("docker");
    if docker.is_some()
        && Task::capture(
            process::tool("docker").arg("info"),
            &[],
            signal,
            Duration::from_secs(4),
        )
        .is_ok_and(|o| o.status.success())
    {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        if Path::new("/Applications/Docker.app").exists() {
            return Some("Start Docker Desktop");
        }
        if Path::new("/Applications/OrbStack.app").exists() {
            return Some("Start OrbStack");
        }
    }
    #[cfg(target_os = "linux")]
    if docker.is_some() && Program::on_path("systemctl").is_some() {
        return Some("Start the Docker system service");
    }
    Some("Start Docker")
}

impl Report<'_> {
    fn render(&self, observed: &Observation, signal: &AtomicUsize) -> io::Result<()> {
        let pid = self
            .pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "unknown".into());
        let next = self.next_step.unwrap_or("hack daemon start");
        let message = match self.status {
            "running" => format!("hackd running (pid {pid})"),
            "starting" => format!("WARN: hackd starting (pid {pid}): API not responding yet"),
            "incompatible" if self.next_step.is_none() => {
                format!("WARN: hackd is incompatible with this preview. {OWNER_STOP}")
            }
            "incompatible" => {
                format!("WARN: hackd is running but incompatible with this CLI; run `{next}`")
            }
            "stale" => format!(
                "WARN: hackd stopped with stale local state | Run: {next} (it clears the stale pid/socket files)"
            ),
            _ => {
                let mut parts = vec!["WARN: hackd is not running".to_owned()];
                let crash = self
                    .launchd
                    .filter(|a| a.loaded)
                    .and_then(|a| a.exit_status)
                    .filter(|s| *s != 0);
                if let Some(exit) = crash {
                    parts.push(format!("launchd last exit status {exit}"));
                }
                if let Some(hint) = docker_hint(signal) {
                    parts.push(hint.into());
                }
                parts.push(format!("Run: {next}"));
                if crash.is_some() {
                    parts.push("Then check: hack daemon logs --tail 200".into());
                }
                parts.join(" | ")
            }
        };
        if interrupted_exit(signal).is_some() {
            return Ok(());
        }
        if self.api_ok {
            output::text(&message)?;
        } else {
            output::diagnostic(&message);
        }
        if matches!(self.status, "stale" | "stopped")
            && let Some(reason) = self.start_refusal
        {
            output::diagnostic(&format!("WARN: hackd cannot start: {reason}"));
        }
        observed.log(self.status)
    }
}

pub(super) fn status(
    paths: &Paths,
    plan: Plan,
    json: bool,
    signal: &AtomicUsize,
) -> io::Result<ExitCode> {
    let pid = read_pid(&paths.root);
    let alive = pid.is_some_and(running);
    let socket_exists = paths.socket.exists();
    let log_path = paths.root.join("hackd.log");
    let log_exists = log_path.exists();
    let api = Api::probe(paths, Duration::from_millis(500), signal);
    let seen = plan.observe(pid, alive, signal);
    if let Some(code) = interrupted_exit(signal) {
        return Ok(code);
    }
    let ok = api.compatible();
    let needs_owner = !ok && api.reachable && super::control::candidate_run();
    let (status, issue, step) = if ok {
        ("running", None, None)
    } else if needs_owner {
        ("incompatible", Some("incompatible"), None)
    } else if api.reachable {
        let command = if seen.requires_install {
            "hack daemon install"
        } else {
            "hack daemon restart"
        };
        ("incompatible", Some("incompatible"), Some(command))
    } else if alive {
        ("starting", None, Some("hack daemon logs"))
    } else if pid.is_some() || socket_exists {
        ("stale", Some("stale_state"), Some("hack daemon start"))
    } else {
        let command = if seen.launchd.as_ref().is_some_and(|s| s.loaded) {
            "hack daemon restart"
        } else {
            "hack daemon start"
        };
        ("stopped", None, Some(command))
    };
    let stale = status == "stale";
    let report = Report {
        status,
        running: alive,
        api_ok: ok,
        api_reachable: api.reachable,
        api_compatible: ok,
        version: api.version,
        cli_version: VERSION,
        process_running: alive,
        stale,
        stale_reason: stale.then_some(if pid.is_some() {
            "pid_not_running"
        } else {
            "socket_only"
        }),
        issue,
        next_step: step,
        start_refusal: if ok {
            None
        } else if needs_owner {
            Some(OWNER_STOP)
        } else {
            paths.refusal.as_deref()
        },
        pid,
        socket_path: &paths.socket,
        socket_exists,
        log_path,
        log_exists,
        managed_by: seen
            .service
            .as_ref()
            .filter(|s| s.owns_daemon)
            .map(|s| s.manager),
        service: seen.service.as_ref(),
        launchd: seen.launchd.as_ref(),
    };
    if json {
        output::json(report)?;
    } else {
        report.render(&seen, signal)?;
    }
    Ok(interrupted_exit(signal).unwrap_or(if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }))
}
