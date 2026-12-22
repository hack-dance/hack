//! Read-only discovery shared by upgrade check and snapshot. Include a
//! worktree even if the primary checkout has disappeared.
use crate::{
    project::{REGISTRY_LIMIT, registry},
    settings,
};
use serde_json::Value;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone)]
pub(super) struct Checkout {
    pub name: String,
    pub project: String,
    pub root: PathBuf,
    pub dir: PathBuf,
    pub folder: String,
}

pub(super) enum State {
    Missing(String),
    Unreadable(String),
    Live(Value),
}

fn check_dir(path: &Path, description: &str) -> Option<State> {
    match path.metadata() {
        Ok(m) if m.is_dir() => None,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Some(State::Missing(format!("{description} is gone")))
        }
        _ => Some(State::Unreadable(format!("{description} cannot be read"))),
    }
}

impl Checkout {
    pub fn classify(&self) -> State {
        if let Some(problem) = check_dir(&self.root, "repo root")
            .or_else(|| check_dir(&self.dir, &format!("{}/", self.folder)))
        {
            return problem;
        }
        for name in ["hack.config.json", "hack.toml", "docker-compose.yml"] {
            let data = match settings::read_regular(&self.dir.join(name), 1024 * 1024) {
                Ok(data) => data,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => {
                    return State::Unreadable(format!(
                        "{name} cannot be read (or is not a regular file)"
                    ));
                }
            };
            if name == "hack.config.json" {
                return match serde_json::from_str(&String::from_utf8_lossy(&data)) {
                    Ok(doc) => State::Live(doc),
                    Err(_) => State::Unreadable(format!("{name} is not valid JSON")),
                };
            }
            if name == "hack.toml" {
                return State::Live(
                    toml::from_str(&String::from_utf8_lossy(&data)).unwrap_or(Value::Null),
                );
            }
            return State::Live(Value::Null);
        }
        State::Missing(
            "its config (hack.config.json, hack.toml or docker-compose.yml) is gone".into(),
        )
    }
}

#[derive(Default)]
pub(super) struct Checkouts {
    pub registered: Vec<Checkout>,
    pub projects: usize,
    pub rejected: usize,
}

fn worktree(row: &Value) -> Option<PathBuf> {
    row["lastSeenAt"].as_str().filter(|s| !s.is_empty())?;
    let path = row["path"].as_str().filter(|s| !s.is_empty())?;
    settings::absolute(Path::new(path))
}

pub(super) fn read(path: &Path) -> Option<Checkouts> {
    if fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return Some(Checkouts::default());
    }
    inspect(path).ok()
}

pub(super) fn inspect(path: &Path) -> Result<Checkouts, &'static str> {
    let data = settings::read_regular(path, REGISTRY_LIMIT).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => "absent",
        _ => "unreadable",
    })?;
    parse(&data).ok_or("invalid")
}

fn parse(data: &[u8]) -> Option<Checkouts> {
    let mut out = Checkouts::default();
    let doc = registry::parse(data)?;
    out.rejected = doc["projects"].as_array()?.len();
    for (row, _) in registry::entries(&doc) {
        let name = settings::trim(row["name"].as_str()?);
        let folder = row["projectDirName"].as_str()?;
        out.rejected -= 1;
        out.projects += 1;
        out.registered.push(Checkout {
            project: name.into(),
            name: name.into(),
            root: settings::absolute(Path::new(row["repoRoot"].as_str()?))?,
            dir: settings::absolute(Path::new(row["projectDir"].as_str()?))?,
            folder: folder.into(),
        });
        let Some(trees) = row.get("worktrees") else {
            continue;
        };
        let Some(list) = trees.as_array() else {
            out.rejected += 1;
            continue;
        };
        for tree in list {
            if let Some(root) = worktree(tree) {
                let label = root.file_name().unwrap_or_default().to_string_lossy();
                out.registered.push(Checkout {
                    project: name.into(),
                    name: format!("{name} (worktree {label})"),
                    dir: root.join(folder),
                    root,
                    folder: folder.into(),
                });
            } else {
                out.rejected += 1
            }
        }
    }
    Some(out)
}
