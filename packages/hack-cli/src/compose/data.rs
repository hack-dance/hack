//! Offline Compose volume operations. The project selects the engine, but
//! the original data run owns the overlay and any outstanding helper names.
mod archive;
mod cleanup;
mod engine;
mod export;
mod held;
mod helpers;
mod import;
mod journal;
mod reach;
mod record;
mod volumes;
mod watch;

use super::{Compose, Instance, client::Client, target};
use crate::{
    cli::Invocation,
    config::{self, Engine, ExecutionEnv},
    output,
    process::{self, QuitSignals},
    project::{self, Project},
    saved::{Directory, Record},
    settings,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    io,
    path::PathBuf,
    process::ExitCode,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

#[derive(Deserialize)]
pub(super) struct Protocol {
    image: String,
    tree: String,
    archive: String,
    backing: String,
    events: Vec<String>,
}
fn protocol() -> &'static Protocol {
    &super::client::PROTOCOL.backup
}

type Answer<T> = Result<T, Failure>;
#[derive(Serialize)]
#[serde(untagged)]
enum Detail {
    Data(Value),
    Cleanup(Box<cleanup::Report>),
}
enum Style {
    Code,
    Usage,
    Message,
}
struct Failure {
    style: Style,
    code: &'static str,
    message: String,
    detail: Option<Detail>,
}
impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            style: Style::Code,
            detail: None,
        }
    }
    fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }
    fn detail(mut self, extra: Value) -> Self {
        self.detail = Some(Detail::Data(extra));
        self
    }
    fn cleanup(mut self, report: cleanup::Report) -> Self {
        self.detail = Some(Detail::Cleanup(Box::new(report)));
        self
    }
    fn changed() -> Self {
        Self::new(
            "E_UNEXPECTED",
            "The cleanup record, project or managed environment changed. Check the selected project before retrying the same data command.",
        )
    }
    fn show(self, cmd: &Invocation) -> io::Result<ExitCode> {
        let json = cmd.flag("json");
        if matches!(self.style, Style::Usage) {
            return output::usage(json, &cmd.path, &self.message);
        }
        if !json && matches!(self.style, Style::Message) {
            output::diagnostic(&format!("ERROR: {}", self.message));
            return Ok(ExitCode::FAILURE);
        }
        if let Some(detail) = self.detail {
            output::with_detail(json, self.code, &self.message, detail)
        } else {
            output::failure(json, self.code, &self.message)
        }
    }
}
fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
fn deadline(key: &str, default: u64, max: u64) -> Answer<Duration> {
    if std::env::var_os(key).is_none() {
        return Ok(Duration::from_millis(default));
    }
    let ms = std::env::var(key)
        .ok()
        .filter(|s| s.bytes().all(|c| c.is_ascii_digit()))
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|v| (1_000..=max).contains(v))
        .ok_or_else(|| {
            Failure::new(
                "E_USAGE",
                format!("{key} must be an integer from 1000 to {max} milliseconds."),
            )
            .style(Style::Usage)
        })?;
    Ok(Duration::from_millis(ms))
}

fn random_hex<const N: usize>() -> Answer<String> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| Failure::changed())?;
    Ok(format!("{:x}", hack_runtime_core::Hex(bytes)))
}
fn selection_line(client: &EngineClient, nonce: Option<&str>) -> String {
    use crate::launcher;
    let scope = &client.scope;
    let prefix = std::env::current_exe()
        .ok()
        .and_then(|p| launcher::display_name(&p))
        .unwrap_or_else(|| "hack".into());
    let mut line = format!(
        "{prefix} {}",
        if nonce.is_some() {
            "data cleanup"
        } else {
            "down"
        }
    );
    let selectors = [
        ("path", scope.cmd.value("path").filter(|p| !p.contains('='))),
        ("project", scope.cmd.value("project")),
        ("branch", scope.instance.branch.as_deref()),
        ("nonce", nonce),
    ];
    for (key, value) in selectors {
        if let Some(value) = value {
            line.push(' ');
            line.push_str(&launcher::quote(&format!("--{key}={value}")));
        }
    }
    launcher::single_line_command(line)
}

struct Scope<'a> {
    cmd: &'a Invocation,
    signal: &'a AtomicUsize,
    project: Project,
    compose: Compose,
    instance: Instance,
    name: String,
    home: PathBuf,
}
impl<'a> Scope<'a> {
    fn read(cmd: &'a Invocation, project: Project, signal: &'a AtomicUsize) -> Option<Self> {
        let compose = Compose::read(&project, target::start(cmd, &project))?;
        let instance = Instance::select(cmd, &project, &compose.settings, signal)?;
        let name = match compose.settings.get("name") {
            None | Some(Value::Null) => project.label(),
            Some(v) => match settings::trim(v.as_str()?) {
                "" => project.label(),
                s => s,
            },
        };
        if !name.is_ascii() {
            return None;
        }
        let name = project::slug(name).unwrap_or_else(|| "project".to_string());
        Some(Self {
            cmd,
            signal,
            project,
            compose,
            instance,
            name,
            home: settings::home()?,
        })
    }
    fn select(
        self,
        overlay: Option<Option<String>>,
        timeout: Duration,
    ) -> Option<Answer<EngineClient<'a>>> {
        let launch =
            super::launch::State::read(&self.project.dir, self.instance.branch.as_deref(), None)?;
        let overlay =
            overlay.or_else(|| launch.selected.as_ref().map(|saved| saved.overlay.clone()));
        let implicit = overlay.is_none();
        if implicit {
            let names =
                config::available_overlays(&self.project, &self.compose.settings, self.signal)?;
            if !names.is_empty() {
                return Some(Err(Failure::new(
                    "E_USAGE",
                    format!(
                        "This project has environment overlays ({}); the environment `hack up` used is no longer recorded. Pass --env <name> (or --env base for base layers only).",
                        names.join(", ")
                    ),
                )));
            }
        }
        if self.instance.branch.is_some()
            && self
                .compose
                .settings
                .get("dev_host")
                .and_then(Value::as_str)
                .is_none_or(|v| v.trim().is_empty())
        {
            let path = self.project.dir.join("hack.config.json");
            let message = format!(
                "Missing dev_host in {} (or hack.toml). Run: hack init",
                path.to_str()?
            );
            return Some(Err(
                Failure::new("E_UNEXPECTED", message).style(Style::Message)
            ));
        }
        if let Some(Some(value)) = &overlay
            && config::overlay(value)?.as_ref() != Some(value)
        {
            return None;
        }
        let project = Project::exact(&self.project.root, &self.project.dir)?;
        let selected_overlay = overlay.clone().flatten();
        let env =
            ExecutionEnv::for_compose(self.cmd, project, self.home.clone(), overlay, self.signal)?;
        let values = env.compose_globals(self.signal)?;
        let client = EngineClient {
            scope: self,
            implicit,
            overlay: selected_overlay,
            launch,
            env,
            values,
            timeout,
        };
        client.docker().transport()?;
        client.current().ok()?;
        Some(Ok(client))
    }
}
struct EngineClient<'a> {
    scope: Scope<'a>,
    implicit: bool,
    overlay: Option<String>,
    launch: super::launch::State,
    env: ExecutionEnv,
    values: BTreeMap<String, String>,
    timeout: Duration,
}
impl EngineClient<'_> {
    fn docker(&self) -> Client<'_> {
        Client {
            cwd: &self.scope.project.dir,
            globals: &self.values,
            signal: self.scope.signal,
        }
    }
    fn current(&self) -> Answer<()> {
        let scope = &self.scope;
        if scope.signal.load(Ordering::Acquire) == 0
            && self.launch.recheck(&scope.project.dir).is_some()
            && (!self.implicit
                || config::available_overlays(
                    &scope.project,
                    &scope.compose.settings,
                    scope.signal,
                )
                .is_some_and(|names| names.is_empty()))
            && Project::select(scope.cmd).ok().as_ref() == Some(&scope.project)
            && Compose::read(&scope.project, target::start(scope.cmd, &scope.project)).as_ref()
                == Some(&scope.compose)
            && Instance::select(
                scope.cmd,
                &scope.project,
                &scope.compose.settings,
                scope.signal,
            )
            .as_ref()
                == Some(&scope.instance)
            && self.env.compose_globals(scope.signal).as_ref() == Some(&self.values)
        {
            Ok(())
        } else {
            Err(Failure::changed())
        }
    }
}

impl Scope<'_> {
    fn instance_name(&self) -> String {
        self.instance.branch.as_ref().map_or_else(
            || self.name.clone(),
            |slug| format!("{}--{slug}", self.name),
        )
    }
}
fn entries(n: u64) -> String {
    format!("{n} entr{}", if n == 1 { "y" } else { "ies" })
}
fn sockets(n: u64) -> String {
    if n == 0 {
        String::new()
    } else {
        format!(", {n} socket{} not copied", if n == 1 { "" } else { "s" })
    }
}

enum Operation {
    Export(Option<PathBuf>),
    Import(PathBuf),
}
enum Outcome {
    Export(export::Export),
    Import(import::Import),
}
impl Outcome {
    fn show(&self, machine: bool) -> io::Result<ExitCode> {
        match self {
            Self::Export(report) => report.show(machine),
            Self::Import(report) => report.show(machine),
        }
    }
}
fn transfer(scope: Scope, op: Operation) -> Option<Answer<Outcome>> {
    use super::run::Model;
    let (timeout, step) = match deadline("HACK_DATA_COMMAND_TIMEOUT_MS", 120_000, 3_600_000)
        .and_then(|t| {
            Ok((
                t,
                deadline("HACK_DATA_STEP_TIMEOUT_MS", 14_400_000, 604_800_000)?,
            ))
        }) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let cmd = scope.cmd;
    let signal = scope.signal;
    let overlay = match cmd.value("env") {
        Some(value) => Some(config::overlay(value)?),
        None => None,
    };
    let client = match scope.select(overlay, timeout)? {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let project = Project::exact(&client.scope.project.root, &client.scope.project.dir)?;
    let selection = target::Selection::prepare(cmd, project, signal)?.ok()?;
    if selection.globals != client.values
        || selection.instance != client.scope.instance
        || selection.compose != client.scope.compose
    {
        return None;
    }
    let mut model = Model::prepare(selection, signal)?;
    client.scope.instance.notice();
    // From the first generated file onward a failure is terminal, even if
    // a later input has become too complicated for this preparation.
    Some((|| {
        client.current()?;
        let mut command = model.command(cmd, signal).ok_or_else(Failure::changed)?;
        let verified = match &op {
            Operation::Import(path) => Some(archive::Backup::open(path.clone(), signal)?),
            Operation::Export(_) => None,
        };
        let now = output::now();
        let config = client.capture(&mut command, signal, timeout)?;
        if config.code != 0 {
            return Err(config.read_error("docker compose config"));
        }
        let plan = volumes::Plan::parse(&config.out)?;
        model.current(cmd, signal).ok_or_else(Failure::changed)?;
        match op {
            Operation::Import(_) => import::run(
                &client,
                &model,
                step,
                &plan,
                verified.ok_or_else(Failure::changed)?,
            )
            .map(Outcome::Import),
            Operation::Export(out) => {
                helpers::Session::with(&client, &model, "export", step, &now, |session| {
                    export::run(session, &plan, out, now.clone())
                })
                .map(Outcome::Export)
            }
        }
    })())
}

fn copy(cmd: &Invocation, project: Project, op: Operation) -> Option<io::Result<ExitCode>> {
    let signals = QuitSignals::listen().ok()?;
    let scope = Scope::read(cmd, project, &signals.status);
    if let Some(exit) = process::interrupted_exit(&signals.status) {
        return Some(Ok(exit));
    }
    let scope = scope?;
    if target::engine(cmd, &scope.compose.settings)? == Engine::Native {
        return None;
    }
    let attempt = transfer(scope, op);
    if let Some(exit) = process::interrupted_exit(&signals.status) {
        return Some(Ok(exit));
    }
    Some(match attempt? {
        Ok(outcome) => outcome.show(cmd.flag("json")),
        Err(e) => e.show(cmd),
    })
}

pub(super) fn unsupported(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    let operation = cmd.path.strip_prefix("data ")?;
    let action = match operation {
        "export" => "back up",
        "import" => "restore",
        "cleanup" => "clean up",
        _ => return None,
    };
    Some(output::failure(
        cmd.flag("json"),
        "E_NATIVE_PROJECT_UNSUPPORTED",
        &format!(
            "hack data {operation} works on Compose volumes and does not support the native backend yet. The selected runtime was not changed. Rerun with HACK_RUNTIME_BACKEND=compose to {action} the project's Compose data."
        ),
    ))
}

pub(super) fn nonce(cmd: &Invocation) -> Option<&str> {
    cmd.value("nonce").filter(|n| hex(n, 32))
}

pub(super) fn invalid_nonce(json: bool) -> io::Result<ExitCode> {
    output::failure(
        json,
        "E_USAGE",
        "hack data cleanup needs --nonce <nonce>: the 32-character hex value of the io.hack.data-backup.nonce label a data command's refusal named.",
    )
}

pub(super) fn run(cmd: &Invocation, project: Project) -> Option<io::Result<ExitCode>> {
    let operation = cmd.path.strip_prefix("data ")?;
    let json = cmd.flag("json");
    if operation == "export"
        && cmd.only(&[
            "path",
            "project",
            "branch",
            "env",
            "out",
            "json",
            "no-interactive",
        ])
    {
        let out = match cmd.value("out") {
            Some(value) => Some(settings::absolute(std::path::Path::new(value))?),
            None => None,
        };
        return copy(cmd, project, Operation::Export(out));
    }
    if operation == "import"
        && cmd.only(&[
            "path",
            "project",
            "branch",
            "env",
            "@backupDir",
            "from-project",
            "json",
            "no-interactive",
        ])
    {
        let path = settings::absolute(std::path::Path::new(cmd.value("@backupDir")?))?;
        return copy(cmd, project, Operation::Import(path));
    }
    if operation != "cleanup"
        || !cmd.only(&[
            "path",
            "project",
            "branch",
            "nonce",
            "json",
            "no-interactive",
        ])
    {
        return None;
    }
    let nonce = nonce(cmd)?;
    let signals = QuitSignals::listen().ok()?;
    let scope = Scope::read(cmd, project, &signals.status);
    if let Some(exit) = process::interrupted_exit(&signals.status) {
        return Some(Ok(exit));
    }
    let scope = scope?;
    if target::engine(cmd, &scope.compose.settings)? == Engine::Native {
        return None;
    }
    let attempt = cleanup::prepare(scope, nonce);
    if let Some(exit) = process::interrupted_exit(&signals.status) {
        return Some(Ok(exit));
    }
    Some(match attempt? {
        Ok(report) => report.show(json),
        Err(err) => err.show(cmd),
    })
}
