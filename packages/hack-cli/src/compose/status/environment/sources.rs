//! Source timestamps are advisory. Observe names and file metadata only,
//! including key locations. Never open or provision a key to show status.
use crate::{inputs, output, project::Project, worktree};
use hack_runtime_core::project::env_key_filename;
use std::{
    collections::HashSet,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

pub(super) struct Sources {
    pub modern: bool,
    pub modified: Vec<String>,
}

struct Probe<'a> {
    project: &'a Project,
    threshold: i128,
    labels: HashSet<String>,
}

impl Probe<'_> {
    fn newer(&self, m: &fs::Metadata) -> bool {
        i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec()) > self.threshold
    }

    fn check(&mut self, path: PathBuf, fallback: &str) -> Option<()> {
        if inputs::absent(&path) {
            return Some(());
        }
        let m = fs::symlink_metadata(&path).ok()?;
        if !m.is_file() {
            return None;
        }
        if self.newer(&m) {
            let label = match path.strip_prefix(&self.project.root) {
                Ok(relative) => relative.to_str()?,
                Err(_) => fallback,
            };
            self.labels.insert(label.to_owned());
        }
        Some(())
    }

    // The resolver probes the checkout key, then the shared one. If a
    // shared key supplies this worktree, its first label is "env key".
    // Only the resolver can tell a usable key from whitespace or a refusal.
    fn external_key(&mut self, path: &Path, empty_label: Option<&str>) -> Option<()> {
        if inputs::absent(path) {
            return Some(());
        }
        let metadata = path.symlink_metadata().ok()?;
        if !metadata.is_file() {
            return None;
        }
        if self.newer(&metadata) {
            if metadata.len() > 0 {
                return None;
            }
            if let Some(label) = empty_label {
                self.labels.insert(label.into());
            }
        }
        Some(())
    }

    fn overlay(&mut self, dir: &Path, name: Option<&str>) -> Option<()> {
        for file in ["hack.env.default.yaml", "hack.env.local.yaml"] {
            self.check(dir.join(file), "primary checkout env overlay")?;
        }
        if let Some(name) = name {
            for suffix in [".yaml", ".local.yaml"] {
                self.check(
                    dir.join(format!("hack.env.{name}{suffix}")),
                    "primary checkout env overlay",
                )?;
            }
        }
        self.check(dir.join(env_key_filename()), "primary checkout env key")
    }
}

fn modern(dir: &Path) -> Option<bool> {
    let mut found = false;
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let name = name.to_str()?;
        if name.starts_with("hack.env.") && name.ends_with(".yaml") {
            if !entry.file_type().ok()?.is_file() {
                return None;
            }
            found = true;
        }
    }
    Some(found)
}

impl Sources {
    pub fn observe(
        project: &Project,
        name: Option<&str>,
        started_ms: i128,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let mut check = Probe {
            project,
            threshold: (started_ms + 1) * 1_000_000,
            labels: HashSet::new(),
        };
        let dir = &project.dir;
        let root = &project.root;
        let yaml = modern(dir)?;
        let checkout = match worktree::enclosing(root)? {
            None => None,
            Some(base) if base == root => Some(worktree::linked(root, signal)??),
            Some(_) => return None,
        };
        if let Some(checkout) = &checkout
            && !yaml
            && !inputs::absent(&checkout.primary.join(".hack"))
        {
            // An inherited-only selection depends on the effective Git
            // inheritance policy and tracked-local classification.
            return None;
        }
        if yaml {
            check.overlay(dir, name)?;
            let key = env_key_filename();
            let local = root.join(key);
            let common = match &checkout {
                Some(linked) => {
                    check.overlay(&linked.primary.join(".hack"), name)?;
                    // Whether a primary key supplies this worktree depends
                    // on the key resolver. Never infer that from existence.
                    if !inputs::absent(&linked.primary.join(key)) {
                        return None;
                    }
                    Some(linked.primary.join(".git"))
                }
                None => root
                    .ancestors()
                    .map(|p| p.join(".git"))
                    .find(|git| !inputs::absent(git)),
            };
            if let Some(git) = common {
                // The repository's primary key may win for a nested project.
                // Its existence alone cannot tell us which input was used.
                if checkout.is_none()
                    && git.parent()? != root
                    && !inputs::absent(&git.parent()?.join(key))
                {
                    return None;
                }
                let shared = git.join(key);
                if !inputs::absent(&shared) {
                    // An ordinary directory named .git is insufficient
                    // evidence that Git actually uses this common directory.
                    if !git.symlink_metadata().ok()?.is_dir()
                        || (checkout.is_none()
                            && worktree::linked(git.parent()?, signal)?.is_some())
                    {
                        return None;
                    }
                    if shared.starts_with(root) {
                        // Either probe gives the same project-relative path.
                        check.check(shared, "shared env key")?;
                    } else {
                        check.external_key(&shared, Some("shared env key"))?;
                    }
                }
            }
            check.external_key(&local, None)?;
        } else {
            for file in [".env", "hack.env.json"] {
                check.check(dir.join(file), file)?;
            }
            if let Some(name) = name {
                check.check(dir.join(format!(".env.{name}")), ".env")?;
            }
        }
        if let Some(linked) = &checkout
            && !linked.unchanged(root, signal)
        {
            return None;
        }
        let mut modified: Vec<_> = check.labels.into_iter().collect();
        modified.sort_by(|a, b| output::locale_cmp(a, b));
        Some(Self {
            modern: yaml,
            modified,
        })
    }
}
