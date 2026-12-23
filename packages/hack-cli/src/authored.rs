//! Address a saved native project through the same authenticated control
//! protocol as the runtime. Never start a VM or retry against another engine.
pub(crate) mod address;
mod command;
mod down;
mod environment;
pub(crate) use environment::valid_environment_record;
mod follow;
pub(crate) use follow::lines::{Line as NativeLine, Lines as NativeLines};
pub(crate) mod intent;
mod observe;
mod open;
mod preflight;
mod status;
pub use open::open;
pub(crate) use preflight::{down_options, log_usage};
pub(crate) mod timings;
mod up;
pub(crate) use up::fresh;

pub(crate) const TARGETED_START: &str = "hack up: chosen services are not supported for a native-format project on the native engine yet. Run hack up for the whole project. This request ran no input or runtime operation.";

use crate::{
    cli::Invocation,
    config::{self, Engine},
    inputs::{Authored, absent},
    native::{self, RuntimeFile},
    output,
    process::{QuitSignals, bounded_read, interrupted_exit},
    project::Project,
    saved::Selection,
    settings,
};
use hack_runtime_core::{Candidate, CandidateError, provider::graph::native::Receipt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::{self, IsTerminal, Write},
    path::Path,
    process::ExitCode,
    sync::{atomic::Ordering, mpsc},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, PartialEq)]
enum Request {
    Status,
    Logs { service: String, tail: u16 },
}
impl Request {
    fn parse(cmd: &Invocation, interactive_stdout: bool) -> Option<Self> {
        let mut allowed = vec!["path", "project", "branch", "json", "no-interactive"];
        match cmd.path.as_str() {
            "status" => {
                allowed.extend(["all", "include-global", "meta"]);
                cmd.only(&allowed).then_some(Self::Status)
            }
            "ps" => {
                allowed.extend(["wide", "timings", "timings-file"]);
                cmd.only(&allowed).then_some(Self::Status)
            }
            "logs" => {
                allowed.extend(["@service", "no-follow", "tail"]);
                if !cmd.only(&allowed)
                    || (interactive_stdout && !cmd.flag("no-interactive") && !cmd.flag("no-follow"))
                {
                    return None;
                }
                let service = cmd.value("@service")?;
                let tail = cmd.native_tail(false)?;
                if !native::service_name(service) {
                    return None;
                }
                Some(Self::Logs {
                    service: service.into(),
                    tail,
                })
            }
            _ => None,
        }
    }

    #[cfg(target_os = "macos")]
    fn invoke(&self, candidate: &Candidate, run: &str) -> Result<Value, CandidateError> {
        use hack_runtime_core::provider::graph::native::foreground::{
            self, Action, RequestOptions,
        };
        match self {
            Self::Status => foreground::request(
                candidate,
                RequestOptions {
                    run,
                    action: Action::Observe,
                },
            ),
            Self::Logs { service, tail } => foreground::logs(candidate, run, service, *tail),
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn invoke(&self, _: &Candidate, _: &str) -> Result<Value, CandidateError> {
        Err(CandidateError::new(
            "unsupported_platform",
            "Native graph control requires macOS.",
        ))
    }

    fn failure(&self, machine: bool) -> io::Result<ExitCode> {
        output::failure(
            machine,
            "E_LIFECYCLE_FAILED",
            match self {
                Self::Status => {
                    "Native project status is unconfirmed or its ownership changed; values omitted. No request was replayed."
                }
                Self::Logs { .. } => {
                    "Native authored logs are unavailable or their owner/selection changed; values omitted."
                }
            },
        )
    }
}

#[derive(Serialize)]
struct Status {
    backend: &'static str,
    status: &'static str,
    run: Option<String>,
    phase: Option<String>,
    items: Vec<Row>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frontend: Option<&'static str>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    summary: Option<Box<crate::projects::NativeSummary>>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    service: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    address: Option<String>,
    container: String,
    state: &'static str,
    health: Option<String>,
    exit_code: Option<i32>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "lowercase", tag = "state")]
enum Observation {
    Created,
    Dead,
    Running { health: String },
    Exited { code: i32 },
}
#[derive(Serialize)]
struct Logs {
    backend: &'static str,
    run: String,
    service: String,
    container: String,
    stdout: String,
    stderr: String,
    truncated: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    version: u8,
    kind: String,
    run: String,
    review: String,
    result: Outcome,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "lowercase", tag = "outcome")]
enum Outcome {
    Observed { snapshot: Snapshot },
    Logs { logs: MemberLogs },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    receipt: Receipt,
    observations: std::collections::BTreeMap<String, Option<Observation>>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberLogs {
    receipt: Receipt,
    service: String,
    container: String,
    stdout: String,
    stderr: String,
    truncated: bool,
}
enum Report {
    Status(Status),
    Logs(Logs),
    Stopped,
}

fn parsed(request: &Request, run: &str, ready: &Receipt, value: Value) -> Option<Report> {
    let reply = serde_json::from_value::<Reply>(value).ok()?;
    if reply.version != 2
        || reply.kind != "native-graph-control-reply"
        || reply.run != run
        || reply.review != ready.review().review_id()
    {
        return None;
    }
    match (request, reply.result) {
        (Request::Status, Outcome::Observed { snapshot }) => {
            let Snapshot {
                receipt,
                observations,
            } = snapshot;
            receipt.verify_observation(ready).ok()?;
            let members = receipt
                .resources()
                .keys()
                .filter_map(|name| name.strip_prefix("container:"));
            if members.ne(observations.keys().map(String::as_str)) {
                return None;
            }
            let mut items = Vec::with_capacity(observations.len());
            for (service, observation) in observations {
                let resource = receipt.resources().get(&format!("container:{service}"))?;
                let container = resource.id.clone()?;
                let (state, health, code) = match observation {
                    None => ("absent", None, None),
                    Some(Observation::Created) => ("created", None, None),
                    Some(Observation::Dead) => ("dead", None, None),
                    Some(Observation::Running { health })
                        if matches!(
                            health.as_str(),
                            "none" | "healthy" | "starting" | "unhealthy"
                        ) =>
                    {
                        ("running", Some(health), None)
                    }
                    Some(Observation::Exited { code }) => ("exited", None, Some(code)),
                    _ => return None,
                };
                items.push(Row {
                    service,
                    address: None,
                    container,
                    state,
                    health,
                    exit_code: code,
                });
            }
            Some(Report::Status(Status {
                backend: "native",
                status: "observed",
                run: Some(reply.run),
                phase: Some(serde_json::to_value(receipt.phase()).ok()?.as_str()?.into()),
                items,
                frontend: None,
                summary: None,
            }))
        }
        (Request::Logs { service, .. }, Outcome::Logs { logs }) => {
            logs.receipt.verify_observation(ready).ok()?;
            if logs.receipt.phase() != ready.phase()
                || logs.service != *service
                || logs
                    .receipt
                    .resources()
                    .get(&format!("container:{service}"))?
                    .id
                    .as_ref()?
                    != &logs.container
                || serde_json::to_vec(&logs.stdout).ok()?.len() > 16386
                || serde_json::to_vec(&logs.stderr).ok()?.len() > 16386
            {
                return None;
            }
            Some(Report::Logs(Logs {
                backend: "native",
                run: reply.run,
                service: logs.service,
                container: logs.container,
                stdout: logs.stdout,
                stderr: logs.stderr,
                truncated: logs.truncated,
            }))
        }
        _ => None,
    }
}

fn diagnostic_info() -> bool {
    settings::var("HACK_LOGGER")
        .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "plain" | "console"))
}

pub(crate) fn info(message: &str) -> io::Result<()> {
    if diagnostic_info() {
        output::diagnostic(&format!("INFO: {message}"));
        Ok(())
    } else {
        output::text(message)
    }
}

impl Status {
    fn empty(status: &'static str, run: Option<String>) -> Self {
        Self {
            backend: "native",
            status,
            run,
            phase: None,
            items: vec![],
            frontend: None,
            summary: None,
        }
    }

    fn print(&self, wide: bool) -> io::Result<()> {
        if let Some(summary) = &self.summary {
            summary.header(&mut io::stdout())?;
        }
        if let Some(note) = match self.status {
            "not_started" => Some("Native project has not been started."),
            "pending" => Some(
                "Native project startup is pending: a start reserved its intent but has not reached Ready (it is still starting, or it failed and its startup evidence is retained). No current service status is confirmed. Stop a live foreground start there; after it exits, `hack down` attempts exact-proof recovery of settled runtime state or retirement of an unreserved attempt.",
            ),
            "runtime_not_set_up" => {
                Some("The native runtime is not set up yet. Run hack native setup, then hack up.")
            }
            "runtime_not_running" => {
                Some("Native runtime is not running; no services are running.")
            }
            "runtime_busy" => Some(
                "Native project changed during status observation; retry `hack ps` for a current snapshot.",
            ),
            _ => None,
        } {
            info(note)?;
        }
        if self.summary.is_some() {
            crate::projects::NativeSummary::services(
                &mut io::stdout(),
                self.items.iter().map(|item| {
                    [
                        item.service.as_str(),
                        item.container.as_str(),
                        item.state,
                        item.health.as_deref().unwrap_or_default(),
                    ]
                }),
            )?;
        } else {
            self.service_rows(wide)?;
        }
        if self.frontend == Some("lost") {
            info("The foreground hack up of this project is gone; run hack down to stop it.")?;
        }
        if let Some(summary) = &self.summary {
            summary.footer(&mut io::stdout())?;
        }
        Ok(())
    }
    fn service_rows(&self, wide: bool) -> io::Result<()> {
        let mut rows = vec![vec!["SERVICE".into(), "ADDRESS".into(), "STATE".into()]];
        if wide {
            rows[0].extend(["CONTAINER".into(), "EXIT CODE".into(), "PORTS".into()]);
        }
        for row in &self.items {
            let state = match (row.exit_code, &row.health) {
                (Some(code), _) => format!("exited ({code})"),
                (_, Some(health)) if health != "none" => health.clone(),
                _ => row.state.to_owned(),
            };
            let mut cells = vec![
                row.service.clone(),
                row.address.as_deref().unwrap_or("no address").into(),
                state,
            ];
            if wide {
                cells.extend([
                    row.container.clone(),
                    row.exit_code.map(|v| v.to_string()).unwrap_or("-".into()),
                    "-".into(),
                ]);
            }
            rows.push(cells);
        }
        let count = self.items.len();
        output::table(
            &rows,
            &format!("{count} service{}", if count == 1 { "" } else { "s" }),
        )?;
        if self.status == "not_started" {
            output::text("nothing running. try: hack up")?;
        }
        Ok(())
    }
}

impl Report {
    fn print(self, cmd: &Invocation) -> io::Result<ExitCode> {
        let json = cmd.flag("json");
        match self {
            Self::Status(s) if json => output::result(s)?,
            Self::Status(s) => s.print(cmd.flag("wide"))?,
            Self::Logs(logs) if json => output::text(&serde_json::to_string(&logs)?)?,
            Self::Logs(logs) => {
                io::stdout().lock().write_all(logs.stdout.as_bytes())?;
                io::stderr().lock().write_all(logs.stderr.as_bytes())?;
            }
            Self::Stopped => {
                return output::failure(
                    json,
                    "E_DOCKER_UNAVAILABLE",
                    "Native runtime is not running; no service logs are available. Start the native runtime and retry.",
                );
            }
        }
        Ok(ExitCode::SUCCESS)
    }
}

struct Session {
    candidate: Candidate,
    project: Project,
    saved: Selection,
    binary: RuntimeFile,
}

impl Session {
    fn check(&self) -> Option<()> {
        self.binary.check(&self.candidate.executable)?;
        self.saved.check()?;
        self.project.unchanged().then_some(())?;
        self.binary.check(&self.candidate.executable)
    }

    fn completed(&self) -> Option<()> {
        self.binary.check(&self.candidate.executable)?;
        self.saved.check_run()?;
        self.project.unchanged().then_some(())?;
        self.binary.check(&self.candidate.executable)
    }
}

/// The host parser allows up to one hour for Compose. The authored
/// lifecycle applies a second, stricter limit before even an empty stop.
fn startup_budget(value: Option<&std::ffi::OsStr>) -> Result<Duration, &'static str> {
    const INVALID: &str = "Compose startup timeout must be an integer from 1000 to 3600000 milliseconds (HACK_COMPOSE_STARTUP_TIMEOUT_MS or compose.startupTimeoutMs)";
    const TOO_LONG: &str = "Native authored startup supports at most 300000 milliseconds (HACK_COMPOSE_STARTUP_TIMEOUT_MS).";
    let Some(raw) = value else {
        return Ok(Duration::from_secs(90));
    };
    let millis = raw
        .to_str()
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|ms| (1000..=3_600_000).contains(ms))
        .ok_or(INVALID)?;
    if millis > 300_000 {
        return Err(TOO_LONG);
    }
    Ok(Duration::from_millis(millis))
}

pub(crate) fn unstarted_follow(
    cmd: &Invocation,
    signals: &QuitSignals,
) -> Option<io::Result<ExitCode>> {
    Some(follow::Follow::parse(cmd, true)?.unstarted(signals))
}

fn no_native_state(dir: &Path) -> bool {
    let internal = dir.join(".internal");
    if absent(&internal) {
        return true;
    }
    internal.symlink_metadata().is_ok_and(|m| m.is_dir())
        && fs::read_dir(internal).is_ok_and(|mut entries| {
            entries.all(|entry| {
                entry.is_ok_and(|item| {
                    item.file_name()
                        .to_str()
                        .is_some_and(|name| !name.to_ascii_lowercase().starts_with("native"))
                })
            })
        })
}

pub fn dispatch(cmd: &Invocation, exe: &Path) -> Option<io::Result<ExitCode>> {
    let project = match Project::select_bound(cmd)? {
        Ok(project) => project,
        Err(problem) => return preflight::lookup(cmd, problem),
    };
    // Unresolved inputs may still use compatibility. Never resolve a name
    // again once a selected checkout has changed underneath this request.
    dispatch_selected(cmd, exe, &project).or_else(|| {
        (project.registered_id().is_some() && !project.unchanged())
            .then(|| intent::Failure::Changed.show(cmd))
    })
}

fn dispatch_selected(
    cmd: &Invocation,
    exe: &Path,
    project: &Project,
) -> Option<io::Result<ExitCode>> {
    if let Some(answer) = preflight::check(cmd, exe, project) {
        return Some(answer);
    }
    if !cfg!(target_os = "macos") || native::platform_refusal().is_some() {
        return None;
    }
    let interactive_stdout = io::stdout().is_terminal() && !settings::non_interactive()?;
    let request = Request::parse(cmd, interactive_stdout);
    let command =
        command::ServiceCommand::parse(cmd, interactive_stdout && io::stdin().is_terminal());
    let follow = follow::Follow::parse(cmd, interactive_stdout);
    let stop = down::Stop::parse(cmd);
    let up = up::Up::parse(cmd);
    if request.is_none() && command.is_none() && follow.is_none() && stop.is_none() && up.is_none()
    {
        return None;
    }
    let start = project.origin(cmd);
    let marker = Authored::selected_path(project, start)?;
    let already_selected = settings::var("HACK_RUNTIME_BACKEND")? == "native";
    if !already_selected || marker.file_name()? == "hack.config.json" {
        let authored = Authored::from_root(&project.root)?;
        let doc = serde_json::from_str::<Value>(&authored.text).ok()?;
        if config::selected_engine(Some((&doc, &project.root)))? != Engine::Native {
            return None;
        }
    }
    let unchanged =
        || project.unchanged() && Authored::selected_path(project, start).as_ref() == Some(&marker);
    let path = native::bundled(exe)?;
    let home = native::selected_home()?;
    // A manual up/down may update a Compose-era autostart marker. Once
    // published, that write prevents a handoff. Keep it with the handler
    // that can actually resume or archive a pool recovery.
    if up.is_some() || stop.as_ref().is_some_and(|s| !s.invalid_timeout()) {
        let branch = cmd.value("branch");
        let key = crate::saved::instance_key(branch)?;
        let journal = project
            .dir
            .join(".internal/native-authored-runs")
            .join(format!("{key}.json.recovery.json"));
        if !absent(&journal)
            || (cmd.path == "down"
                && cmd.flag("recover")
                && crate::saved::EmptyStore::for_branch(project, &home, branch).is_none())
        {
            return None;
        }
    }
    if let Some(up) = up {
        return up.answer(project, &home, exe, &path, unchanged);
    }
    let timing = timings::Finite::prepare(cmd, &home)?;
    if let Some(stop) = stop {
        let activity = crate::activity::Lifecycle::select(cmd, project)?;
        let usage = stop.invalid_timeout();
        let file = Authored::from_root(&project.root)?;
        let signals = QuitSignals::listen().ok()?;
        let (activity, effect) =
            match intent::prepare(activity, cmd, project, &file, &signals.status, !usage)? {
                Ok(pair) => pair,
                Err(e) => return Some(e.show(cmd)),
            };
        if let Some(code) = interrupted_exit(&signals.status) {
            return Some(Ok(code));
        }
        let Some(result) = stop.run(project, &home, exe, &path, timing, || {
            unchanged() && file.unchanged() && activity.admitted()
        }) else {
            return effect.unavailable(cmd);
        };
        activity.finish_down(&result, usage);
        return Some(result);
    }
    if absent(&home) && no_native_state(&project.dir) && unchanged() {
        let still_empty = || absent(&home) && no_native_state(&project.dir) && unchanged();
        if request == Some(Request::Status) {
            return Status::initial(cmd, project, "runtime_not_set_up", timing, still_empty);
        }
        if !still_empty() {
            return None;
        }
        if let Some(command) = command {
            return Some(command.unavailable());
        }
        if let Some(follow) = follow {
            return Some(follow.unstarted(&QuitSignals::listen().ok()?));
        }
        return Some(request?.failure(cmd.flag("json")));
    }
    let mut candidate = Candidate::discover_installed(&home).ok()?;
    candidate.executable = path;
    let saved = Selection::inspect(project, &home, cmd.value("branch"), &candidate)?;
    if !unchanged() {
        return None;
    }
    if saved.receipt.is_none() {
        // A retained intent has no published generation. Recheck both the
        // intent and the missing Ready file before answering without an RPC.
        saved.check()?;
        if let Some(command) = command {
            return Some(command.unstarted(saved.pending()));
        }
        if let Some(follow) = follow {
            if saved.pending() {
                return None;
            }
            return Some(follow.unstarted(&QuitSignals::listen().ok()?));
        }
        return match request? {
            Request::Status => {
                let state = if saved.pending() {
                    "pending"
                } else {
                    "not_started"
                };
                Status::initial(cmd, project, state, timing, || {
                    saved.check().is_some() && unchanged()
                })
            }
            logs @ Request::Logs { .. } => Some(logs.failure(cmd.flag("json"))),
        };
    }
    let binary = RuntimeFile::open(&candidate.executable)?;
    let session = Session {
        candidate,
        project: project.clone(),
        saved,
        binary,
    };
    if let Some(follow) = follow {
        return follow.start(session);
    }
    if let Some(command) = command {
        return command.start(session, cmd.value("branch"));
    }
    observe::live(cmd, request?, session, timing, Request::invoke)
}

/// Inventory observes an already selected run. Use the same receipt,
/// resource set and state validation as authored ps.
pub(crate) fn inventory(
    saved: &Selection,
    run: &str,
    doc: Value,
) -> Option<Vec<(String, String, &'static str)>> {
    let Report::Status(status) = parsed(&Request::Status, run, saved.receipt.as_ref()?, doc)?
    else {
        return None;
    };
    saved.check_run()?;
    Some(
        status
            .items
            .into_iter()
            .map(|r| (r.service, r.container, r.state))
            .collect(),
    )
}
#[cfg(test)]
mod tests;
