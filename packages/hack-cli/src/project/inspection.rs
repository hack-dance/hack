//! Read-only project commands share the selector and active registry. Resolve
//! the complete response before writing anything, including refusal details.
mod catalog;
mod wire;
pub(crate) use wire::inspection_envelope;
mod selection;
use super::{owner, selector, target, task};
use crate::{
    cli::Invocation,
    output,
    process::{QuitSignals, interrupted_exit},
    settings,
};
pub use catalog::add_service;
pub(super) use selection::Selected;
use serde::Serialize;
use serde_json::Value;
use std::{
    io,
    path::PathBuf,
    process::ExitCode,
    sync::{LazyLock, atomic::AtomicUsize},
};

pub(super) static RULES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../inspection.json"))
        .expect("generated inspection contracts")
});

pub(crate) const ENV_USAGE: &str = "Invalid --env value. Overlay names must match ^[a-z0-9]+(-[a-z0-9]+)*$ and be at most 128 characters; use base, default or none for base layers only.";
pub(super) const CHANGED: &str = "generation_changed_during_read";

pub(super) type Read<T> = Result<T, Failure>;

pub(super) enum Failure {
    Defer,
    Argument(&'static str),
    Usage(String),
    Config(&'static str),
    Missing,
    Authored(crate::inputs::Format),
    UnsafeCompose,
    Target(&'static str),
    Stale(String),
    Catalog(&'static str),
    Recipe(Box<task::Refusal>),
}

impl Failure {
    fn emit(self, cmd: &Invocation, exe: &std::path::Path) -> Option<io::Result<ExitCode>> {
        let json = cmd.flag("json");
        let (table, reason, observed) = match self {
            Self::Defer => return None,
            Self::Argument(message) => return output::argument(cmd, exe, message),
            Self::Usage(message) => return Some(output::usage(json, &cmd.path, &message)),
            Self::Config(message) => {
                return Some(output::failure(json, "E_CONFIG_INVALID", message));
            }
            Self::Authored(crate::inputs::Format::Conflict) => {
                return Some(crate::inputs::conflict(json));
            }
            Self::Authored(_) if cmd.path == "project owner show" => {
                return Some(crate::inputs::legacy_only(json));
            }
            Self::Authored(_) => {
                return Some(output::failure(
                    json,
                    "E_NATIVE_PROJECT_UNSUPPORTED",
                    "This project uses a native project file (.hack/hack.config.json with schema_version, or .hack/hack.project.json). Add the service to its workloads, then use hack config validate and hack up.",
                ));
            }
            Self::UnsafeCompose => {
                return Some(output::failure(
                    json,
                    "E_PERMISSION",
                    "Use a regular Compose file inside the project checkout.",
                ));
            }
            Self::Missing => {
                return Some(output::failure(
                    json,
                    "E_PROJECT_NOT_FOUND",
                    "No .hack/ (or legacy .dev/) found. Run: hack init",
                ));
            }
            Self::Target(reason) => ("target", reason, None),
            Self::Stale(id) => ("target", "stale_generation", Some(id)),
            Self::Catalog(reason) => ("catalog", reason, None),
            Self::Recipe(detail) => {
                let spec = &RULES["recipe"][detail.reason];
                return Some(output::with_detail(
                    json,
                    spec["code"].as_str()?,
                    spec["message"].as_str()?,
                    detail,
                ));
            }
        };
        #[derive(Serialize)]
        struct Detail<'a> {
            reason: &'a str,
            stage: &'a str,
            retry: &'a str,
            provisional: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            observed_generation: Option<String>,
        }
        let spec = &RULES[table][reason];
        let detail = Detail {
            reason,
            stage: spec["stage"].as_str().unwrap_or(table),
            retry: spec["retry"].as_str()?,
            provisional: true,
            observed_generation: observed,
        };
        Some(output::with_detail(
            json,
            spec["code"].as_str()?,
            spec["message"].as_str()?,
            detail,
        ))
    }
}

pub(super) struct Request<'a> {
    pub cmd: &'a Invocation,
    pub name: Option<String>,
    pub registry: PathBuf,
    pub signal: &'a AtomicUsize,
}

impl<'a> Request<'a> {
    fn prepare(cmd: &'a Invocation, signal: &'a AtomicUsize) -> Read<Self> {
        let name = cmd
            .value("project")
            .map(selector)
            .transpose()
            .map_err(Failure::Argument)?;
        let active = settings::activated_cli_home().map_err(Failure::Config)?;
        if cmd.value("@task").is_some_and(|id| !task::valid_id(id)) {
            return Err(Failure::Catalog("invalid_task_id"));
        }
        if name.is_some() && cmd.value("path").is_some() {
            if Self::uses_target(cmd) {
                return Err(Failure::Target("conflicting_selectors"));
            }
            if cmd.value("path") != Some("") {
                return Err(Failure::Usage(
                    "Use either --path or --project (not both).".into(),
                ));
            }
        }
        if Self::uses_target(cmd) {
            target::validate(cmd)?;
        }
        let registry = match active {
            Some(home) if home.is_absolute() => home.join("projects.json"),
            Some(_) => return Err(Failure::Defer),
            None => settings::config_path()
                .ok_or(Failure::Defer)?
                .with_file_name("projects.json"),
        };
        Ok(Self {
            cmd,
            name,
            registry,
            signal,
        })
    }

    fn uses_target(cmd: &Invocation) -> bool {
        matches!(
            cmd.path.as_str(),
            "project target" | "project task list" | "project task inspect"
        )
    }
    fn checkout_only(&self) -> bool {
        !Self::uses_target(self.cmd)
    }
    fn catalog(&self) -> bool {
        self.cmd.path == "service add"
    }
}

enum Response {
    Owner(owner::Owner),
    Target(Box<target::Target>),
    Tasks(Box<task::Snapshot>),
}

fn resolve(cmd: &Invocation, signal: &AtomicUsize) -> Read<Response> {
    let request = Request::prepare(cmd, signal)?;
    let selected = Selected::read(&request)?;
    if request.checkout_only() {
        return owner::Owner::read(&request, &selected).map(Response::Owner);
    }
    let (target, definitions) = target::Target::read(&request, &selected)?;
    if cmd.path == "project target" {
        return Ok(Response::Target(Box::new(target)));
    }
    task::Snapshot::read(&request, &selected, target, &definitions)
        .map(Box::new)
        .map(Response::Tasks)
}

pub fn inspect(cmd: &Invocation, exe: &std::path::Path) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&[
        "project",
        "path",
        "branch",
        "service",
        "env",
        "expect-generation",
        "@task",
        "json",
        "no-interactive",
    ]) {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let response = resolve(cmd, &signals.status);
    if let Some(status) = interrupted_exit(&signals.status) {
        return Some(Ok(status));
    }
    let json = cmd.flag("json");
    let result = match response {
        Ok(Response::Owner(data)) => data.emit(json),
        Ok(Response::Target(data)) => data.emit(json),
        Ok(Response::Tasks(data)) => data.emit(json),
        Err(reason) => return reason.emit(cmd, exe),
    };
    Some(result.map(|()| ExitCode::SUCCESS))
}
