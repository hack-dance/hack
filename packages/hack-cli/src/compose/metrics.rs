//! One sample for the JSON, text and interactive usage reports.
mod report;
mod stats;
mod view;
mod watch;
use super::{Compose, inventory, resource, resources::Engine, target};
use crate::host::usage::{Sources, Usage};
use crate::{
    cli::Invocation,
    output::{self, stream},
    process::{QuitSignals, interrupted_exit},
    project::{self, Project},
    settings,
};
use serde_json::{Value, json};
use std::{io, process::ExitCode};

fn validate(cmd: &Invocation) -> Option<&'static str> {
    let by = cmd.flag("by-service");
    if cmd.flag("watch") && cmd.flag("json") {
        return Some("--json is not supported with --watch.");
    }
    if by {
        if !cmd.flag("json") {
            return Some("--by-service requires --json.");
        }
        if cmd.value("path").is_some() && cmd.value("project").is_some() {
            return Some("Use either --path or --project (not both).");
        }
        if cmd.flag("details") || cmd.flag("include-global") || cmd.flag("no-host") {
            return Some(
                "--by-service does not combine with --details, --include-global or --no-host.",
            );
        }
    } else if cmd.value("path").is_some() {
        return Some("--path is supported only with --by-service.");
    }
    None
}

pub fn usage(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "project",
        "path",
        "by-service",
        "details",
        "include-global",
        "watch",
        "interval",
        "no-host",
        "json",
        "no-interactive",
    ]) {
        return None;
    }
    if let Some(msg) = validate(cmd) {
        return Some(output::usage(cmd.flag("json"), "usage", msg));
    }
    let filter = if cmd.flag("by-service") {
        let project = match Project::select(cmd) {
            Ok(project) => project,
            Err(err) if err.starts_with("No Hack project") => {
                return Some(output::failure(
                    true,
                    "E_PROJECT_NOT_FOUND",
                    "No .hack/ (or legacy .dev/) found. Run: hack init",
                ));
            }
            Err(err) if err.starts_with("Unknown project") => {
                let description = project::unknown_project(cmd.value("project")?)?;
                return Some(output::usage(true, "usage", &description));
            }
            Err(err) if err.starts_with("Invalid --project") => {
                return Some(output::usage(true, "usage", err));
            }
            Err(_) => return None,
        };
        Some(Compose::read(&project, target::start(cmd, &project))?.name)
    } else {
        cmd.value("project").and_then(project::slug)
    };
    let sources = if cmd.flag("no-host") || cmd.flag("by-service") {
        None
    } else {
        Some(Sources::open()?)
    };
    let signals = QuitSignals::listen().ok()?;
    let engine = Engine::new(&signals.status)?;
    if cmd.flag("watch") {
        return Some(watch::run(cmd, &engine, filter.as_deref(), sources));
    }
    Some(run(
        cmd,
        &engine,
        filter.as_deref(),
        sources,
        settings::color()?,
    ))
}

#[derive(Default)]
struct Snapshot {
    report: report::Report,
    host: Usage,
    runtime: Option<String>,
    error: Option<String>,
}
impl Snapshot {
    fn read(
        engine: &Engine<'_>,
        cmd: &Invocation,
        filter: Option<&str>,
        sources: Option<Sources>,
    ) -> Self {
        let mut snapshot = Self::default();
        let projects = inventory::samples(engine, cmd.flag("include-global"));
        if let Some(sources) = sources {
            snapshot.host =
                sources.sample(engine.signal, |project| report::matches(project, filter));
        }
        match projects {
            Err(error) => snapshot.runtime = Some(error),
            Ok(projects) => match report::sample(engine, &projects, filter, cmd.flag("details")) {
                Ok(report) => snapshot.report = report,
                Err(error) => snapshot.error = Some(error),
            },
        }
        snapshot
    }
    fn document(&self, details: bool) -> Value {
        let mut data = json!({});
        let empty = self.report.projects.is_empty() && self.host.rows.is_empty();
        if details && !empty && self.error.is_none() && self.runtime.is_none() {
            data["containers"] = json!(self.report.containers);
            data["sampledAtUnixMs"] = json!(self.report.sampled);
        }
        data["projects"] = json!(self.report.projects);
        data["total"] = if empty {
            Value::Null
        } else {
            json!(self.report.total)
        };
        data["host"] = json!(self.host.rows);
        data["host_total"] = json!(self.host.total);
        if let Some(msg) = &self.error {
            data["error"] = json!(msg);
        } else if empty && self.runtime.is_none() {
            data["warning"] = json!("no_usage_samples");
        }
        data["runtime_ok"] = json!(self.runtime.is_none());
        data["runtime_error"] = json!(self.runtime);
        data
    }
}

fn run(
    cmd: &Invocation,
    engine: &Engine<'_>,
    filter: Option<&str>,
    sources: Option<Sources>,
    color: bool,
) -> io::Result<ExitCode> {
    let signal = engine.signal;
    let snapshot = Snapshot::read(engine, cmd, filter, sources);
    if let Some(code) = interrupted_exit(signal) {
        return Ok(code);
    }
    if cmd.flag("by-service") {
        let failure = |msg: &str| stream::failure("E_DOCKER_UNAVAILABLE", msg, None::<()>, signal);
        if let Some(msg) = snapshot.runtime {
            return failure(&msg);
        }
        if let Some(msg) = snapshot.error {
            return failure(&format!("Container usage could not be read: {msg}"));
        }
        return stream::result(
            json!({"schema":"hack.usage.by-service.v1","project":filter,"backend":"compose","services":snapshot.report.services}),
            signal,
        );
    }
    let status = if cmd.flag("json") {
        stream::json(snapshot.document(cmd.flag("details")), signal)?
    } else {
        stream::write(signal, |out| snapshot.text(out, color, cmd.flag("details")))?
    };
    Ok(
        if status == ExitCode::SUCCESS && (snapshot.error.is_some() || snapshot.runtime.is_some()) {
            ExitCode::FAILURE
        } else {
            status
        },
    )
}
