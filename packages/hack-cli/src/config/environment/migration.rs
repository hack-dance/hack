//! Project-local environment migration. A preview and a publication use
//! the same input snapshot. A pending journal always owns its recovery.
pub(super) mod automatic;
mod cleanup;
mod compose;
mod contract;
pub(super) use contract::plain_declaration;
pub(super) use contract::read::Legacy;
pub(super) use contract::report::{Report as ContractReport, Row as ContractRow};
pub(crate) use contract::snapshot_overlays;
mod dotenv;
pub(super) use dotenv::different as ambiguous_lines;
pub(crate) use dotenv::excluded as ignored_dotenv;
pub(in crate::config) mod implicit;
mod journal;
mod payloads;
mod plan;
mod publish;
mod receipt;
mod repair;
mod rollback;
pub(super) use receipt::{Run, local_inputs, retained};
mod snapshot;
mod storage;

use super::{bundle, layers, legacy_default, resolve, write, yaml};
use crate::{
    cli::Invocation,
    config::legacy::{self, Family},
    inputs, output,
    process::QuitSignals,
    project::{Project, slug},
    saved::Directory,
    settings, worktree,
};
use hack_runtime_core::Hex;
use journal::State;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicUsize,
};
use zeroize::Zeroizing;

const REFUSAL: &str = "Env migration refused: an input, journal, payload or destination is unsafe, changed or unreadable. Keep the legacy files and snapshot; values omitted.";
const CONSENT: &str = "Env migration needs consent to change tracked files. Run hack env migrate --apply --accept-tracked-env-changes; no files were changed.";
const NEEDS_START: &str = "Start the complete project successfully with hack up before requesting legacy cleanup; no files were removed.";

enum Failure {
    Transfer,
    Closed(&'static str),
    Invalid(String),
    Message(String),
}

type Outcome<T> = Result<T, Failure>;
fn refuse() -> Failure {
    Failure::Closed(REFUSAL)
}
fn invalid(reason: impl std::fmt::Display) -> Failure {
    Failure::Invalid(format!(
        "Refusing to migrate the legacy env config: {reason} The legacy files are kept. Earlier migration writes may remain; check the layers and ignore rules before retrying."
    ))
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Hex(Sha256::digest(bytes)))
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Identity {
    project_root: PathBuf,
    project_dir: PathBuf,
    project_name: String,
    service_names: Vec<String>,
}
impl Identity {
    fn discover(project: &Project) -> Option<Self> {
        let doc = legacy::read(&project.dir)?.ok()?;
        let raw = doc
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(settings::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(project.label());
        if !raw.is_ascii() || !project.unchanged() {
            return None;
        }
        let text = inputs::document(&project.dir.join("docker-compose.yml"))??;
        let mut service_names = compose::names(&text)?;
        service_names.sort_by(|a, b| output::locale_cmp(a, b));
        Some(Self {
            project_root: project.root.clone(),
            project_dir: project.dir.clone(),
            project_name: slug(raw).unwrap_or_else(|| "project".to_owned()),
            service_names,
        })
    }
}

struct Context<'a> {
    selected: &'a Project,
    project: Identity,
    home: PathBuf,
    journal_path: PathBuf,
    signal: &'a AtomicUsize,
}

#[derive(Serialize)]
struct File {
    path: PathBuf,
    action: &'static str,
    keys: Vec<String>,
    tracked: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Preview<'a> {
    version: u8,
    project: &'a Identity,
    status: &'static str,
    files: Vec<File>,
    #[serde(skip_serializing_if = "Option::is_none")]
    compose_repair: Option<&'static str>,
    journal_path: &'a Path,
    manifest_path: Option<&'a Path>,
    action: &'static str,
    dry_run: bool,
}

fn emit(machine: bool, data: impl Serialize) -> io::Result<ExitCode> {
    if machine {
        output::result(data)?
    } else {
        output::json(data)?
    }
    Ok(ExitCode::SUCCESS)
}

impl Context<'_> {
    fn tracked(&self, path: &Path) -> bool {
        worktree::untracked(&self.project.project_root, path, self.signal).is_none()
    }
    fn file(&self, path: &Path, action: &'static str, keys: &[String]) -> File {
        File {
            path: path.to_owned(),
            action,
            keys: keys.to_vec(),
            tracked: self.tracked(path),
        }
    }

    fn run(&self, cmd: &Invocation) -> Outcome<io::Result<ExitCode>> {
        let machine = cmd.flag("json");
        let cleanup = cmd.flag("cleanup");
        let journal = journal::read(&self.journal_path, &self.project.project_root)?;
        let active = journal.as_ref().filter(|j| j.state != State::RolledBack);
        if journal
            .as_ref()
            .is_some_and(|j| j.project.project_dir != self.project.project_dir)
        {
            return Err(refuse());
        }
        if let Some(path) = cmd.value("rollback-manifest") {
            return rollback::rollback(self, cmd, path, journal.as_ref().ok_or_else(refuse)?);
        }
        if cmd.flag("apply") && !cleanup {
            return publish::apply(self, cmd, journal.as_ref());
        }
        if cmd.flag("apply") && cleanup {
            return cleanup::apply(self, cmd, journal.as_ref());
        }
        let mut files = Vec::new();
        let (status, manifest_path) = if let Some(j) = active {
            if repair::pending(j) && !cleanup {
                return repair::preview(self, j, machine);
            }
            if j.state == State::Applying && !cleanup {
                for entry in &j.writes {
                    if !entry.done && journal::FileState::read(&entry.after.path)? != entry.after {
                        files.push(self.file(
                            &entry.after.path,
                            entry.before.action(),
                            &entry.keys,
                        ));
                    }
                }
            }
            for path in &j.removable {
                if !j.removed.contains(path) {
                    files.push(self.file(path, "removable", &[]))
                }
            }
            let status = match j.state {
                State::Cleaning | State::RollingBack => "recovery_required",
                State::Applying => "ready",
                _ => "complete",
            };
            (status, Some(j.manifest_path.as_path()))
        } else {
            let plan = plan::Plan::prepare(self, !cleanup)?;
            for item in &plan.writes {
                files.push(self.file(&item.before.path, item.before.action(), &item.keys));
            }
            if cleanup {
                files.clear()
            }
            for path in &plan.removable {
                files.push(self.file(path, "removable", &[]))
            }
            (
                if plan.writes.is_empty() {
                    "complete"
                } else {
                    "ready"
                },
                None,
            )
        };
        if let Some(exit) = bundle::interrupted(self.signal) {
            return Ok(Ok(exit));
        }
        Ok(emit(
            machine,
            Preview {
                version: 1,
                project: &self.project,
                status,
                files,
                compose_repair: None,
                journal_path: &self.journal_path,
                manifest_path,
                action: if cleanup { "cleanup" } else { "preview" },
                dry_run: true,
            },
        ))
    }
}

fn pending_message(state: State) -> Option<&'static str> {
    match state {
        State::Applying => Some(
            "An env migration is unfinished. Resume with hack env migrate --apply (add --accept-tracked-env-changes for its tracked edits), or use its rollback manifest. No project command was run.",
        ),
        State::RollingBack => Some(
            "An env rollback is unfinished. Resume hack env migrate --rollback-manifest with the same manifest before running project commands.",
        ),
        _ => None,
    }
}

/// A parent that only selects and re-execs a restart needs the journal's
/// read status. The restart still performs its own full admission checks.
pub(super) fn restart_status(home: &Path, root: &Path) -> Option<Result<(), String>> {
    let path = journal::path(home, root)?;
    Some(match journal::state(&path, root) {
        Ok(state) => match state.and_then(pending_message) {
            Some(reason) => Err(reason.into()),
            None => Ok(()),
        },
        Err(_) => Err(format!(
            "Env migration journal could not be verified at {}. Keep this file and the upgrade snapshots for recovery; no env data was used (values omitted).",
            serde_json::to_string(&path).ok()?
        )),
    })
}

/// Report the owner's pending state even for an older receipt whose full
/// publication plan cannot be resumed by this binary. Never admit a read
/// from a receipt that failed the regular journal check.
pub(in crate::config) fn editor_error(home: &Path, root: &Path) -> Option<&'static str> {
    if clear(home, root).is_some() {
        return None;
    }
    let pending = || {
        let path = journal::path(home, root)?;
        if path.parent()?.canonicalize().ok()?.as_path() != path.parent()? {
            return None;
        }
        let bytes = zeroize::Zeroizing::new(crate::saved::private_bytes(&path, 32 * 1024 * 1024)?);
        let raw: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        if raw["version"] != 1
            || raw["kind"] != "hack-env-migration"
            || raw["project"]["projectRoot"] != root.to_str()?
        {
            return None;
        }
        serde_json::from_value(raw["state"].clone())
            .ok()
            .and_then(pending_message)
    };
    Some(pending().unwrap_or("The env migration journal could not be verified."))
}

pub(super) fn clear(home: &Path, root: &Path) -> Option<()> {
    let path = journal::path(home, root)?;
    let journal = journal::read(&path, root).ok()?;
    (!journal.is_some_and(|j| {
        matches!(
            j.state,
            State::Applying | State::RollingBack | State::Cleaning
        )
    }))
    .then_some(())
}

fn usage(cmd: &Invocation) -> Option<&'static str> {
    let rollback = cmd.value("rollback-manifest");
    let consent = cmd.flag("accept-tracked-env-changes");
    if rollback.is_some() && (cmd.flag("apply") || cmd.flag("cleanup") || consent) {
        return Some(
            "--rollback-manifest cannot be combined with --apply, --cleanup or --accept-tracked-env-changes.",
        );
    }
    if consent && !cmd.flag("apply") {
        return Some("--accept-tracked-env-changes requires --apply.");
    }
    if cmd.flag("preserve-changes") && rollback.is_none_or(str::is_empty) {
        return Some("--preserve-changes requires --rollback-manifest.");
    }
    None
}

pub fn migrate(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    let machine = cmd.flag("json");
    if let Some(error) = usage(cmd) {
        return Some(output::usage(machine, "env migrate", error));
    }
    let start = settings::absolute(Path::new(cmd.value("path").unwrap_or(".")))?;
    let signals = QuitSignals::listen().ok()?;
    let project = match legacy::discover(&start)? {
        Family::Native => return Some(inputs::legacy_only(machine)),
        Family::Conflict => return Some(inputs::conflict(machine)),
        Family::Absent => {
            return Some(output::failure(
                machine,
                "E_PROJECT_NOT_FOUND",
                "No .hack/ (or legacy .dev/) found. Run: hack init",
            ));
        }
        Family::Compose(p) => p,
    };
    let identity = Identity::discover(&project)?;
    let home = settings::activated_cli_home()
        .ok()?
        .or_else(settings::home)?;
    let journal_path = journal::path(&home, &identity.project_root)?;
    let ctx = Context {
        selected: &project,
        project: identity,
        home,
        journal_path,
        signal: &signals.status,
    };
    if !matches!(legacy::discover(&start)?, Family::Compose(current) if current == project) {
        return None;
    }
    let result = ctx.run(cmd);
    if let Some(exit) = bundle::interrupted(ctx.signal) {
        return Some(Ok(exit));
    }
    match result {
        Ok(result) => Some(result),
        Err(Failure::Transfer) => None,
        Err(Failure::Closed(message)) => Some(output::closed(machine, message)),
        Err(Failure::Message(message)) => Some(output::closed(machine, &message)),
        Err(Failure::Invalid(message)) => {
            Some(output::failure(machine, "E_CONFIG_INVALID", &message))
        }
    }
}
