//! The retry identity is the CLI request, before defaults, profile expansion,
//! environment acquisition, service probes or generating any overrides.
//! Existing TypeScript journals use sorted top-level JSON field names.
use super::{
    Journal, files,
    format::{Meta, command_id, state},
    recovery, store,
};
use crate::{
    cli::{Invocation, finite_number},
    compose, config, inputs, output,
    process::{QuitSignals, interrupted_exit},
    project::Project,
    saved::Directory,
    settings,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io, path::PathBuf, process::ExitCode};
pub(super) type Reply = io::Result<ExitCode>;

const AUTHORED: &str = "--detach is not supported yet for projects with native (.hack/hack.project.json) or adopted configuration: their exec and run go through a separate dispatcher with its own generation store and ownership proofs, which the background launcher does not use. Run the command in the foreground.";
const TIMEOUT: &str = "Background command timeout must be an integer from 1000 to 21600000 ms.";
const STALL: &str = "Stall threshold must be an integer from 0 to 21600000 ms (0 turns it off).";

pub(crate) struct Request {
    pub key: Option<String>,
    pub capture: Option<String>,
    pub timeout: Option<i64>,
    pub stall: Option<i64>,
    pub fingerprint: String,
    pub root: PathBuf,
    pub project_root: String,
    pub instance: String,
}

pub(super) struct Failure {
    code: &'static str,
    message: String,
    command_id: Option<String>,
}
impl Failure {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            command_id: None,
        }
    }
    pub fn launch(meta: &Meta, message: &str) -> Self {
        Self {
            command_id: Some(meta.command_id.clone()),
            ..Self::new("E_UNEXPECTED", message)
        }
    }
    pub fn show(&self, machine: bool) -> Reply {
        if let Some(id) = &self.command_id {
            output::with_detail(machine, self.code, &self.message, json!({"commandId":id}))
        } else {
            output::failure(machine, self.code, &self.message)
        }
    }
    pub fn private() -> Self {
        Self::new(
            "E_PERMISSION",
            "The background command store is not a private directory; nothing was started.",
        )
    }
    pub fn expired() -> Self {
        Self::new(
            "E_RESULT_EXPIRED",
            "This requestKey belongs to a command whose result has expired. It is not run again; use a new requestKey.",
        )
    }
}
impl From<io::Error> for Failure {
    fn from(_: io::Error) -> Self {
        Self::private()
    }
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Key {
    pub command_id: String,
    pub fingerprint: String,
}

fn valid_key(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c))
}
fn number(
    cmd: &Invocation,
    field: &str,
    low: i64,
    message: &'static str,
) -> Result<Option<i64>, &'static str> {
    cmd.value(field)
        .and_then(finite_number)
        .map(|v| {
            (v.fract() == 0. && v >= low as f64 && v <= 21_600_000.)
                .then_some(v as i64)
                .ok_or(message)
        })
        .transpose()
}
fn validate(cmd: &Invocation) -> Result<(), &'static str> {
    if !cmd.flag("detach")
        && (cmd.flag("json")
            || cmd.value("request-key").is_some()
            || cmd.value("capture").is_some()
            || ["timeout-ms", "stall-after-ms"]
                .iter()
                .any(|k| cmd.value(k).and_then(finite_number).is_some()))
    {
        return Err(
            "--json, --request-key, --timeout-ms, --stall-after-ms and --capture apply only with --detach.",
        );
    }
    if cmd
        .value("capture")
        .is_some_and(|s| !matches!(s, "metadata" | "full"))
    {
        return Err("--capture must be full or metadata.");
    }
    if cmd.value("request-key").is_some_and(|s| !valid_key(s)) {
        return Err(
            "--request-key must be 1-128 characters: letters, digits, '_', '.', ':' or '-', starting with a letter or digit.",
        );
    }
    number(cmd, "timeout-ms", 1000, TIMEOUT)?;
    number(cmd, "stall-after-ms", 0, STALL)?;
    Ok(())
}

impl Request {
    pub fn new(cmd: &Invocation, project: &Project, branch: Option<&str>) -> Option<Self> {
        let project_root = project.root.to_str()?;
        let instance = branch.unwrap_or("@base");
        let timeout = number(cmd, "timeout-ms", 1000, TIMEOUT).ok()?;
        let stall = number(cmd, "stall-after-ms", 0, STALL).ok()?;
        let capture = cmd.value("capture");
        let service = settings::trim(cmd.value("@service")?);
        let workdir = cmd
            .value("workdir")
            .map(settings::trim)
            .filter(|s| !s.is_empty());
        let body = BTreeMap::from([
            ("operation", json!(cmd.path)),
            ("projectRoot", json!(project_root)),
            ("instanceId", json!(instance)),
            ("service", json!(service)),
            ("argv", json!(cmd.values("@cmd").collect::<Vec<_>>())),
            ("workdir", json!(workdir)),
            ("overlay", json!(cmd.value("env"))),
            ("profiles", json!(cmd.value("profile"))),
            ("timeoutMs", json!(timeout)),
            ("stallAfterMs", json!(stall)),
            ("capture", json!(capture)),
        ]);
        let fingerprint = format!(
            "{:x}",
            hack_runtime_core::Hex(Sha256::digest(serde_json::to_vec(&body).ok()?))
        );
        let home = settings::activated_cli_home()
            .ok()?
            .or_else(settings::home)?;
        let root = if inputs::absent(&home) {
            home
        } else {
            home.canonicalize().ok()?
        }
        .join("commands");
        Some(Self {
            key: cmd.value("request-key").map(String::from),
            fingerprint,
            capture: capture.map(String::from),
            timeout,
            stall,
            root,
            project_root: project_root.into(),
            instance: instance.into(),
        })
    }

    pub(super) fn key_name(&self) -> Option<String> {
        Some(store::key_name(&self.project_root, self.key.as_deref()?))
    }

    pub(super) fn lookup(&self) -> Result<Option<Journal>, Failure> {
        let Some(name) = self.key_name() else {
            return Ok(None);
        };
        let parent = self.root.join("keys");
        if inputs::absent(&self.root) || inputs::absent(&parent) {
            return Ok(None);
        }
        let root = Directory::hold(&self.root, true).ok_or_else(Failure::private)?;
        let dir = Directory::hold(&parent, true).ok_or_else(Failure::private)?;
        let Some(file) = files::entry(&parent.join(name), &dir).ok_or_else(Failure::private)?
        else {
            return Ok(None);
        };
        let key = serde_json::from_slice::<Key>(file.contents()).map_err(|_| Failure::private())?;
        if !command_id(&key.command_id) {
            return Err(Failure::private());
        }
        if key.fingerprint != self.fingerprint {
            return Err(Failure::new(
                "E_REQUEST_CONFLICT",
                "This requestKey was already used for a different command in this project. Use a new requestKey for a new command.",
            ));
        }
        let journal = Journal::load(&self.root, &key.command_id).map_err(|p| match p {
            store::Problem::Absent => Failure::expired(),
            _ => Failure::private(),
        })?;
        if !inputs::absent(&journal.path.join("expired.json")) {
            return Err(Failure::expired());
        }
        let meta = &journal.meta;
        if meta.fingerprint != key.fingerprint
            || meta.request_key != self.key
            || meta.project_root != self.project_root
            || meta.instance_id != self.instance
        {
            return Err(Failure::private());
        }
        let events = journal.events()?;
        let now = recovery::now();
        if let Some(end) = events.iter().find(|e| e.ended())
            && journal.due(end, now)
        {
            if let Ok(_lock) = journal.locked() {
                journal.expire(end, now)?;
            }
            return Err(Failure::expired());
        }
        root.check()
            .and_then(|_| dir.check())
            .and_then(|_| file.unchanged())
            .ok_or_else(Failure::private)?;
        journal.current()?;
        Ok(Some(journal))
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Started<'a> {
    command_id: &'a str,
    cursor: String,
    state: &'static str,
    expires_at: Option<String>,
    reused: bool,
    capture: &'a str,
    live_output: &'a str,
    stall_detection: &'a str,
    limits: super::inspect::Limits,
}

impl Meta {
    pub(super) fn started(&self, machine: bool, reused: bool, status: &'static str) -> Reply {
        if machine {
            output::result(Started {
                command_id: &self.command_id,
                cursor: self.cursor(0),
                state: status,
                expires_at: self.expires(),
                reused,
                capture: &self.capture,
                live_output: &self.live_output,
                stall_detection: &self.stall_detection,
                limits: self.limits(),
            })?
        } else {
            let note = if reused {
                " (existing command for this request key)"
            } else {
                ""
            };
            output::text(&format!(
                "{0}\nStarted in the background{note}. Follow it with: hack commands read {0} --follow",
                self.command_id
            ))?
        }
        Ok(ExitCode::SUCCESS)
    }
}
impl Journal {
    pub(super) fn reply(&self, machine: bool) -> Reply {
        self.meta
            .started(machine, true, state(&self.events()?, u64::MAX))
    }
}

pub(crate) fn preflight(cmd: &Invocation) -> Option<Reply> {
    let machine = cmd.flag("json");
    if let Err(message) = validate(cmd) {
        return Some(output::failure(machine, "E_USAGE", message));
    }
    if !cmd.flag("detach") {
        return None;
    }
    if cmd.path == "exec" && cmd.value("expect-compose-project").is_some() {
        return Some(output::usage(
            machine,
            "exec",
            "--expect-compose-project requires foreground Compose exec.",
        ));
    }
    if crate::standard::adopted().is_some() {
        return Some(output::failure(machine, "E_USAGE", AUTHORED));
    }
    if let Some(conflict) = config::import::adoption::input_conflict(cmd) {
        return Some(if conflict {
            inputs::conflict(machine)
        } else {
            output::failure(machine, "E_USAGE", AUTHORED)
        });
    }
    let project = Project::select(cmd).ok()?;
    let config = config::legacy::read(&project.dir)?.ok()?;
    match inputs::format_at(&project.root, config.get("schema_version").is_some())? {
        inputs::Format::Native => return Some(output::failure(machine, "E_USAGE", AUTHORED)),
        inputs::Format::Conflict => return None,
        inputs::Format::Legacy => {}
    }
    if !inputs::absent(&project.dir.join(".internal/legacy-compose-adoption-v1")) {
        return None;
    }
    cmd.value("request-key")?;
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    // A preflight miss allows a new launch. An interrupted Git probe
    // must end this request before that decision, even with no journal.
    let selected = compose::Instance::select(cmd, &project, &config, signal);
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    let selected = selected?;
    let request = Request::new(cmd, &project, selected.branch.as_deref())?;
    if inputs::absent(&request.root) {
        return None;
    }
    store::prune(&request.root, recovery::now(), signal);
    let found = request.lookup();
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    let result = match found {
        Ok(None) => return None,
        Ok(Some(journal)) if project.unchanged() => journal.reply(machine),
        Ok(Some(_)) => Failure::private().show(machine),
        Err(error) => error.show(machine),
    };
    selected.notice();
    Some(result)
}

// A concurrent run can publish the same generated Compose files while
// we are still preparing them. Only recover a durable receipt for the
// original selection and fingerprint. Never retry a side effect.
pub(crate) struct Pending {
    project: Project,
    request: Request,
}

impl Pending {
    pub fn keyed(cmd: &Invocation, project: &Project, branch: Option<&str>) -> Option<Self> {
        if !cmd.flag("detach") || cmd.value("request-key").is_none() {
            return None;
        }
        let request = Request::new(cmd, project, branch)?;
        let original = Project::exact(&project.root, &project.dir)?;
        (project == &original).then_some(Self {
            project: original,
            request,
        })
    }

    pub fn receipt(
        &self,
        cmd: &Invocation,
        signal: &std::sync::atomic::AtomicUsize,
        limit: std::time::Duration,
    ) -> Option<Reply> {
        use std::time::{Duration, Instant};
        let begin = Instant::now();
        loop {
            if let Some(exit) = interrupted_exit(signal) {
                return Some(Ok(exit));
            }
            let result = self.request.lookup();
            if !matches!(result, Ok(None)) {
                if !self.project.unchanged()
                    || Project::select(cmd).ok().as_ref() != Some(&self.project)
                {
                    return None;
                }
                let machine = cmd.flag("json");
                return match result {
                    Ok(Some(journal)) => Some(journal.reply(machine)),
                    Err(error) => Some(error.show(machine)),
                    Ok(None) => None,
                };
            }
            if begin.elapsed() >= limit {
                return None;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}
