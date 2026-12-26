//! Edits affect only saved intent. Never start, signal, stop, or inspect
//! the engine while holding the registry lock.
use super::{Listing, login, parse_marker};
use crate::{
    cli::Invocation,
    inputs, output,
    process::{QuitSignals, interrupted_exit},
    project::{
        self,
        registration::{self, Edit},
        registry,
    },
    settings, worktree,
};
use serde_json::{Value, json};
use std::{io, path::Path, process::ExitCode, sync::atomic::AtomicUsize};

type Outcome = io::Result<ExitCode>;
const CHOOSE: &str = "Select a registered project by name; run 'hack projects' to list projects.";
const PRIMARY: &str = "Autostart currently requires the primary checkout; run 'hack autostart add --branch <name>' there.";
const INVALID: &str = "Autostart state is invalid or newer than this CLI. Remove the marker with 'hack autostart remove' before adding it again. Values omitted.";

#[derive(Clone, Copy, PartialEq)]
enum Change {
    Add,
    Remove,
    Pause,
    Resume,
}
impl Change {
    fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::Add => (
                "add",
                "Autostart enabled on this machine. Install the login service with: hack daemon install",
            ),
            Self::Remove => ("remove", "Autostart removed on this machine."),
            Self::Pause => ("pause", "Autostart paused; running projects are unchanged."),
            Self::Resume => (
                "resume",
                "Autostart resumed; use 'hack up -d' to start a project now.",
            ),
        }
    }
}

fn selected(registry: &Value, name: Option<&str>, cwd: &Path) -> Option<Result<usize, String>> {
    let rows = registry["projects"].as_array()?;
    let index = if let Some(raw) = name {
        let name = match project::selector(raw) {
            Ok(n) => n,
            Err(msg) => return Some(Err(msg.into())),
        };
        let mut candidates = registry::entries(registry)
            .enumerate()
            .filter(|(_, (_, n))| project::slug(n).as_ref() == Some(&name));
        let Some((index, _)) = candidates.next() else {
            let label = if settings::trim(raw) == name {
                format!(" \"{name}\"")
            } else {
                String::new()
            };
            return Some(Err(format!(
                "Unknown project{label}. Run 'hack init' in that repo (or run 'hack projects' to see registered projects)."
            )));
        };
        if candidates.next().is_some() {
            return None;
        }
        index
    } else {
        let mut found = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            let root = Path::new(row["repoRoot"].as_str()?);
            if !root.is_absolute() {
                return None;
            }
            let mut contains = cwd.starts_with(root);
            if let Some(list) = row.get("worktrees") {
                for item in list.as_array()? {
                    let path = Path::new(item["path"].as_str()?);
                    if !path.is_absolute() {
                        return None;
                    }
                    contains |= cwd.starts_with(path);
                }
            }
            if contains {
                found.push((i, root));
            }
        }
        found.sort_by_key(|(_, root)| {
            std::cmp::Reverse(root.to_string_lossy().encode_utf16().count())
        });
        let Some(&(i, root)) = found.first() else {
            return Some(Err(CHOOSE.into()));
        };
        if found.get(1).is_some_and(|(_, other)| *other == root) {
            return Some(Err(CHOOSE.into()));
        }
        i
    };
    (rows
        .iter()
        .filter(|row| row["id"] == rows[index]["id"])
        .count()
        == 1)
        .then_some(Ok(index))
}

fn mask(data: &mut Value, paused: bool) -> Option<()> {
    if let Some(policy) = data.get_mut("autostartGlobal") {
        if !policy["paused"].is_boolean() || policy.get("invalid").is_some() {
            return None;
        }
        login(&policy["loginRun"])?;
        policy["paused"] = json!(paused);
    } else {
        data["autostartGlobal"] = json!({
          "paused":paused,
          "loginRun":{"runId":null,"bootId":null,"inProgress":false,"waitingForEngine":false,
          "startedAt":null,"pending":[],"started":[],"failed":[]}
        });
    }
    Some(())
}

/// Selection can originate in a subdirectory. Reject a linked parent
/// repository even when the current directory has no local Git marker.
pub(crate) fn primary(root: &Path, signal: &AtomicUsize) -> Option<bool> {
    if !root.is_absolute() || root.canonicalize().ok()? != root {
        return None;
    }
    for parent in root.ancestors() {
        if !inputs::absent(&parent.join(".git")) {
            return Some(worktree::linked(parent, signal)?.is_none());
        }
    }
    Some(true)
}

fn primary_pair(cwd: &Path, repo: &Path, signal: &AtomicUsize) -> Option<bool> {
    Some(primary(cwd, signal)? && primary(repo, signal)?)
}

pub(crate) fn valid_marker(marker: &Value) -> bool {
    parse_marker(marker).is_some()
        && marker
            .get("invalid")
            .is_none_or(|x| x == false || x.is_null())
}

pub(crate) fn enable(row: &mut Value, branch: Option<&str>) {
    if row.get("autostart").is_some() {
        row["autostart"]["branch"] = json!(branch);
        row["autostart"]["paused"] = json!(false);
    } else {
        row["autostart"] =
            json!({"branch":branch,"paused":false,"lastResult":null,"lastAttemptBootId":null});
    }
}

pub fn change(cmd: &Invocation) -> Option<Outcome> {
    if !cmd.only(&["@project", "project", "branch", "no-interactive", "json"]) {
        return None;
    }
    let action = match cmd.path.as_str() {
        "autostart add" => Change::Add,
        "autostart remove" => Change::Remove,
        "autostart pause" => Change::Pause,
        "autostart resume" => Change::Resume,
        _ => return None,
    };
    let json = cmd.flag("json");
    let usage = |message: &str| output::usage(json, &cmd.path, message);
    let name = match (cmd.value("project"), cmd.value("@project")) {
        (Some(_), Some(_)) => {
            return Some(usage(
                "Use either a project argument or --project, not both.",
            ));
        }
        (a, b) => a.or(b),
    };
    if let Some(raw) = name
        && let Err(msg) = project::selector(raw)
    {
        return Some(usage(msg));
    }
    let all = name.is_none() && matches!(action, Change::Pause | Change::Resume);
    let cwd = std::env::current_dir().ok()?;
    let root = registration::home()?;
    let signals = QuitSignals::listen().ok()?;
    let signal = &signals.status;
    if !all && inputs::absent(&root) {
        return Some(usage(
            &selected(&json!({"projects":[]}), name, &cwd)?.err()?,
        ));
    }
    let directory = registration::directory(&root, all)?;
    let mut edit = Edit::begin(&root, &directory)?;
    let path = root.join("projects.json");
    let checked = if inputs::absent(&path) { &root } else { &path };
    if inputs::trusted(checked, signal).is_none() {
        return interrupted_exit(signal).map(Ok);
    }
    let mut check_root = None;
    let mut write = true;
    let chosen = if all {
        mask(&mut edit.data, action == Change::Pause)?;
        None
    } else {
        let i = match selected(&edit.data, name, &cwd)? {
            Ok(i) => i,
            Err(msg) => return Some(usage(&msg)),
        };
        let row = &mut edit.data["projects"][i];
        let valid = row.get("autostart").is_none_or(valid_marker);
        match action {
            Change::Remove => {
                row.as_object_mut()?.remove("autostart");
            }
            Change::Pause | Change::Resume => {
                if valid && row.get("autostart").is_some() {
                    row["autostart"]["paused"] = json!(action == Change::Pause);
                } else {
                    write = false;
                }
            }
            Change::Add => {
                let repo = std::path::PathBuf::from(row["repoRoot"].as_str()?);
                let allowed = primary_pair(&cwd, &repo, signal);
                if let Some(exit) = interrupted_exit(signal) {
                    return Some(Ok(exit));
                }
                if !allowed? {
                    return Some(usage(PRIMARY));
                }
                let branch = match cmd.value("branch").map(project::selector).transpose() {
                    Ok(branch) => branch,
                    Err(_) => {
                        return Some(usage(
                            "Invalid --branch value; use a branch alias containing letters or digits.",
                        ));
                    }
                };
                if !valid {
                    return Some(output::failure(json, "E_CONFIG_INVALID", INVALID));
                }
                if row.get("autostartRequiresReview").is_some() {
                    return None;
                }
                check_root = Some(repo);
                enable(row, branch.as_deref());
            }
        }
        Some(i)
    };
    if write
        && let Some(policy) = edit.data.get_mut("autostartGlobal")
        && policy["paused"].is_boolean()
        && login(&policy["loginRun"]).is_some()
        && policy["loginRun"].get("waitingForEngine").is_none()
    {
        policy["loginRun"]["waitingForEngine"] = json!(false);
    }
    let (action, message) = action.label();
    let response = if json {
        Some(Listing::new(&edit.data, action, chosen)?)
    } else {
        None
    };
    if let Some(exit) = interrupted_exit(signal) {
        return Some(Ok(exit));
    }
    if write
        && edit
            .publish(|| {
                inputs::trusted(checked, signal).is_some()
                    && check_root
                        .as_ref()
                        .is_none_or(|repo| primary_pair(&cwd, repo, signal) == Some(true))
                    && interrupted_exit(signal).is_none()
            })
            .is_err()
    {
        if let Some(exit) = interrupted_exit(signal) {
            return Some(Ok(exit));
        }
        return Some(output::failure(
            json,
            "E_CONFIG_INVALID",
            "Could not safely update the projects registry.",
        ));
    }
    Some(
        match response {
            Some(data) => output::result(data),
            None => output::text(message),
        }
        .map(|_| ExitCode::SUCCESS),
    )
}
