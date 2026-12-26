//! The journal is shared with earlier CLI releases. Only its own project
//! may interpret it. Deserializing a publication never authorizes a write.
use super::*;
use crate::saved;
use std::os::unix::fs::MetadataExt;

const LIMIT: usize = 32 * 1024 * 1024;
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub(super) struct FileState {
    pub path: PathBuf,
    pub sha256: Option<String>,
    pub mode: Option<u32>,
    pub size: usize,
}

impl FileState {
    pub fn from_text(path: &Path, text: &str, mode: u32) -> Self {
        Self {
            path: path.into(),
            sha256: Some(digest(text.as_bytes())),
            mode: Some(mode),
            size: text.len(),
        }
    }
    pub fn load(path: &Path) -> Outcome<(Self, Option<Zeroizing<String>>)> {
        Self::load_with_limit(path, hack_config_compiler::MAX_INPUT_BYTES)
    }
    pub fn load_with_limit(
        path: &Path,
        limit: usize,
    ) -> Outcome<(Self, Option<Zeroizing<String>>)> {
        if inputs::absent(path) {
            return Ok((
                Self {
                    path: path.into(),
                    sha256: None,
                    mode: None,
                    size: 0,
                },
                None,
            ));
        }
        let before = path.symlink_metadata().map_err(|_| refuse())?;
        let text = Zeroizing::new(
            inputs::document_with_limit(path, limit)
                .flatten()
                .ok_or_else(refuse)?,
        );
        let after = path.symlink_metadata().map_err(|_| refuse())?;
        if inputs::identity(&after) != inputs::identity(&before)
            || after.mode() != before.mode()
            || after.len() != text.len() as u64
        {
            return Err(refuse());
        }
        Ok((
            Self::from_text(path, &text, after.mode() & 0o777),
            Some(text),
        ))
    }
    pub fn read(path: &Path) -> Outcome<Self> {
        Ok(Self::load(path)?.0)
    }
    fn valid(&self) -> bool {
        self.path.is_absolute()
            && self.size <= LIMIT
            && self.mode.is_none_or(|m| m <= 0o777)
            && self.sha256.as_ref().is_none_or(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            })
    }
    pub fn action(&self) -> &'static str {
        if self.sha256.is_some() {
            "change"
        } else {
            "write"
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum State {
    Applying,
    Complete,
    Cleaning,
    Cleaned,
    RolledBack,
    RollingBack,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    StagingGuard,
    Ignore,
    Key,
    LocalLayer,
    Layer,
    Config,
    Compose,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub(super) struct Publication {
    #[serde(flatten)]
    pub after: FileState,
    pub kind: Kind,
    pub keys: Vec<String>,
    pub before: FileState,
    pub payload: PathBuf,
    pub done: bool,
}

impl Publication {
    fn valid(&self, slot: &Path) -> bool {
        let Some(parent) = self.payload.parent() else {
            return false;
        };
        self.before.valid()
            && self.after.valid()
            && self.before.path == self.after.path
            && self.after.sha256.is_some()
            && parent.parent() == Some(slot)
            && parent
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|s| s.starts_with("payloads-"))
            && self
                .payload
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|s| s.strip_suffix(".payload"))
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            && self.keys.iter().all(|s| layers::variable(s))
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Store {
    pub path: PathBuf,
    pub key_path: PathBuf,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Journal {
    pub version: u8,
    pub kind: String,
    pub project: Identity,
    pub manifest_path: PathBuf,
    pub state: State,
    pub sources: Vec<FileState>,
    pub writes: Vec<Publication>,
    pub removable: Vec<PathBuf>,
    pub overlay_names: Vec<String>,
    pub removed: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compose_repair: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compose_repair_sources: Option<Vec<FileState>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validated: Option<Vec<FileState>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_edits: Option<Vec<ConfigEdit>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<Store>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct ConfigEdit {
    pub before: FileState,
    pub after: FileState,
    pub committed: bool,
}

pub(super) fn edit_path(dir: &Path, path: &Path) -> bool {
    if path.parent() != Some(dir) {
        return false;
    }
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if matches!(name, "hack.config.json" | "docker-compose.yml") {
        return true;
    }
    let Some(layer) = name
        .strip_prefix("hack.env.")
        .and_then(|n| n.strip_suffix(".yaml"))
    else {
        return false;
    };
    let overlay = layer.strip_suffix(".local").unwrap_or(layer);
    matches!(overlay, "local" | "default")
        || resolve::overlay(overlay).flatten().as_deref() == Some(overlay)
}
impl Journal {
    pub(super) fn declared(&self) -> bool {
        self.sources
            .iter()
            .any(|s| s.path == self.project.project_dir.join("hack.env.json") && s.sha256.is_some())
    }
    pub(super) fn revision(&self, path: &Path) -> Option<&FileState> {
        self.writes
            .iter()
            .find(|w| w.after.path == path)
            .map(|w| &w.after)
            .or_else(|| self.sources.iter().find(|s| s.path == path))
    }
    pub(super) fn edit(&self, path: &Path) -> Option<&ConfigEdit> {
        self.config_edits
            .as_deref()?
            .iter()
            .find(|w| w.after.path == path)
    }
    fn valid_edits(&self) -> bool {
        let Some(edits) = &self.config_edits else {
            return true;
        };
        let mut seen = BTreeSet::new();
        (self.state != State::Applying || self.compose_repair_sources.is_some())
            && edits.iter().all(|e| {
                seen.insert(&e.after.path)
                    && e.after.path == e.before.path
                    && edit_path(&self.project.project_dir, &e.after.path)
                    && e.before.valid()
                    && e.after.valid()
                    && e.after.sha256.is_some()
                    && (self.revision(&e.after.path) == Some(&e.before)
                        || self.compose_repair_sources.is_some()
                            && e.before.path == self.project.project_dir.join("docker-compose.yml")
                            && self.sources.contains(&e.before))
            })
    }
}

pub(super) fn path(home: &Path, root: &Path) -> Option<PathBuf> {
    let key = digest(root.to_str()?.as_bytes());
    Some(home.join("env-migrations").join(key).join("journal.json"))
}

fn inspect<T>(path: &Path, read: impl FnOnce(&[u8], &Path) -> Outcome<T>) -> Outcome<Option<T>> {
    let slot = path.parent().ok_or_else(refuse)?;
    let parent = slot.parent().ok_or_else(refuse)?;
    // Do not interpret a dangling alias at any level as a missing journal.
    for dir in parent.ancestors() {
        if !inputs::absent(dir)
            && (!dir.is_dir() || dir.canonicalize().ok().as_deref() != Some(dir))
        {
            return Err(refuse());
        }
    }
    if !inputs::absent(slot) && !slot.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(refuse());
    }
    if inputs::absent(path) {
        return Ok(None);
    }
    let parent = Directory::hold(parent, true).ok_or_else(refuse)?;
    let directory = Directory::hold(slot, true).ok_or_else(refuse)?;
    let data = Zeroizing::new(saved::private_bytes(path, LIMIT).ok_or_else(refuse)?);
    let value = read(&data, slot)?;
    directory
        .check()
        .and_then(|()| parent.check())
        .ok_or_else(refuse)?;
    Ok(Some(value))
}

/// The env command owner can check the state of a journal from a different
/// release. A readable header is never enough to resume or edit its plan.
pub(super) fn state(path: &Path, root: &Path) -> Outcome<Option<State>> {
    #[derive(Deserialize)]
    struct Checkout {
        #[serde(rename = "projectRoot")]
        root: String,
    }
    #[derive(Deserialize)]
    struct Header {
        version: u8,
        kind: String,
        project: Checkout,
        state: State,
    }
    inspect(path, |data, _| {
        let header: Header = serde_json::from_slice(data).map_err(|_| refuse())?;
        if header.version != 1
            || header.kind != "hack-env-migration"
            || Some(header.project.root.as_str()) != root.to_str()
        {
            return Err(refuse());
        }
        Ok(header.state)
    })
}

pub(super) fn read(path: &Path, root: &Path) -> Outcome<Option<Journal>> {
    inspect(path, |data, slot| parse(data, root, slot))
}
fn parse(data: &[u8], root: &Path, slot: &Path) -> Outcome<Journal> {
    let raw: serde_json::Value = serde_json::from_slice(data).map_err(|_| refuse())?;
    if raw.get("cleanupConfig").is_some() {
        return Err(Failure::Transfer);
    }
    let j: Journal = serde_json::from_value(raw).map_err(|_| refuse())?;
    if j.store.as_ref().is_some_and(|s| {
        !j.declared() || !s.path.is_absolute() || !s.key_path.is_absolute() || s.path == s.key_path
    }) || !j.valid_edits()
        || j.version != 1
        || j.kind != "hack-env-migration"
        || j.project.project_root != root
        || ![".hack", ".dev"]
            .iter()
            .any(|name| root.join(name) == j.project.project_dir)
        || !j.manifest_path.is_absolute()
        || !j.sources.iter().all(FileState::valid)
        || !j.writes.iter().all(|w| w.valid(slot))
        || !j.removable.iter().all(|p| p.is_absolute())
        || !j.removed.iter().all(|p| j.removable.contains(p))
        || !matches!(
            j.compose_repair.as_deref(),
            None | Some("complete" | "deferred" | "applying")
        )
        || (j.compose_repair.as_deref() == Some("applying") && j.compose_repair_sources.is_none())
        || j.compose_repair_sources.as_ref().is_some_and(|sources| {
            let mut distinct = BTreeSet::new();
            let Some(w) = j.writes.last() else {
                return true;
            };
            w.kind != Kind::Compose
                || !sources.contains(&w.before)
                || sources.iter().any(|s| {
                    !s.valid()
                        || !distinct.insert(&s.path)
                        || !j.sources.iter().any(|before| s.path == before.path)
                })
        })
        || !j.validated.iter().flatten().all(FileState::valid)
    {
        return Err(refuse());
    }
    Ok(j)
}
