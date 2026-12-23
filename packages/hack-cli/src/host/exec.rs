//! An argv invocation and an explicit login-shell command share project
//! selection, diagnostics and cancellation. All handoffs precede spawn.
use super::{
    events::Events, foreground::Foreground, observe::Launch, program::Program, record::Lifetime,
    wait::Job,
};
use crate::{
    cli::Invocation,
    config::HostEnv,
    output,
    process::{QuitSignals, interrupted_exit},
    settings,
    terminal::{Device, Restore},
};
use signal_hook::consts::signal::{SIGCHLD, SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP};
use std::{
    io::{self, IsTerminal},
    path::Path,
    process::ExitCode,
};

struct Request<'a> {
    command: Vec<&'a str>,
    lifetime: Lifetime,
    timeout_ms: Option<f64>,
}

impl<'a> Request<'a> {
    fn read(cmd: &'a Invocation) -> Option<Self> {
        if !cmd.only(&[
            "path",
            "project",
            "env",
            "scope",
            "service",
            "target",
            "no-interactive",
            "@command",
            "shell",
            "timeout",
            "lifetime",
        ]) {
            return None;
        }
        let mut command = cmd.values("@command").collect::<Vec<_>>();
        if let Some(text) = cmd
            .value("shell")
            .map(settings::trim)
            .filter(|s| !s.is_empty())
        {
            if !command.is_empty() {
                return None;
            }
            command = vec!["/bin/sh", "-lc", text];
        }
        command.first().filter(|name| !name.is_empty())?;
        let lifetime = match cmd.value("lifetime") {
            Some("persistent") => Lifetime::Persistent,
            Some("command") | None => Lifetime::Command,
            _ => return None,
        };
        let timeout_ms = match cmd.value("timeout") {
            Some(raw) if lifetime == Lifetime::Command && !io::stdin().is_terminal() => {
                let ms = settings::trim(raw).parse::<f64>().ok()? * 1000.;
                if !ms.is_finite() || ms <= 0. || ms > i32::MAX as f64 {
                    return None;
                }
                Some(ms)
            }
            Some(_) => return None,
            None => None,
        };
        Some(Self {
            command,
            lifetime: if timeout_ms.is_some() {
                Lifetime::Bounded
            } else {
                lifetime
            },
            timeout_ms,
        })
    }
}

pub(super) fn run(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    let request = Request::read(cmd)?;
    let (device, console) = job_terminal().ok()?;
    let mut watched = vec![SIGCHLD, SIGINT, SIGHUP, SIGQUIT, SIGTERM];
    if let Some(tty) = &device {
        if !tty.ours() {
            return None;
        }
        watched.push(SIGTSTP);
    }
    let mut events = Events::listen(&watched).ok()?;
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let result = HostEnv::with_selection(cmd, exe, signal, |selected| {
        if let Some(exit) = interrupted_exit(signal) {
            return Some(Ok(exit));
        }
        if let Some(result) = selected.bundle_error(exe, signal) {
            return Some(result);
        }
        let program = request.command[0];
        let mut command = selected.child(program);
        command.args(&request.command[1..]);
        if device.is_some() || console.is_some() {
            // The compatibility supervisor sanitizes its overrides a second
            // time when sending the program to the terminal.
            for key in [
                "HACK_AUTOSTART_LOGIN",
                "HACK_AUTOSTART_PROJECT_ID",
                "HACK_DAEMON_LOGIN_SERVICE",
            ] {
                command.env_remove(key);
            }
        }
        let ready = Program::prepare(&command)?;
        let verified = selected.recheck(cmd, signal);
        if let Some(exit) = interrupted_exit(signal) {
            return Some(Ok(exit));
        }
        verified?;
        selected.warn_permissions();
        let fail = || output::failure(false, "E_UNEXPECTED", "Unable to start the host command.");
        let terminal = if let Some(device) = device {
            let prepared = Foreground::prepare(device, exe, &mut events);
            if let Some(exit) = interrupted_exit(signal) {
                return Some(Ok(exit));
            }
            let Ok(mut tty) = prepared else {
                return Some(fail());
            };
            let current = selected.recheck(cmd, signal);
            if let Some(exit) = interrupted_exit(signal) {
                return Some(Ok(exit));
            }
            if current.is_none() || tty.enter().is_err() {
                return Some(fail());
            }
            Some(tty)
        } else {
            None
        };
        let group = terminal.as_ref().map(Foreground::group);
        if let Some(exit) = interrupted_exit(signal) {
            return Some(Ok(exit));
        }
        let child = match ready.spawn(group) {
            Ok(child) => child,
            Err(_) => {
                drop(terminal);
                return Some(fail());
            }
        };
        let pid = child.id();
        let job = Job::new(child, terminal, events, request.timeout_ms);
        let observation = Launch {
            env: &selected,
            program,
            child: pid,
            group: group.map_or(pid, |p| p as u32),
            lifetime: request.lifetime,
            timeout_ms: request.timeout_ms,
        };
        Some(Ok(ExitCode::from(observation.run(move || job.finish()))))
    });
    // The job owns the exit code once it starts. A second signal asks it
    // to escalate, but cannot replace its first cancellation or the exit
    // already saved in the host receipt. Only use the outer listener when
    // interrupted resolution would otherwise transfer the request.
    result.or_else(|| interrupted_exit(signal).map(Ok))
}

fn job_terminal() -> io::Result<(Option<Device>, Option<Restore>)> {
    let Some(tty) = Device::open()? else {
        return Ok((None, None));
    };
    if tty.detached_console() {
        return Ok((None, Some(Restore::console(tty)?)));
    }
    Ok((Some(tty), None))
}

/// Run a client with inherited streams and a private foreground job.
/// The caller owns any durable lease and must still be able to validate
/// it after terminal ownership changes and before the first exec.
pub(crate) fn client(
    command: &std::process::Command,
    exe: &Path,
    timeout: Option<std::time::Duration>,
    valid: impl Fn() -> Option<()>,
) -> Option<u8> {
    let (device, _console) = job_terminal().ok()?;
    let mut watched = vec![SIGCHLD, SIGINT, SIGHUP, SIGQUIT, SIGTERM];
    if let Some(tty) = &device {
        if !tty.ours() {
            return None;
        }
        watched.push(SIGTSTP);
    }
    let mut events = Events::listen(&watched).ok()?;
    let ready = Program::prepare(command)?;
    valid()?;
    let terminal = if let Some(device) = device {
        let mut tty = Foreground::prepare(device, exe, &mut events).ok()?;
        valid()?;
        tty.restore_on_success();
        tty.enter().ok()?;
        Some(tty)
    } else {
        None
    };
    valid()?;
    let child = ready.spawn(terminal.as_ref().map(Foreground::group)).ok()?;
    let job = Job::new(
        child,
        terminal,
        events,
        timeout.map(|t| t.as_millis() as f64),
    );
    Some(job.finish().code)
}
