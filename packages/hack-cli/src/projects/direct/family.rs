//! Cwd and inventory discoveries may touch a registered Git family.
//! Read Git before taking the registry lock and recheck only local file
//! identities during publication. A branch switch invalidates the edit.
use super::{AtomicUsize, Path, PathBuf, Project, Value, registration, registry};
use crate::{output, worktree};
use std::{collections::HashSet, os::unix::fs::MetadataExt};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(super) fn recent(value: &Value) -> bool {
    value
        .as_str()
        .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
        .is_some_and(|last| {
            (0..60_000).contains(&(OffsetDateTime::now_utc() - last).whole_milliseconds())
        })
}

#[derive(PartialEq)]
struct Stamp(u64, u64, i64, i64);
fn stamp(path: &Path) -> Option<Stamp> {
    let m = path.symlink_metadata().ok()?;
    m.is_file()
        .then_some(Stamp(m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
}

pub(super) struct Family {
    primary: Project,
    repo: worktree::Repository,
    files: Vec<(PathBuf, Stamp)>,
    peers: Vec<PathBuf>,
}

impl Family {
    pub(super) fn touch(
        registry: &mut Value,
        project: &Project,
        name: &str,
        config: &Value,
        live: bool,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let repo = worktree::repository(&project.root, signal)??;
        let root = repo.common().parent()?;
        if repo.root != project.root || repo.common() != root.join(".git") {
            return None;
        }
        let primary = Project::exact(root, &root.join(".hack"))?;
        let row = {
            let mut hits = registry::entries(registry).filter(|(_, registered)| registered == name);
            let (row, _) = hits.next()?;
            if hits.next().is_some() {
                return None;
            }
            row
        };
        let id = row["id"].as_str()?;
        if row["name"] != name
            || row["repoRoot"] != root.to_str()?
            || row["projectDir"] != primary.dir.to_str()?
            || row["projectDirName"] != ".hack"
            || project.dir != project.root.join(".hack")
            || !primary.unchanged()
        {
            return None;
        }
        let destination = project.root.to_str()?;
        let incoming = project.dir.to_str()?;
        if registry::entries(registry).any(|(other, _)| {
            !std::ptr::eq(row, other)
                && (other["id"] == id
                    || other["projectDir"] == incoming
                    || other["projectDir"] == row["projectDir"]
                    || other["worktrees"]
                        .as_array()
                        .is_some_and(|items| items.iter().any(|r| r["path"] == destination)))
        }) {
            return None;
        }
        let mut peers = Vec::new();
        let mut seen = HashSet::new();
        if let Some(entries) = row.get("worktrees") {
            for entry in entries.as_array()? {
                let path = Path::new(entry["path"].as_str()?);
                // Pruning missing paths is a separate operation.
                if !path.is_absolute()
                    || path == root
                    || !seen.insert(path)
                    || !path.symlink_metadata().ok()?.is_dir()
                    || path.canonicalize().ok()? != path
                {
                    return None;
                }
                peers.push(path.to_owned());
            }
        }
        let mut files = Vec::new();
        let linked = root != project.root;
        let branch = if linked {
            for path in [
                project.root.join(".git"),
                repo.admin().join("gitdir"),
                repo.admin().join("commondir"),
                repo.admin().join("HEAD"),
            ] {
                files.push((path.clone(), stamp(&path)?));
            }
            worktree::observe(&project.root, false, signal)?.git_branch
        } else {
            let dev = config
                .get("dev_host")
                .or_else(|| config.get("devHost"))
                .and_then(Value::as_str)
                .map(crate::settings::trim)
                .filter(|s| !s.is_empty());
            if row["devHost"].as_str() != dev {
                return None;
            }
            None
        };
        let binding = Self {
            primary,
            repo,
            files,
            peers,
        };
        if !binding.verify(signal) {
            return None;
        }
        let index = registry["projects"]
            .as_array()?
            .iter()
            .position(|v| std::ptr::eq(v, row))?;
        let entry = &mut registry["projects"][index];
        if linked {
            let fresh = entry["worktrees"].as_array().is_some_and(|entries| {
                entries.iter().any(|e| {
                    e["path"] == destination
                        && e["branch"].as_str() == branch.as_deref()
                        && recent(&e["lastSeenAt"])
                })
            });
            if live || !fresh {
                registration::remember(entry, destination, branch.as_deref())?;
            }
        } else if live || !recent(&entry["lastSeenAt"]) {
            entry["lastSeenAt"] = Value::String(output::now());
        }
        Some(binding)
    }

    pub(super) fn verify(&self, signal: &AtomicUsize) -> bool {
        self.repo.unchanged(signal) && self.current()
    }
    pub(super) fn current(&self) -> bool {
        self.primary.unchanged()
            && self.repo.still_bound()
            && self
                .files
                .iter()
                .all(|(path, prior)| stamp(path).as_ref() == Some(prior))
            && self
                .peers
                .iter()
                .all(|root| root.symlink_metadata().is_ok_and(|m| m.is_dir()))
    }
}
