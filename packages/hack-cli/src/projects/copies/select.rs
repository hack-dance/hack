//! A saved checkout may have moved, changed branches or become a project
//! in its own right. Only the selected root may bring an unregistered
//! worktree into the report. An enclosing tree is never a missing peer.
use super::*;
use crate::{project::registry, worktree};
use sha1::{Digest, Sha1};
use std::collections::HashSet;

#[derive(PartialEq)]
pub(in crate::projects) struct Tree {
    pub path: PathBuf,
    pub branch: Option<String>,
}
pub(in crate::projects) fn trees(root: &Path, signal: &AtomicUsize) -> Vec<Tree> {
    let Some(raw) = worktree::git(root, &["worktree", "list", "--porcelain", "-z"], signal) else {
        return vec![];
    };
    // Older git wrappers can still emit line-delimited porcelain.
    let (entries, fields) = if raw.contains('\0') {
        ("\0\0", '\0')
    } else {
        ("\n\n", '\n')
    };
    raw.split(entries)
        .filter_map(|entry| {
            let mut lines = entry.split(fields);
            let path = Path::new(lines.next()?.strip_prefix("worktree ")?);
            if !path.is_absolute() {
                return None;
            }
            let branch = lines
                .find_map(|s| s.strip_prefix("branch refs/heads/"))
                .map(str::to_owned);
            Some(Tree {
                path: canonical(path),
                branch,
            })
        })
        .collect()
}

pub(super) fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}
pub(in crate::projects) fn automatic(branch: &str, trees: &[Tree]) -> Option<String> {
    let name = project::slug(branch)?;
    let collision = trees
        .iter()
        .filter_map(|tree| tree.branch.as_deref())
        .any(|other| other != branch && project::slug(other).as_ref() == Some(&name));
    Some(if collision {
        let hash = format!(
            "{:x}",
            hack_runtime_core::Hex(Sha1::digest(branch.as_bytes()))
        );
        format!("{name}-{}", &hash[..4])
    } else {
        name
    })
}

pub(super) struct Selection {
    pub name: String,
    pub checkouts: Vec<Checkout>,
    trees: Vec<Tree>,
}

impl Selection {
    pub fn automatic(&self, checkout: &Checkout, inputs: &Inputs) -> Option<String> {
        if checkout.primary() || inputs.authored || inputs.config["worktree"]["autoBranch"] == false
        {
            return None;
        }
        automatic(checkout.branch.as_deref()?, &self.trees)
    }

    pub fn read(
        project: &Project,
        config: &Value,
        cmd: &Invocation,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let trees = trees(&project.root, signal);
        let root = &project.root;
        let relative = trees
            .iter()
            .filter_map(|t| root.strip_prefix(&t.path).ok())
            .min_by_key(|p| p.components().count());
        let peers: IndexMap<_, _> = trees
            .iter()
            .enumerate()
            .map(|(index, tree)| {
                let path = relative
                    .filter(|r| !r.as_os_str().is_empty())
                    .map_or_else(|| tree.path.clone(), |r| tree.path.join(r));
                (path, index)
            })
            .collect();
        let registry = registry::read(&settings::config_path()?.with_file_name("projects.json"))?;
        let entries = registry::entries(&registry)
            .filter_map(|(row, _)| {
                let path = Path::new(row["repoRoot"].as_str()?);
                path.is_absolute().then(|| (row, canonical(path)))
            })
            .collect::<Vec<_>>();
        let named = cmd.value("project").and_then(project::slug);
        let registered = entries
            .iter()
            .filter_map(|(row, path)| {
                let rank = if let Some(name) = &named {
                    if path != root || project::slug(row["name"].as_str()?).as_ref() != Some(name) {
                        return None;
                    }
                    0
                } else if path == root {
                    0
                } else if links(row).any(|(path, _)| path == root) {
                    1
                } else if peers.contains_key(path) {
                    if row["name"] == config["name"] { 2 } else { 3 }
                } else {
                    return None;
                };
                Some((rank, *row))
            })
            .min_by_key(|(rank, _)| *rank)
            .map_or(&Value::Null, |(_, row)| row);
        if named.is_some() && registered.is_null() {
            return None;
        }
        let name = registered["name"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| project::slug(project.label()))?;
        let dir_name = registered["projectDirName"]
            .as_str()
            .unwrap_or(project.dir.file_name()?.to_str()?);
        let foreign: HashSet<_> = entries
            .iter()
            .filter(|(row, _)| !std::ptr::eq(*row, registered))
            .map(|(_, p)| p)
            .collect();
        let mut candidates = vec![];
        if let Some(path) = registered["repoRoot"].as_str() {
            candidates.push((Path::new(path), true, None));
            candidates.extend(links(registered).map(|(path, branch)| (path, false, branch)));
        }
        candidates.push((root.as_path(), true, None));
        let mut roots = HashSet::new();
        let mut names = IndexMap::<String, usize>::new();
        let mut checkouts = vec![];
        for (path, primary, saved) in candidates {
            let path = canonical(path);
            if (!primary && foreign.contains(&path)) || !roots.insert(path.clone()) {
                continue;
            }
            let (primary, branch) = match peers.get(&path) {
                Some(&i) => (i == 0, trees[i].branch.clone()),
                None => (primary, saved.map(str::to_owned)),
            };
            let label = if primary {
                "primary"
            } else {
                branch.as_deref().unwrap_or("worktree")
            };
            let count = names.entry(label.to_string()).or_default();
            *count += 1;
            let name = if *count == 1 {
                label.to_owned()
            } else {
                format!("{label} ({count})")
            };
            checkouts.push(Checkout {
                dir: path.join(dir_name),
                root: path,
                name,
                kind: if primary { "primary" } else { "worktree" },
                branch,
            });
        }
        Some(Self {
            name,
            checkouts,
            trees,
        })
    }
}
fn links(row: &Value) -> impl Iterator<Item = (&Path, Option<&str>)> {
    row["worktrees"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let path = Path::new(v["path"].as_str()?);
            path.is_absolute().then_some((path, v["branch"].as_str()))
        })
}
