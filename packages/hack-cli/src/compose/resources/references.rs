//! Validate the full checkout set, including worktrees, before claiming
//! that a volume is detached. All reads here must leave journals untouched.
use super::super::{log_snapshot::lifecycle, target};
use crate::{
    inputs,
    project::{self, registry},
    saved::{Directory, Record},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

const HELP: &str = "Run hack projects prune for a deleted checkout, or remount its drive.";
pub(super) struct Problem(pub &'static str, pub String);

#[derive(Default)]
pub(super) struct References {
    bases: BTreeSet<String>,
    runs: BTreeSet<String>,
    unknown: Option<Problem>,
    pub checkouts: BTreeMap<PathBuf, String>,
}

fn strict(rows: &Value) -> Option<()> {
    if registry::entries(rows).count() != rows.get("projects")?.as_array()?.len() {
        return None;
    }
    for (row, _) in registry::entries(rows) {
        if let Some(worktrees) = row.get("worktrees") {
            for worktree in worktrees.as_array()? {
                for key in ["path", "lastSeenAt"] {
                    if worktree[key].as_str()?.is_empty() {
                        return None;
                    }
                }
            }
        }
    }
    Some(())
}

fn names(dir: &Path, runs: &mut BTreeSet<String>) -> Option<()> {
    let internal = dir.join(".internal");
    if inputs::absent(&internal) {
        return Some(());
    }
    let saved = Directory::hold(&internal, false)?;
    let state = internal.join("runtime-state.json");
    if !inputs::absent(&state) {
        let file = Record::registry(&state, 1024 * 1024)?;
        let doc: Value = serde_json::from_slice(file.contents()).ok()?;
        for entry in doc["entries"].as_array()? {
            runs.insert(entry["composeProject"].as_str()?.into());
        }
        file.registry_unchanged()?;
    }
    let root = internal.join("lifecycle");
    if !inputs::absent(&root) {
        let held = Directory::hold(&root, false)?;
        runs.extend(lifecycle::journal(&root)?.into_keys());
        held.check()?;
    }
    saved.check()
}

impl References {
    pub fn read(signal: &AtomicUsize) -> Self {
        let mut index = Self::default();
        let Some(path) = project::registration::home()
            .and_then(|p| crate::settings::absolute(&p.join("projects.json")))
        else {
            index.unknown = Some(Problem(
                "registry_unknown",
                "The project registry or a registered checkout could not be verified.".into(),
            ));
            return index;
        };
        let invalid = || {
            Problem(
                "registry_unknown",
                format!(
                    "The projects registry at {} could not be verified. {HELP}",
                    quoted(&path)
                ),
            )
        };
        let Some(file) = Record::registry(&path, 16 * 1024 * 1024) else {
            index.unknown = Some(invalid());
            return index;
        };
        let trusted = crate::inputs::trusted(&path, signal);
        let Some(rows) = trusted.and_then(|_| registry::parse(file.contents())) else {
            index.unknown = Some(invalid());
            return index;
        };
        let mut checkouts = vec![];
        for (row, name) in registry::entries(&rows) {
            index.bases.insert(name.clone());
            let root = PathBuf::from(row["repoRoot"].as_str().unwrap_or_default());
            index.checkouts.insert(root.clone(), name.clone());
            checkouts.push((
                root,
                PathBuf::from(row["projectDir"].as_str().unwrap_or_default()),
            ));
            for wt in row["worktrees"].as_array().into_iter().flatten() {
                if let Some(path) = wt["path"].as_str() {
                    let dir =
                        Path::new(path).join(row["projectDirName"].as_str().unwrap_or_default());
                    index.checkouts.insert(path.into(), name.clone());
                    checkouts.push((path.into(), dir));
                }
            }
        }
        if strict(&rows).is_none() {
            index.unknown = Some(invalid());
            return index;
        }
        for (root, dir) in checkouts {
            if !root.is_dir() {
                index.unknown = Some(Problem(
                    "registry_unknown",
                    format!(
                        "The registered checkout {} is unavailable. {HELP}",
                        quoted(&root)
                    ),
                ));
                break;
            }
            if index.include(&root, &dir, signal).is_none() {
                index.unknown = Some(Problem(
                    "state_unknown",
                    format!(
                        "Could not verify configuration or run state at {}. {HELP}",
                        quoted(&root)
                    ),
                ));
                break;
            }
        }
        if file.registry_unchanged().is_none() {
            index.unknown = Some(invalid());
        }
        index
    }
    fn include(&mut self, root: &Path, dir: &Path, signal: &AtomicUsize) -> Option<()> {
        if !dir.is_dir() || !root.is_absolute() || !dir.is_absolute() {
            return None;
        }
        names(dir, &mut self.runs)?;
        if inputs::absent(&dir.join("docker-compose.yml")) {
            return Some(());
        }
        let project = project::Project::exact(root, dir)?;
        self.bases.extend(target::resource_names(&project, signal)?);
        project.unchanged().then_some(())
    }
    pub fn lookup(&self, name: &str) -> Option<Problem> {
        if let Some(Problem(code, why)) = &self.unknown {
            return Some(Problem(code, why.clone()));
        }
        if self.runs.contains(name) {
            return Some(Problem(
                "run_reference",
                "A runtime or lifecycle record still references this Compose project.".into(),
            ));
        }
        if self.bases.contains(name)
            || name
                .match_indices('-')
                .any(|(i, _)| name[i..].starts_with("--") && self.bases.contains(&name[..i]))
        {
            return Some(Problem(
                "registry_reference",
                "A registered checkout or worktree still maps to this Compose project.".into(),
            ));
        }
        None
    }
}
fn quoted(path: &Path) -> String {
    serde_json::to_string(path).unwrap_or_else(|_| "unknown".into())
}
