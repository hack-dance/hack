//! Project selection. Long-lived views keep the chosen checkout
//! rather than resolving a mutable name again on every key press.
pub(crate) mod directories;
mod generation;
mod inspection;
mod missing;
pub(crate) use missing::{lifecycle_options, progress_usage, reply as selection_error};
mod named;
pub(crate) use named::Lookup;
mod owner;
pub(crate) mod registration;
pub mod registry;
mod target;
mod task;
use crate::{cli::Invocation, settings};
pub(crate) use inspection::{ENV_USAGE, inspection_envelope};
pub use inspection::{add_service, inspect};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub(crate) const REGISTRY_LIMIT: usize = 16 * 1024 * 1024;
const INVALID: &str = "Invalid --project value. Project names use ASCII letters, digits, hyphens, underscores, spaces or slashes; run 'hack projects' to see registered projects.";
const UNKNOWN: &str = "Unknown project. Run 'hack init' in that repo (or run 'hack projects' to see registered projects).";
const AMBIGUOUS: &str = "Ambiguous project registration. Use --path to select the checkout.";
const UNAVAILABLE: &str =
    "No Hack project found. Run this command in a project or select it with --path.";

pub fn slug(input: &str) -> Option<String> {
    let mut out = String::new();
    let mut space = false;
    for b in settings::trim(input).bytes() {
        if b.is_ascii_alphanumeric() {
            if space && !out.is_empty() {
                out.push('-');
            }
            out.push(b.to_ascii_lowercase() as char);
            space = false;
        } else if b"_ /-".contains(&b) {
            space = true;
        }
    }
    (!out.is_empty()).then_some(out)
}
pub fn selector(input: &str) -> Result<String, &'static str> {
    let input = settings::trim(input);
    if !input
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_ /-".contains(&b))
    {
        return Err(INVALID);
    }
    slug(input).ok_or(INVALID)
}

pub(crate) fn unknown_project(input: &str) -> Option<String> {
    let name = selector(input).ok()?;
    Some(if name == settings::trim(input) {
        UNKNOWN.replacen("Unknown project", &format!("Unknown project \"{name}\""), 1)
    } else {
        UNKNOWN.to_owned()
    })
}

/// Only complete registrations participate in either the name lookup
/// or its ID ambiguity check. The registry reader owns that definition.
fn registered(path: &Path, slugged: &str) -> Result<Option<PathBuf>, &'static str> {
    let rows = registry::read(path).ok_or(AMBIGUOUS)?;
    let row = match named::find(&rows, slugged) {
        Ok(row) => row,
        Err(Lookup::Missing) => return Ok(None),
        Err(_) => return Err(AMBIGUOUS),
    };
    let root = Path::new(row["repoRoot"].as_str().ok_or(UNKNOWN)?);
    let dir = row["projectDirName"].as_str().ok_or(UNKNOWN)?;
    if !root.is_absolute() || !has_inputs(&root.join(dir)) {
        return Err(UNKNOWN);
    }
    Ok(Some(root.to_owned()))
}

fn by_name(input: &str) -> Result<PathBuf, &'static str> {
    let name = selector(input)?;
    let path = settings::config_path()
        .ok_or(UNKNOWN)?
        .with_file_name("projects.json");
    let caller = registered(&path, &name)?;
    let managed = if settings::pending_candidate() {
        let home = settings::var("HACK_CANDIDATE_CLI_HOME").ok_or(AMBIGUOUS)?;
        if home.is_empty() {
            None
        } else {
            registered(&Path::new(&home).join("projects.json"), &name)?
        }
    } else {
        None
    };
    if let (Some(a), Some(b)) = (&caller, &managed)
        && a != b
    {
        return Err(AMBIGUOUS);
    }
    caller.or(managed).ok_or(UNKNOWN)
}

/// Only echo the canonical selector of a missing registration or a
/// verified empty checkout. Ambiguity still needs the full resolver.
pub(crate) fn unknown_selection(problem: &str, raw: &str) -> Option<String> {
    if problem != UNKNOWN {
        return None;
    }
    let raw = settings::trim(raw);
    let name = selector(raw).ok()?;
    let path = settings::config_path()?.with_file_name("projects.json");
    if settings::pending_candidate() {
        // Engine settings may consult both registries before activation.
        // Never classify an ambiguous or stale binding as absent.
        let home = settings::var("HACK_CANDIDATE_CLI_HOME")?;
        if !home.is_empty()
            && registered(&Path::new(&home).join("projects.json"), &name)
                .ok()?
                .is_some()
        {
            return None;
        }
        if registered(&path, &name).ok()?.is_some() {
            return None;
        }
        return unknown_project(raw);
    }
    match registered(&path, &name) {
        Ok(None) => {}
        Err(UNKNOWN) => {
            let rows = registry::read(&path)?;
            let row = named::find(&rows, &name).ok()?;
            let root = Path::new(row["repoRoot"].as_str()?);
            if !root.is_absolute()
                || root.canonicalize().ok()? != root
                || root.join(row["projectDirName"].as_str()?)
                    != Path::new(row["projectDir"].as_str()?)
                || !crate::inputs::absent(&root.join(".hack"))
                || !crate::inputs::absent(&root.join(".dev"))
                || registry::read(&path)? != rows
            {
                return None;
            }
        }
        _ => return None,
    }
    Some(if name == raw {
        UNKNOWN.replacen("Unknown project", &format!("Unknown project \"{name}\""), 1)
    } else {
        UNKNOWN.to_owned()
    })
}

fn has_inputs(dir: &Path) -> bool {
    [
        "hack.project.json",
        "hack.config.json",
        "docker-compose.yml",
        "hack.toml",
    ]
    .iter()
    .any(|name| dir.join(name).symlink_metadata().is_ok())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Project {
    pub root: PathBuf,
    pub dir: PathBuf,
    root_id: (u64, u64),
    dir_id: (u64, u64),
    registration: Option<named::Binding>,
}
fn dir_identity(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    meta.is_dir().then_some((meta.dev(), meta.ino()))
}

impl Project {
    /// Bind a registry row to this directory, without discovering an
    /// enclosing project when the recorded checkout has disappeared.
    pub fn exact(root: &Path, dir: &Path) -> Option<Self> {
        if !root.is_absolute()
            || root.canonicalize().ok()? != root
            || ![root.join(".hack"), root.join(".dev")].contains(&dir.to_owned())
            || dir.canonicalize().ok()? != dir
            || !has_inputs(dir)
        {
            return None;
        }
        Some(Self {
            root: root.to_owned(),
            dir: dir.to_owned(),
            root_id: dir_identity(root)?,
            dir_id: dir_identity(dir)?,
            registration: None,
        })
    }

    /// A config or environment selector can name a future subdirectory. Only ascend through
    /// absent components. A link, unreadable directory or file is not a
    /// missing directory. Repeat this lookup when admitting a write.
    pub(crate) fn input_start(cmd: &Invocation) -> Option<&Path> {
        let start = Path::new(cmd.value("path").filter(|s| !s.is_empty()).unwrap_or("."));
        if !matches!(
            cmd.path.as_str(),
            "config get"
                | "config set"
                | "doctor"
                | "env list"
                | "env get"
                | "env explain"
                | "env overlay list"
                | "env overlay add"
                | "env set"
                | "env add"
                | "env unset"
                | "env hydrate"
                | "env fix-perms"
                | "env materialize"
                | "env exec"
                | "env shell"
                | "host exec"
                | "host shell"
        ) {
            return Some(start);
        }
        for ancestor in start.ancestors() {
            let path = if ancestor.as_os_str().is_empty() {
                Path::new(".")
            } else {
                ancestor
            };
            match path.symlink_metadata() {
                Ok(meta) if meta.is_dir() => {
                    let absolute = std::path::absolute(path).ok()?;
                    return (absolute.canonicalize().ok()? == absolute).then_some(path);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // Lexical '..' may skip a different directory than a
                    // filesystem traversal when a component is absent.
                    if ancestor.components().next_back() == Some(std::path::Component::ParentDir) {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        None
    }

    fn selection(cmd: &Invocation) -> Result<(PathBuf, bool), &'static str> {
        let path = cmd.value("path").filter(|s| !s.is_empty());
        let name = cmd.value("project");
        let start = match (name, path) {
            (Some(_), Some(_)) => return Err("Use either --path or --project (not both)."),
            (Some(name), None) => by_name(name)?,
            (None, _) => Self::input_start(cmd).ok_or(UNAVAILABLE)?.to_owned(),
        };
        Ok((start, name.is_some()))
    }

    pub fn select(cmd: &Invocation) -> Result<Self, &'static str> {
        let (start, exact) = Self::selection(cmd)?;
        Self::discover(&start, exact)
    }

    /// Only the adoption reader can bind a checkout with a receipt but no
    /// published project file. It must still validate the receipt.
    pub(crate) fn adoption(cmd: &Invocation) -> Option<Self> {
        if let Some(name) = cmd.value("project") {
            return Self::named_adoption(cmd, name);
        }
        Self::locate(Self::input_start(cmd)?, false, true).ok()
    }

    pub(crate) fn discover(start: &Path, exact: bool) -> Result<Self, &'static str> {
        Self::locate(start, exact, false)
    }

    fn locate(start: &Path, exact: bool, adoption: bool) -> Result<Self, &'static str> {
        let start = fs::canonicalize(start).map_err(|_| UNAVAILABLE)?;
        for root in start.ancestors() {
            let primary = root.join(".hack");
            let legacy = root.join(".dev");
            let marker =
                !crate::inputs::absent(&primary.join(".internal/legacy-compose-adoption-v1"));
            // Never continue into a parent or .dev project past an incomplete adoption.
            let selected = match (has_inputs(&primary), has_inputs(&legacy)) {
                _ if marker && adoption => Some(primary),
                (false, false) if !marker => None,
                _ if adoption => return Err(UNAVAILABLE),
                (true, false) => Some(primary),
                (false, true) if !marker => Some(legacy),
                _ => return Err(AMBIGUOUS),
            };
            if let Some(dir) = selected {
                return Ok(Self {
                    root: root.to_owned(),
                    root_id: dir_identity(root).ok_or(UNAVAILABLE)?,
                    dir_id: dir_identity(&dir).ok_or(UNAVAILABLE)?,
                    registration: None,
                    dir,
                });
            }
            if exact {
                break;
            }
        }
        Err(UNAVAILABLE)
    }

    /// A checkout removed during a dashboard session is not its parent
    /// project, and a replacement at the same pathname is not the old checkout.
    pub fn unchanged(&self) -> bool {
        dir_identity(&self.root) == Some(self.root_id)
            && dir_identity(&self.dir) == Some(self.dir_id)
            && has_inputs(&self.dir)
            && self
                .registration
                .as_ref()
                .is_none_or(|binding| binding.unchanged(self).is_some())
    }

    pub fn label(&self) -> &str {
        self.root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("project")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selectors_are_validated_before_normalizing_or_reading_the_registry() {
        assert_eq!(selector(" My_App / local ").as_deref(), Ok("my-app-local"));
        assert_eq!(selector("x=y"), Err(INVALID));
        assert_eq!(selector("--"), Err(INVALID));
        assert_eq!(selector("first\nsecond"), Err(INVALID));
    }
}
