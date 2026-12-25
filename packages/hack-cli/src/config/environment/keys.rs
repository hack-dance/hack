//! Read-only key selection. An explicit source never falls through to
//! discovery. Refusing a present file must not select a lower-priority key.
mod install;
use super::*;
use hack_config_compiler::MAX_INPUT_BYTES;
pub(super) use install::Install;
use std::{
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    time::Duration,
};
use zeroize::Zeroizing;

pub(super) const FILE: &str = ".hack.secret.key";
const VARIABLE: &str = "HACK_ENV_SECRET_KEY";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    Override,
    Checkout,
    Shared,
    Primary,
    Default,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Source {
    File(Origin, PathBuf),
    Variable(Origin, String),
}

// Neither source nor value implements Debug, Display or Serialize.
#[derive(PartialEq, Eq)]
pub(super) struct Key {
    pub source: Source,
    text: Zeroizing<String>,
}
impl Key {
    /// Only for an unpublished key supplied by the migration plan.
    /// Activation must verify that discovery selected this exact file.
    pub(super) fn planned(root: &Path, text: &str) -> Option<Self> {
        wrap(Source::File(Origin::Checkout, root.join(FILE)), text)?
    }
    pub(super) fn text(&self) -> &str {
        &self.text
    }
}

#[derive(Default, Clone)]
pub(super) enum Request {
    #[default]
    Discover,
    /// Read-only execution and its rechecks bind to the selected project,
    /// even when a Git hook exported another checkout's discovery paths.
    SelectedCheckout,
    /// Compare edits with the project reader before taking input. Keep the
    /// stricter Git ownership checks and delegate primary-key adoption.
    Edit,
    Explicit(Source),
}

impl Request {
    pub(super) fn for_materialization(root: &Path) -> Self {
        if super::nested_compose(root) {
            Self::SelectedCheckout
        } else {
            Self::Discover
        }
    }

    pub(super) fn with_overrides(self, cmd: &Invocation) -> Option<Self> {
        let source = match (cmd.value("key-file"), cmd.value("key-env")) {
            (None, None) => None,
            (Some(path), None) if !settings::trim(path).is_empty() => Some(Source::File(
                Origin::Override,
                settings::absolute(Path::new(settings::trim(path)))?,
            )),
            (None, Some(name)) if layers::variable(settings::trim(name)) => Some(Source::Variable(
                Origin::Override,
                settings::trim(name).to_owned(),
            )),
            _ => return None,
        };
        Some(source.map_or(self, Self::Explicit))
    }

    pub(super) fn resolve(&self, root: &Path, signal: &AtomicUsize) -> Option<Option<Key>> {
        if let Self::Explicit(source) = self {
            return match source {
                Source::File(_, path) => file(path.clone(), Origin::Override, signal),
                Source::Variable(_, name) => variable(name, Origin::Override),
            };
        }
        if let Some(key) = file(root.join(FILE), Origin::Checkout, signal)? {
            return Some(Some(key));
        }
        let repository = match self {
            Self::SelectedCheckout => worktree::selected_repository,
            _ => worktree::repository,
        };
        if let Some(repo) = repository(root, signal)? {
            let mut key = file(repo.common().join(FILE), Origin::Shared, signal)?;
            if key.is_none() && repo.common() != repo.root.join(".git") {
                let linked = worktree::linked(&repo.root, signal)??;
                key = file(linked.primary.join(FILE), Origin::Primary, signal)?;
                if !linked.unchanged(&repo.root, signal) {
                    return None;
                }
            } else if key.is_none() && repo.root != root {
                let primary = repo.root.join(FILE);
                if matches!(self, Self::SelectedCheckout | Self::Edit) {
                    // A writer must also detect a conflict with this source, even
                    // when the user supplied a different key explicitly.
                    key = file(primary, Origin::Primary, signal)?;
                } else if super::nested_compose(root) && !inputs::absent(&primary) {
                    // Keep legacy contexts on the compatibility resolver.
                    return None;
                }
            }
            if !repo.unchanged(signal) {
                return None;
            }
            if key.is_some() {
                return Some(key);
            }
        }
        variable(VARIABLE, Origin::Default)
    }
}

fn variable(name: &str, origin: Origin) -> Option<Option<Key>> {
    let Some(value) = env::var_os(name) else {
        return Some(None);
    };
    let value = Zeroizing::new(value.into_string().ok()?);
    wrap(Source::Variable(origin, name.into()), &value)
}

fn wrap(source: Source, text: &str) -> Option<Option<Key>> {
    let text = settings::trim(text);
    if text.len() > MAX_INPUT_BYTES {
        return None;
    }
    Some((!text.is_empty()).then(|| Key {
        source,
        text: Zeroizing::new(text.to_owned()),
    }))
}

fn file(path: PathBuf, origin: Origin, signal: &AtomicUsize) -> Option<Option<Key>> {
    for retry in 0..10 {
        if bundle::interrupted(signal).is_some() {
            return None;
        }
        if inputs::absent(&path) {
            return Some(None);
        }
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        if let Some(data) = pinned(&path, &meta) {
            return wrap(Source::File(origin, path), std::str::from_utf8(&data).ok()?);
        }
        if retry != 9 {
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    None
}

fn pinned(path: &Path, meta: &fs::Metadata) -> Option<Zeroizing<Vec<u8>>> {
    if meta.len() > MAX_INPUT_BYTES as u64 || meta.mode() & 0o444 == 0 {
        return None;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let version = |m: &fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.mode(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    };
    let observed = version(meta);
    if version(&file.metadata().ok()?) != observed {
        return None;
    }
    let mut data = Zeroizing::new(Vec::with_capacity(meta.len() as usize + 1));
    (&file).take(meta.len() + 1).read_to_end(&mut data).ok()?;
    (data.len() as u64 == meta.len()
        && version(&file.metadata().ok()?) == observed
        && version(&path.symlink_metadata().ok()?) == observed)
        .then_some(data)
}

/// These are the public fields used by env list. Never serialize the key
/// itself or a nonexistent override path (which could contain pasted data).
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(in crate::config::environment) enum PublicSource {
    None,
    File {
        origin: &'static str,
        path: Option<PathBuf>,
        relative_path: Option<PathBuf>,
    },
    Env {
        origin: &'static str,
        name: String,
    },
}
impl Origin {
    fn label(self) -> &'static str {
        match self {
            Origin::Override => "override",
            Origin::Checkout => "checkout",
            Origin::Shared => "shared",
            Origin::Primary => "primary_checkout",
            Origin::Default => "default",
        }
    }
}
pub(super) struct Probe {
    pub state: &'static str,
    pub source: PublicSource,
}
impl PublicSource {
    pub(super) fn describe(&self) -> String {
        match self {
            Self::None => "none".into(),
            Self::Env { origin, name } => format!("env {name} ({origin})"),
            Self::File {
                origin,
                path,
                relative_path,
            } => {
                let name = relative_path
                    .as_ref()
                    .or(path.as_ref())
                    .and_then(|p| p.to_str())
                    .unwrap_or("(not found)");
                format!("file {name} ({origin})")
            }
        }
    }
}

impl Request {
    pub(super) fn probe(&self, root: &Path, signal: &AtomicUsize) -> Option<Probe> {
        let key = self.resolve(root, signal)?;
        let state = if key.is_some() { "ok" } else { "missing" };
        let explicit = match self {
            Self::Explicit(source) => Some(source),
            _ => None,
        };
        let source = match key.as_ref().map(|k| &k.source).or(explicit) {
            None => PublicSource::None,
            Some(Source::Variable(origin, name)) => PublicSource::Env {
                origin: origin.label(),
                name: name.clone(),
            },
            Some(Source::File(origin, file)) => {
                let path = if *origin == Origin::Override && file.symlink_metadata().is_err() {
                    None
                } else {
                    Some(file.to_owned())
                };
                let relative_path = path
                    .as_ref()
                    .and_then(|p| p.strip_prefix(root).ok())
                    .filter(|p| {
                        p.to_str()
                            .is_some_and(|s| !s.is_empty() && !s.starts_with(".."))
                    })
                    .map(Path::to_owned);
                PublicSource::File {
                    origin: origin.label(),
                    path,
                    relative_path,
                }
            }
        };
        Some(Probe { state, source })
    }
}
