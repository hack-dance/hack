//! Compose log snapshots and follow streams. Validate all selection and backend choices
//! before printing a notice or spawning Docker. A stream is never replayed.
mod group;
pub(super) use group::Groups;
pub(super) use reader::{Lines, saved};
pub(super) mod lifecycle;
mod reader;
mod records;
pub(super) use records::rewrite;
mod window;
use window::Window;

use super::{
    Error, freshness,
    ownership::LogCheck,
    target::{self, Selection},
};
use crate::{
    cli::{Invocation, finite_number},
    host::Program,
    inputs,
    output::{self, stream},
    process::{QuitSignals, interrupted_exit},
    project::Project,
    settings,
};
use indexmap::IndexSet;
use lifecycle::{Route, Tail};
use records::Records;
use serde_json::Value;
use std::{
    env,
    io::{self, IsTerminal},
    process::{Command, ExitCode},
    sync::atomic::AtomicUsize,
};

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Plain,
    Pretty(bool),
    Json,
}

const NO_DOCKER: &str = "Docker was not found on the launcher's absolute PATH.";

// An explicit --compose bypasses Loki. Implicit reads can fall back
// to Loki on a driver error even if the project's first choice is Compose.
fn logging_off() -> Option<()> {
    if env::var_os("HACK_LOKI_URL").is_some() {
        return None;
    }
    if let Some(text) = inputs::global_document(None)? {
        let doc: Value = serde_json::from_str(&text).ok()?;
        if let Some(setting) = doc.pointer("/logging/enabled") {
            return (setting == false || setting == "false").then_some(());
        }
    }
    inputs::absent(&settings::home()?.join("logging")).then_some(())
}

fn csv(value: &str) -> impl Iterator<Item = &str> {
    value
        .split(',')
        .map(settings::trim)
        .filter(|v| !v.is_empty())
}

enum Refusal {
    Usage(&'static str),
    LoggingOff,
    Target(Error),
    Unavailable,
}

fn options(cmd: &Invocation) -> Result<Option<usize>, &'static str> {
    if (cmd.flag("compose") || cmd.value("expect-compose-project").is_some())
        && (cmd.flag("loki")
            || ["since", "until", "query"]
                .iter()
                .any(|key| cmd.value(key).is_some()))
    {
        return Err("Cannot combine --compose with --loki/--query/--since/--until.");
    }
    let mut limit = None;
    if let Some(n) = cmd.value("max-line-bytes").and_then(finite_number) {
        if !cmd.flag("json") {
            return Err("--max-line-bytes requires --json.");
        }
        if !(1.0..=1048576.0).contains(&n) || n.fract() != 0.0 {
            return Err("--max-line-bytes requires a whole number from 1 to 1048576.");
        }
        limit = Some(n as usize);
    }
    if cmd.flag("json") && cmd.flag("pretty") {
        return Err("Cannot combine --json with --pretty.");
    }
    Ok(limit)
}

struct Request<'a> {
    selection: Selection,
    records: Records,
    services: Vec<&'a str>,
    format: Format,
    docker: Option<Command>,
    companion: Option<Tail>,
    fallback: bool,
}

impl Records {
    fn command(
        &self,
        cmd: &Invocation,
        selection: &Selection,
        signal: &AtomicUsize,
        services: &[&str],
        count: f64,
    ) -> Option<Command> {
        let mut docker = selection.client(signal).transport()?;
        docker.args(["compose", "-p", &self.project]);
        let profiles: IndexSet<_> = csv(cmd.value("profile").unwrap_or_default()).collect();
        if profiles.is_empty() {
            let ambient = settings::var("COMPOSE_PROFILES")?;
            for name in csv(selection
                .globals
                .get("COMPOSE_PROFILES")
                .unwrap_or(&ambient))
            {
                docker.args(["--profile", name]);
            }
        } else {
            for name in profiles {
                docker.args(["--profile", name]);
            }
        }
        docker.arg("logs");
        if self.follow {
            docker.arg("-f");
        }
        docker.args([
            "--tail",
            ryu_js::Buffer::new().format(count),
            "--timestamps",
            "--no-color",
        ]);
        self.window.args(&mut docker);
        docker.args(services);
        Some(docker)
    }
}

impl<'a> Request<'a> {
    fn prepare(cmd: &'a Invocation, signal: &AtomicUsize) -> Option<Result<Self, Refusal>> {
        if !cmd.only(&[
            "path",
            "project",
            "expect-compose-project",
            "branch",
            "profile",
            "services",
            "@service",
            "tail",
            "follow",
            "no-follow",
            "no-interactive",
            "compose",
            "pretty",
            "json",
            "max-line-bytes",
            "since",
            "until",
            "loki",
            "query",
        ]) || settings::var("HACK_AUTOSTART_LOGIN")? == "1"
            || (cmd.value("project").is_some() && settings::pending_candidate())
        {
            return None;
        }
        let follow = cmd.flag("follow")
            || (io::stdout().is_terminal()
                && !cmd.flag("no-follow")
                && !cmd.flag("no-interactive")
                && !settings::non_interactive()?);
        let pinned = cmd.value("expect-compose-project").is_some();
        // The full handler validates conflicting flags before comparing
        // the desktop key. Do not let a stale key mask an earlier error.
        if pinned && options(cmd).is_err() {
            return None;
        }
        let project = Project::select(cmd).ok()?;
        let mut selection = match Selection::prepare(cmd, project, signal)? {
            Ok(value) => value,
            Err(error) => return Some(Err(Refusal::Target(error))),
        };
        if let Err(error) = selection.plan_delivery(cmd, signal) {
            return Some(Err(Refusal::Target(error)));
        }
        let refuse = |reason| {
            selection.recheck(cmd, signal)?;
            selection.instance.notice();
            Some(Err(reason))
        };
        let max = match options(cmd) {
            Ok(value) => value,
            Err(message) => return refuse(Refusal::Usage(message)),
        };
        let window = match Window::parse(cmd, follow)? {
            Ok(value) => value,
            Err(message) => return refuse(Refusal::Usage(message)),
        };
        let fallback = !pinned && !cmd.flag("compose");
        if fallback {
            logging_off()?;
        }
        if cmd.flag("loki") || cmd.value("query").is_some() {
            if matches!(
                settings::var("HACK_EXECUTION_MODE")?
                    .to_ascii_lowercase()
                    .as_str(),
                "slim" | "codex"
            ) {
                return None;
            }
            logging_off()?;
            return refuse(Refusal::LoggingOff);
        }
        let project = selection.log_project()?;
        let branch = selection.instance.branch.clone();
        let format = if cmd.flag("json") {
            Format::Json
        } else if cmd.flag("pretty") {
            Format::Pretty(settings::color()?)
        } else {
            Format::Plain
        };
        let mut names: IndexSet<_> = csv(cmd.value("services").unwrap_or_default()).collect();
        if let Some(service) = cmd
            .value("@service")
            .map(settings::trim)
            .filter(|s| !s.is_empty())
        {
            names.insert(service);
        }
        let services: Vec<_> = names.into_iter().collect();
        if services
            .iter()
            .any(|name| name.starts_with('-') || (pinned && !freshness::service_name(name)))
        {
            return None;
        }
        let count = cmd.value("tail").and_then(finite_number).unwrap_or(200.);
        let route = Route::select(&selection, &project, &services, follow, pinned)?;
        let check = if pinned {
            Some(LogCheck::prepare(&selection, &project, signal)?)
        } else {
            None
        };
        let companion = route.open(&selection, count, signal)?;
        let records = Records {
            project,
            branch,
            max,
            window,
            follow,
        };
        let docker = match &route.docker {
            Some(names) => {
                let command = records.command(cmd, &selection, signal, names, count)?;
                Program::isolated(&command)
            }
            None => None,
        };
        let recheck = || {
            selection.recheck(cmd, signal)?;
            if fallback {
                logging_off()?;
            }
            if Route::select(&selection, &records.project, &services, follow, pinned)? != route {
                return None;
            }
            if let Some(tail) = &companion {
                tail.check(&selection.project)?;
            }
            Some(())
        };
        recheck()?;
        if route.docker.is_some() && docker.is_none() {
            return refuse(Refusal::Unavailable);
        }
        selection.instance.notice();
        // No transfer is possible after the first daemon or ownership read.
        if let Some(mut check) = check {
            let verified = check
                .verify(&selection, &services, signal)
                .and_then(|()| recheck().ok_or(Error::compose(target::CHANGED)));
            if let Err(error) = verified {
                return Some(Err(Refusal::Target(error)));
            }
        }
        Some(Ok(Self {
            selection,
            records,
            services,
            format,
            docker,
            companion,
            fallback,
        }))
    }

    fn run(self, signal: &AtomicUsize) -> io::Result<ExitCode> {
        let result = reader::run(self, signal);
        if let Some(code) = interrupted_exit(signal) {
            return Ok(code);
        }
        match result {
            Err(e) if e.kind() != io::ErrorKind::BrokenPipe => {
                stream::line(
                    io::stderr(),
                    "ERROR: E_COMPOSE_FAILED: Could not read the complete Docker Compose log stream.",
                    signal,
                )?;
                Ok(ExitCode::FAILURE)
            }
            other => other,
        }
    }
}

pub fn read(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    let request = Request::prepare(cmd, signal);
    if let Some(code) = interrupted_exit(signal) {
        return Some(Ok(code));
    }
    Some(match request? {
        Ok(snapshot) => snapshot.run(signal),
        Err(Refusal::Target(error)) => error.show(cmd.flag("json"), "logs", signal),
        Err(Refusal::Usage(message)) => output::usage(cmd.flag("json"), "logs", message),
        Err(Refusal::Unavailable) => {
            output::failure(cmd.flag("json"), "E_DOCKER_UNAVAILABLE", NO_DOCKER)
        }
        Err(Refusal::LoggingOff) => output::failure(
            cmd.flag("json"),
            "E_LOGGING_OFF",
            "Loki-backed logs (--loki, --query) cannot run: the global logging stack (Loki, Alloy, Grafana) is off. Turn it on with: hack global up --logging. Plain `hack logs` (with or without --since/--until) reads container logs without it.",
        ),
    })
}
