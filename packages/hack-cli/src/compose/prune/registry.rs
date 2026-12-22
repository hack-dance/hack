use super::*;
use crate::project::{self, registration, registry};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn missing(path: &Path) -> bool {
    path.is_absolute()
        && path.metadata().is_err_and(|e| {
            matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            )
        })
}

#[derive(Serialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Root {
    pub name: String,
    pub project_dir: PathBuf,
    pub reason: &'static str,
    #[serde(skip)]
    pub id: String,
    #[serde(skip)]
    pub repo_root: PathBuf,
}

#[derive(Serialize, Clone, PartialEq)]
pub(super) struct Worktree {
    pub name: String,
    pub path: PathBuf,
    pub reason: &'static str,
    #[serde(skip)]
    pub id: String,
    #[serde(skip)]
    root: PathBuf,
}

#[derive(Default)]
pub(super) struct Registry {
    pub roots: Vec<Root>,
    pub worktrees: Vec<Worktree>,
    pub allowed: BTreeMap<String, BTreeSet<PathBuf>>,
}

pub(super) fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

impl Registry {
    pub fn select(registry: &Value, filter: Option<&str>) -> Result<Self, String> {
        let mut plan = Self::default();
        let mut ids = BTreeMap::new();
        for (row, _) in registry::entries(registry) {
            *ids.entry(row["id"].as_str().unwrap_or_default())
                .or_insert(0usize) += 1;
        }
        for (row, name) in registry::entries(registry) {
            let key = project::slug(&name).unwrap_or_else(|| name.clone());
            if filter.is_some_and(|f| f != key) {
                continue;
            }
            if plan.allowed.contains_key(&key) {
                return Err(ambiguous(&key));
            }
            let id = row["id"].as_str().unwrap_or_default().to_string();
            if ids.get(id.as_str()).is_some_and(|count| *count > 1) {
                return Err(format!(
                    "Ambiguous project ID \"{id}\". Multiple registrations share this ID; inspect 'hack projects' before updating or removing an entry."
                ));
            }
            let repo_root = PathBuf::from(row["repoRoot"].as_str().unwrap_or_default());
            let project_dir = PathBuf::from(row["projectDir"].as_str().unwrap_or_default());
            let leaf = row["projectDirName"].as_str().unwrap_or(".hack");
            let mut dirs = BTreeSet::from([
                canonical(&repo_root),
                canonical(&repo_root.join(leaf)),
                canonical(&project_dir),
            ]);
            let gone = missing(&repo_root);
            for item in row["worktrees"].as_array().into_iter().flatten() {
                let Some(path) = item["path"].as_str().filter(|s| !s.is_empty()) else {
                    continue;
                };
                if item["lastSeenAt"].as_str().is_none_or(str::is_empty) {
                    continue;
                }
                let path = PathBuf::from(path);
                dirs.insert(canonical(&path));
                dirs.insert(canonical(&path.join(leaf)));
                if !gone && missing(&path) {
                    plan.worktrees.push(Worktree {
                        name: name.clone(),
                        id: id.clone(),
                        root: repo_root.clone(),
                        path,
                        reason: "missing worktree path",
                    });
                }
            }
            plan.allowed.insert(key, dirs);
            if gone {
                plan.roots.push(Root {
                    name,
                    id,
                    project_dir,
                    repo_root,
                    reason: "missing repo root",
                });
            }
        }
        Ok(plan)
    }

    pub fn apply(
        &mut self,
        home: &Path,
        filter: Option<&str>,
        signal: &AtomicUsize,
    ) -> Result<(), String> {
        if self.roots.is_empty() && self.worktrees.is_empty() {
            return Ok(());
        }
        let failure = || "Could not safely update the projects registry.".to_string();
        let dir = registration::directory(home, false).ok_or_else(failure)?;
        let mut edit = registration::Edit::begin(home, &dir).ok_or_else(failure)?;
        let now = Self::select(&edit.data, filter)?;
        // A path may have returned, or a registration may now refer to
        // another checkout. Remove only selections observed both times.
        self.roots.retain(|r| now.roots.contains(r));
        self.worktrees.retain(|r| now.worktrees.contains(r));
        if self.roots.is_empty() && self.worktrees.is_empty() {
            return Ok(());
        }
        let roots = self
            .roots
            .iter()
            .map(|r| r.id.as_str())
            .collect::<BTreeSet<_>>();
        let removed = self
            .worktrees
            .iter()
            .map(|r| (r.id.as_str(), r.path.as_path()))
            .collect::<BTreeSet<_>>();
        let rows = edit.data["projects"].as_array_mut().ok_or_else(failure)?;
        rows.retain_mut(|row| {
            let Some(id) = row["id"].as_str().map(str::to_string) else {
                return true;
            };
            if roots.contains(id.as_str()) {
                return false;
            }
            if let Some(entries) = row.get_mut("worktrees").and_then(Value::as_array_mut) {
                for item in &mut *entries {
                    if item["path"].is_string()
                        && item["lastSeenAt"].is_string()
                        && item.get("branch").is_none()
                    {
                        item["branch"] = Value::Null;
                    }
                }
                entries.retain(|e| {
                    e["path"]
                        .as_str()
                        .is_none_or(|p| !removed.contains(&(id.as_str(), Path::new(p))))
                });
            }
            true
        });
        edit.publish(|| {
            interrupted_exit(signal).is_none()
                && self.roots.iter().all(|r| missing(&r.repo_root))
                && self.worktrees.iter().all(|r| missing(&r.path))
        })
        .map_err(|_| failure())
    }
}
