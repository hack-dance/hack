//! Resolve the selected file and all registered paths that can open it.
//! No provider or file mutation belongs in registry discovery.
use super::{Error, Result, refuse};
use crate::{config, inputs, project::registry, settings};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(PartialEq)]
pub(super) struct Location {
    pub configured: PathBuf,
    pub canonical: PathBuf,
    pub key: PathBuf,
}
impl Location {
    pub fn display(&self) -> String {
        let path = self.canonical.display();
        if self.canonical == self.configured {
            path.to_string()
        } else {
            format!("{path} (configured as {})", self.configured.display())
        }
    }
}

fn project(start: &Path) -> Result<Option<PathBuf>> {
    let start = start.canonicalize().map_err(|_| Error::Changed)?;
    if !start.is_dir() {
        return Err(Error::Changed);
    }
    use config::legacy::{Family, discover};
    match discover(&start).ok_or(Error::Changed)? {
        Family::Conflict => Err(refuse(inputs::CONFLICT)),
        Family::Native => Err(refuse(
            "E_NATIVE_PROJECT_UNSUPPORTED: Store retirement requires a legacy project or an explicit path outside a project. Nothing was moved.",
        )),
        Family::Compose(selected) => Ok(Some(selected.dir)),
        Family::Absent => Ok(None),
    }
}

fn path(raw: &str, project: Option<&Path>) -> Option<PathBuf> {
    let raw = settings::trim(raw);
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with('/') {
        return Some(PathBuf::from(raw));
    }
    let home = PathBuf::from(settings::var("HOME")?);
    if !home.is_absolute() {
        return None;
    }
    let p = if raw == "~/.hack" || raw.starts_with("~/.hack/") {
        settings::home()?.join(raw.strip_prefix("~/.hack/").unwrap_or(""))
    } else if raw == "~" {
        home
    } else if let Some(name) = raw.strip_prefix("~/") {
        home.join(name)
    } else {
        project.and_then(Path::parent).unwrap_or(&home).join(raw)
    };
    // Normalize only lexical relative paths, before following directory links.
    let mut result = PathBuf::new();
    for part in p.components() {
        match part {
            std::path::Component::ParentDir => {
                result.pop();
            }
            std::path::Component::CurDir => (),
            _ => result.push(part.as_os_str()),
        }
    }
    Some(result)
}

pub(crate) fn selected(
    global: &Path,
    dir: Option<&Path>,
    purpose: config::BackendPurpose,
) -> Option<Option<(PathBuf, PathBuf)>> {
    let Some((store, key)) = config::file_backend(global, dir, purpose)? else {
        return Some(None);
    };
    Some(Some((path(&store, dir)?, path(&key, dir)?)))
}

pub(super) fn global() -> Result<PathBuf> {
    settings::config_path()
        .and_then(|p| settings::absolute(&p))
        .ok_or(Error::Changed)
}

pub(super) fn resolve(start: &Path, global: &Path) -> Result<Location> {
    let dir = project(start)?;
    let file=selected(global,dir.as_deref(),config::BackendPurpose::Select).ok_or_else(||{
        refuse("The Hack config that selects the secret store does not parse or cannot be read, so which secret store is selected is unknown. Nothing was moved. Fix that config, then run hack doctor and retry.")
    })?;
    let Some((configured, key)) = file else {
        return Err(refuse(
            "No encrypted file secret store is configured here (the backend is the OS keychain); nothing was moved.",
        ));
    };
    let name = configured.display();
    if inputs::absent(&configured) {
        return Err(refuse(format!(
            "There is no encrypted secret store with entries at {name}; nothing was moved."
        )));
    }
    let meta = configured.symlink_metadata().map_err(|_| Error::Changed)?;
    if meta.is_symlink() {
        return Err(refuse(format!(
            "The configured store path {name} is itself a symlink, which Hack refuses as a store; nothing was moved."
        )));
    }
    if !meta.is_file() {
        return Err(Error::Changed);
    }
    let canonical = configured.canonicalize().map_err(|_| Error::Changed)?;
    if key.metadata().is_ok_and(|m| same(&m, &meta)) {
        return Err(refuse(format!(
            "The encrypted secret store at {name} is its own key file ({}). Nothing was moved.",
            key.display()
        )));
    }
    Ok(Location {
        configured,
        canonical,
        key,
    })
}

fn same(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[derive(Default, PartialEq)]
pub(super) struct Readers {
    pub keys: BTreeMap<PathBuf, BTreeSet<String>>,
    pub unchecked: usize,
    pub missing: usize,
    pub invalid: bool,
}
impl Readers {
    fn check(&mut self, dir: &Path, name: &str, global: &Path, store: &fs::Metadata) {
        let present = dir.metadata();
        if !dir.is_absolute() || !present.as_ref().is_ok_and(fs::Metadata::is_dir) {
            self.unchecked += 1;
            if present.is_err_and(|e| {
                matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                )
            }) {
                self.missing += 1
            }
            return;
        }
        match selected(global, Some(dir), config::BackendPurpose::FindOpener) {
            None => self.unchecked += 1,
            Some(None) => (),
            Some(Some((path, key))) => match path.metadata() {
                Ok(other) if same(&other, store) => {
                    self.keys.entry(key).or_default().insert(name.to_owned());
                }
                Err(e)
                    if !matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    self.unchecked += 1
                }
                _ => (),
            },
        }
    }
    fn visit(&mut self, global: &Path, store: &fs::Metadata) -> Option<()> {
        let path = global.parent()?.join("projects.json");
        if inputs::absent(&path) {
            return Some(());
        }
        let doc = registry::read(&path)?;
        let rows = doc["projects"].as_array()?;
        let mut seen = 0;
        for (row, name) in registry::entries(&doc) {
            seen += 1;
            self.check(Path::new(row["projectDir"].as_str()?), &name, global, store);
            if let Some(worktrees) = row.get("worktrees") {
                let Some(trees) = worktrees.as_array() else {
                    self.unchecked += 1;
                    continue;
                };
                for tree in trees {
                    let Some(root) = tree["path"].as_str().filter(|p| !p.is_empty()) else {
                        self.unchecked += 1;
                        continue;
                    };
                    if tree["lastSeenAt"].as_str().is_none_or(str::is_empty) {
                        self.unchecked += 1;
                    }
                    let root = Path::new(root);
                    let label = root.file_name().unwrap_or_default().to_string_lossy();
                    self.check(
                        &root.join(row["projectDirName"].as_str()?),
                        &format!("{name} (worktree {label})"),
                        global,
                        store,
                    );
                }
            }
        }
        self.unchecked += rows.len() - seen;
        Some(())
    }
    pub fn scan(global: &Path, file: &Location) -> Result<Self> {
        let store = file
            .canonical
            .symlink_metadata()
            .map_err(|_| Error::Changed)?;
        let mut readers = Self::default();
        readers.keys.entry(file.key.clone()).or_default();
        readers.invalid = readers.visit(global, &store).is_none();
        // Lock recovery is allowed to retire dead PID receipts. Never let
        // a configured key occupy that namespace, even through a directory alias.
        let lock = file.canonical.with_file_name(format!(
            "{}.lock",
            file.canonical
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or(Error::Changed)?
        ));
        let lock_meta = lock.metadata().ok();
        for key in readers.keys.keys() {
            let key_meta = key.metadata().ok();
            if key_meta.as_ref().is_some_and(|m| same(m, &store)) {
                return Err(refuse(
                    "The encrypted secret store is its own key file. Nothing was moved.",
                ));
            }
            if key == &lock
                || key_meta
                    .as_ref()
                    .zip(lock_meta.as_ref())
                    .is_some_and(|(a, b)| same(a, b))
                || key
                    .parent()
                    .and_then(|d| d.canonicalize().ok())
                    .zip(key.file_name())
                    .is_some_and(|(p, n)| p.join(n) == lock)
            {
                return Err(refuse(
                    "A configured key is the store lock. Nothing was moved.",
                ));
            }
        }
        Ok(readers)
    }
}
