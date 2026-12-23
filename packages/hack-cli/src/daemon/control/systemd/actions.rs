//! Return to the dispatcher only before a mutation. Every systemctl action
//! has its own precondition and a postcondition on the manager and socket.
use super::direct::Direct;
use super::{Outcome, Paths, Plan, Trace, UNIT, loaded::Loaded, query, unit::Unit};
use crate::{inputs, process::interrupted_exit, settings};
use std::{
    sync::atomic::AtomicUsize,
    thread,
    time::{Duration, Instant},
};

const CHANGED: &str = "The hackd service or its owner changed. Inspect systemctl --user status hackd.service and run hack daemon status.";
const READY: &str = "hackd did not report ready yet | Check: hack daemon status, journalctl --user -u hackd.service";

fn command(args: &[&str], signal: &AtomicUsize) -> Result<(), String> {
    if interrupted_exit(signal).is_some() {
        return Err(CHANGED.into());
    }
    let (code, _, _) = query(args, signal);
    if code != 0 {
        return Err(format!(
            "systemctl {} failed (exit code {code}) | Check: journalctl --user -u hackd.service",
            args.join(" ")
        ));
    }
    Ok(())
}

struct Session<'a> {
    unit: Unit<'a>,
    paths: &'a Paths,
    before: Loaded,
    direct: Option<Direct>,
    trace: &'a mut Trace,
}
impl Session<'_> {
    fn consistent(&self, expected: Option<i64>) -> Result<Loaded, String> {
        let unit = &self.unit;
        unit.check().ok_or(CHANGED)?;
        let current = Loaded::read(unit, self.paths).ok_or(CHANGED)?;
        if current.pid != expected {
            return Err(CHANGED.into());
        }
        if let Some(direct) = &self.direct {
            direct.check(self.paths, unit.signal).ok_or(CHANGED)?
        } else {
            current.owns(self.paths, unit.signal).ok_or(CHANGED)?;
        }
        unit.unchanged().ok_or(CHANGED)?;
        Ok(current)
    }
    fn action(&self, args: &[&str]) -> Result<(), String> {
        command(args, self.unit.signal)
    }
    fn install(&mut self) -> Outcome {
        let prior = self.before.pid;
        self.consistent(prior)?;
        if self.unit.previous.is_none() {
            self.unit.create().ok_or(CHANGED)?;
            self.trace.action = "installed";
            self.action(&["--user", "daemon-reload"])?;
        }
        self.consistent(prior)?;
        self.action(&["--user", "enable", UNIT])?;
        if !self.consistent(prior)?.enabled {
            return Err(CHANGED.into());
        }
        if let Some(direct) = self.direct.take() {
            direct.stop(self.paths, self.unit.signal).ok_or(CHANGED)?;
        }
        self.activate("install")?;
        Ok("hackd running under systemd".into())
    }
    fn activate(&mut self, action: &str) -> Outcome {
        let prior = self.before.pid;
        if self.consistent(prior)?.failed {
            self.action(&["--user", "reset-failed", UNIT])?;
            self.consistent(prior)?;
        }
        let restart = action == "restart";
        if prior.is_some() && !restart {
            return Ok("hackd already running (systemd)".into());
        }
        let verb = if restart { "restart" } else { "start" };
        self.action(&["--user", verb, UNIT])?;
        let until = Instant::now() + Duration::from_secs(8);
        while Instant::now() < until && interrupted_exit(self.unit.signal).is_none() {
            if let Some(pid) = super::status::read_pid(&self.paths.root)
                && Some(pid) != prior
                && super::status::running(pid)
                && let Some(current) = Loaded::read(&self.unit, self.paths)
                && current.pid == Some(pid)
                && current.owns(self.paths, self.unit.signal).is_some()
            {
                self.unit.unchanged().ok_or(CHANGED)?;
                if action != "install" {
                    self.trace.action = if restart { "restarted" } else { "started" }
                }
                return Ok(format!("hackd {verb}ed (systemd)"));
            }
            thread::sleep(Duration::from_millis(75))
        }
        Err(READY.into())
    }
    fn stop(&mut self, remove: bool) -> Outcome {
        self.consistent(self.before.pid)?;
        if remove {
            self.action(&["--user", "disable", "--now", UNIT])?;
        } else {
            self.action(&["--user", "stop", UNIT])?;
        }
        let stopped = self.consistent(None)?;
        if !remove {
            self.trace.action = "stopped";
            return Ok("hackd stopped (systemd)".into());
        }
        if stopped.enabled {
            return Err(CHANGED.into());
        }
        self.unit.remove().ok_or(CHANGED)?;
        self.action(&["--user", "daemon-reload"])?;
        Ok("hackd.service stopped, disabled and removed".into())
    }
}

pub(super) fn run(
    plan: &Plan,
    paths: &Paths,
    signal: &AtomicUsize,
    trace: &mut Trace,
    action: &str,
) -> Option<Outcome> {
    if !inputs::absent(&paths.root.join("hackd.service.restart-pending"))
        || settings::var("HACK_DAEMON_SERVICE_READ_ONLY")?.trim() == "1"
        || settings::var("HACK_DAEMON_RECONCILE_ONLY")?.trim() == "1"
    {
        return None;
    }
    let unit = Unit::expected(plan, signal)?;
    if unit.previous.is_none() && action != "install" {
        return None;
    }
    let before = Loaded::read(&unit, paths)?;
    let direct = if action == "install" && before.pid.is_none() {
        Direct::capture(paths, signal)?
    } else {
        None
    };
    if direct.is_none() {
        before.owns(paths, signal)?;
    }
    trace.manager = "systemd";
    let mut session = Session {
        unit,
        paths,
        before,
        direct,
        trace,
    };
    Some(match action {
        "install" => session.install(),
        "start" | "restart" => session.activate(action),
        "stop" | "uninstall" => session.stop(action == "uninstall"),
        _ => return None,
    })
}
