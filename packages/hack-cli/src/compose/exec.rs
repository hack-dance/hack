//! Foreground or supervised execution in a running Compose service. Only a passive
//! selection can defer. A failed or interrupted Docker exec never replays.
mod delivery;
mod files;
use super::{
    Error, foreground, ownership, status,
    target::{self, Selection},
    usage::Update,
};
use crate::{
    cli::Invocation,
    host::Program,
    output::stream,
    process::{Inherited, QuitSignals, interrupted_exit},
};
use delivery::Delivery;
use std::{
    io::{self, IsTerminal},
    process::{Command, ExitCode},
    sync::atomic::AtomicUsize,
};

struct Exec<'a> {
    cmd: &'a Invocation,
    service: &'a str,
    selection: Selection,
    delivery: Delivery,
    name: Option<String>,
    signal: &'a AtomicUsize,
}

impl<'a> Exec<'a> {
    fn prepare(cmd: &'a Invocation, signal: &'a AtomicUsize) -> Option<Result<Self, Error>> {
        let (selection, service) = match Selection::foreground(cmd, signal)? {
            Ok(pair) => pair,
            Err(error) => return Some(Err(error)),
        };
        let delivery = match Delivery::prepare(&selection, service)? {
            Ok(delivery) => delivery,
            Err(error) => return Some(Err(error)),
        };
        let name = selection
            .target(
                &selection.client(signal),
                cmd.value("expect-compose-project"),
            )
            .ok()?
            .name;
        Some(Ok(Self {
            cmd,
            service,
            selection,
            delivery,
            name,
            signal,
        }))
    }

    fn recheck(&self) -> Option<()> {
        self.selection.recheck(self.cmd, self.signal)?;
        self.delivery.unchanged(&self.selection)
    }

    fn compose(&self) -> Command {
        let mut docker = self.selection.compose_command(
            self.cmd,
            self.signal,
            self.name.as_deref(),
            &self.delivery.files.extra,
        );
        docker.envs(&self.delivery.env);
        docker
    }

    fn program(&self) -> Option<Result<Program, String>> {
        if let (Some(requested), Some(saved)) =
            (&self.selection.requested, &self.selection.launch.selected)
            && requested != &saved.overlay
        {
            let branch = match self.cmd.value("branch") {
                Some(raw) if !raw.is_empty() => {
                    if raw.chars().any(char::is_control) {
                        return None;
                    }
                    format!(" --branch {raw}")
                }
                _ => String::new(),
            };
            let running = saved.overlay.as_deref().unwrap_or("base");
            let requested = requested.as_deref().unwrap_or("base");
            return Some(Err(format!(
                "The running stack uses env {running}, but this exec request asks for env {requested}. Omit --env to exec with the running env {running}, or restart the stack with `hack restart{branch} --env {requested}` first."
            )));
        }
        let mut docker = self.compose();
        docker.arg("exec");
        if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
            docker.arg("-T");
        }
        foreground::arguments(&mut docker, self.cmd, self.service);
        Program::prepare(&docker).map(Ok)
    }

    fn not_running(&self) -> String {
        format!(
            "Service \"{0}\" is not running. Start the stack with `hack up -d` or use `hack run {0} ...` for a one-off container.",
            self.service
        )
    }
    fn failure(&self, message: &str) -> io::Result<ExitCode> {
        stream::line(io::stderr(), message, self.signal)?;
        Ok(interrupted_exit(self.signal).unwrap_or(ExitCode::FAILURE))
    }

    fn run(
        &self,
        events: Inherited,
        program: Result<Program, String>,
        usage: Option<Update>,
        detached: Option<Box<crate::background::Plan>>,
    ) -> io::Result<ExitCode> {
        self.selection.environment.warn_permissions();
        if let Some(update) = usage {
            self.selection.record_usage(update, self.signal)?;
            if let Some(code) = interrupted_exit(self.signal) {
                return Ok(code);
            }
            // The usage attempt commits this request, even if it only
            // reported a warning. Never replay it in the other handler.
            let current = self.recheck();
            if let Some(code) = interrupted_exit(self.signal) {
                return Ok(code);
            }
            if current.is_none() {
                return Error::compose(
                    "The selected project changed before exec. Retry the command.",
                )
                .show(self.cmd.flag("json"), "exec", self.signal);
            }
        }
        let pinned = self.cmd.value("expect-compose-project").is_some();
        let client = self.selection.client(self.signal);
        if pinned {
            // Connection evidence precedes even the running-overlay error.
            if let Err(message) = self.selection.launch.verify(&client) {
                return Error::Usage(message).show(false, "exec", self.signal);
            }
            if self.recheck().is_none() {
                return Error::compose(target::CHANGED).show(false, "exec", self.signal);
            }
        }
        let program = match program {
            Ok(program) => program,
            Err(message) => {
                return Error::Usage(message).show(self.cmd.flag("json"), "exec", self.signal);
            }
        };
        if detached.is_some() {
            let mut ps = self.compose();
            ps.args(["ps", "--format", "json"]);
            let observed = status::running(&mut ps, self.service, self.signal, &self.delivery.env);
            if self.recheck().is_none() {
                return Error::compose(target::CHANGED).show(
                    self.cmd.flag("json"),
                    "exec",
                    self.signal,
                );
            }
            match observed {
                Ok(true) => (),
                Ok(false) => {
                    return Error::Usage(self.not_running()).show(
                        self.cmd.flag("json"),
                        "exec",
                        self.signal,
                    );
                }
                Err((code, msg)) => {
                    return Error::Reported(code, msg).show(
                        self.cmd.flag("json"),
                        "exec",
                        self.signal,
                    );
                }
            }
        }
        if let Some(message) = &self.delivery.warning {
            stream::line(io::stderr(), message, self.signal)?;
            if let Some(code) = interrupted_exit(self.signal) {
                return Ok(code);
            }
            if self.recheck().is_none() {
                return Error::compose(
                    "The selected project changed before exec. Retry the command.",
                )
                .show(self.cmd.flag("json"), "exec", self.signal);
            }
        }
        if let Some(code) = interrupted_exit(self.signal) {
            return Ok(code);
        }
        if pinned {
            if let Err(error) = ownership::exec(self.compose(), &client, self.service) {
                return error.show(false, "exec", self.signal);
            }
            if self.recheck().is_none() {
                return Error::compose(target::CHANGED).show(false, "exec", self.signal);
            }
            if let Some(code) = interrupted_exit(self.signal) {
                return Ok(code);
            }
        }
        if let Some(plan) = detached {
            return plan.start(self.cmd, false, self.signal, || self.recheck().is_some());
        }
        let result = program
            .into_command()
            .spawn()
            .and_then(|child| events.wait(child));
        if let Some(code) = interrupted_exit(self.signal) {
            return Ok(code);
        }
        let Ok(code) = result else {
            return self.failure("ERROR: E_UNEXPECTED: Unable to run docker compose exec.");
        };
        if code != 1 {
            return Ok(ExitCode::from(code));
        }
        let current = self.recheck();
        if let Some(code) = interrupted_exit(self.signal) {
            return Ok(code);
        }
        if current.is_none() {
            return Ok(ExitCode::FAILURE);
        }
        // Exit 1 may belong to the command itself. Only add the stopped
        // service hint when a successful, complete listing confirms it.
        let mut ps = self.compose();
        ps.args(["ps", "--format", "json"]);
        let observed = status::running(&mut ps, self.service, self.signal, &self.delivery.env);
        let current = self.recheck();
        if let Some(code) = interrupted_exit(self.signal) {
            return Ok(code);
        }
        if current.is_none() {
            return Ok(ExitCode::FAILURE);
        }
        match observed {
            Ok(true) => Ok(ExitCode::FAILURE),
            Ok(false) => Error::Usage(self.not_running()).show(false, "exec", self.signal),
            Err((code, message)) => self.failure(&format!("ERROR: {code}: {message}")),
        }
    }
}

pub fn execute(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    let events = Inherited::listen().ok()?;
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    super::target::with_environment(cmd, signal, || {
        let ready = Exec::prepare(cmd, signal);
        if let Some(code) = interrupted_exit(signal) {
            return Some(Ok(code));
        }
        let selected = match ready? {
            Ok(request) => request,
            Err(error) => return Some(error.show(cmd.flag("json"), "exec", signal)),
        };
        let program = selected.program()?;
        let usage = selected.selection.usage()?;
        let detached =
            selected
                .selection
                .detached(cmd, &selected.compose(), &selected.delivery.env)?;
        let current = selected.recheck();
        if let Some(code) = interrupted_exit(signal) {
            return Some(Ok(code));
        }
        current?;
        Some(selected.run(events, program, usage, detached))
    })
}
