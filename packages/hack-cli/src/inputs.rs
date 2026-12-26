//! Acquire authored files without interpreting arbitrary text as a path.
//! Inspect the same root and input family before and after each read. These
//! checks do not make the set of project files an atomic filesystem snapshot.
mod unique;
pub(crate) use unique::Unique;
pub(crate) mod update;

/// Keys safe to pass to project code without selecting host tools or transports.
pub(crate) fn ordinary_env(key: &str) -> bool {
    ![
        "COMPOSE_", "GIT_", "DOCKER_", "HACK_", "XDG_", "LD_", "DYLD_", "BUN_",
    ]
    .iter()
    .any(|p| key.starts_with(p))
        && !matches!(
            key,
            "HOME"
                | "USER"
                | "LOGNAME"
                | "TMPDIR"
                | "TMP"
                | "TEMP"
                | "SHELL"
                | "PATH"
                | "NODE_OPTIONS"
                | "NODE_PATH"
                | "BASH_ENV"
                | "ENV"
                | "SHELLOPTS"
                | "IFS"
                | "CDPATH"
                | "GCONV_PATH"
                | "PYTHONPATH"
                | "PYTHONHOME"
                | "PYTHONSTARTUP"
                | "PYTHONINSPECT"
                | "RUBYOPT"
                | "RUBYLIB"
                | "PERL5OPT"
                | "PERL5LIB"
        )
}

use crate::{project::Project, settings};
use hack_config_compiler::MAX_INPUT_BYTES;
use std::{
    fs::{self, Metadata, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// Bytes and file identity for a conditional update of a single project document.
#[derive(PartialEq)]
pub(crate) struct Prior {
    pub(crate) text: Option<String>,
    pub(crate) meta: Option<(u64, u64, u32, u32)>,
}

impl Prior {
    pub(crate) fn read(path: &Path) -> Option<Self> {
        let Some(text) = document(path)? else {
            return Some(Self {
                text: None,
                meta: None,
            });
        };
        let m = path.symlink_metadata().ok()?;
        // SAFETY: getuid has no inputs or preconditions.
        if !m.is_file()
            || m.nlink() != 1
            || m.uid() != unsafe { libc::getuid() }
            || m.mode() & 0o7022 != 0
        {
            return None;
        }
        let mode = m.mode() & 0o777;
        if !matches!(mode, 0o600 | 0o640 | 0o644 | 0o400 | 0o440 | 0o444) {
            return None;
        }
        Some(Self {
            text: Some(text),
            meta: Some((m.dev(), m.ino(), mode, m.gid())),
        })
    }

    pub(crate) fn perms(&self) -> Option<(u32, u32)> {
        self.meta.map(|(_, _, mode, gid)| (mode, gid))
    }
    pub(crate) fn loose(&self) -> bool {
        self.perms().is_some_and(|(mode, _)| mode & 0o077 != 0)
    }
    pub(crate) fn readonly(&self) -> bool {
        self.perms().is_some_and(|(mode, _)| mode & 0o200 == 0)
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn trusted(path: &Path, signal: &std::sync::atomic::AtomicUsize) -> Option<()> {
    use crate::process::Task;
    use std::{process::Command, time::Duration};
    // Use a physical path only. Other selections require the full
    // program-path walk, including replaceable symbolic link targets.
    if path.canonicalize().ok()? != path {
        return None;
    }
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    for dir in path.ancestors() {
        let m = dir.symlink_metadata().ok()?;
        if !(m.is_dir() || (dir == path && m.is_file()))
            || (m.uid() != 0 && m.uid() != uid)
            || (m.mode() & 0o022 != 0 && m.mode() & 0o1000 == 0)
        {
            return None;
        }
    }
    let mut cmd = Command::new("/bin/ls");
    cmd.env_clear()
        .env("LC_ALL", "C")
        .args(["-blde", "--"])
        .args(path.ancestors());
    let result = Task::capture_bounded(
        &mut cmd,
        &[],
        signal,
        Duration::from_secs(3),
        1024 * 1024,
        4096,
    )
    .ok()?;
    let text = std::str::from_utf8(&result.stdout).ok()?;
    (result.status.success() && !text.trim().is_empty() && read_only_acl(text)).then_some(())
}
#[cfg(not(target_os = "macos"))]
pub(crate) fn trusted(_: &Path, _: &std::sync::atomic::AtomicUsize) -> Option<()> {
    Some(())
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn read_only_acl(text: &str) -> bool {
    text.lines().all(|line| {
        let Some((index, entry)) = line.trim_start().split_once(':') else {
            return true;
        };
        if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
        let Some((_, rights)) = entry.rsplit_once(" allow ") else {
            return entry.contains(" deny ");
        };
        rights.split(',').all(|part| {
            matches!(
                part.trim(),
                "read"
                    | "list"
                    | "search"
                    | "execute"
                    | "readattr"
                    | "readextattr"
                    | "readsecurity"
                    | "synchronize"
                    | "file_inherit"
                    | "directory_inherit"
                    | "limit_inherit"
                    | "only_inherit"
                    | "inherited"
            )
        })
    })
}

pub(crate) fn identity(m: &Metadata) -> (u64, u64, i64, i64, u64) {
    (m.dev(), m.ino(), m.ctime(), m.ctime_nsec(), m.size())
}

pub fn absent(path: &Path) -> bool {
    path.symlink_metadata()
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

pub(crate) fn present(path: &Path) -> Option<bool> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Some(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(false),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Legacy,
    Native,
    Conflict,
}

pub(crate) fn format_at(root: &Path, marked: bool) -> Option<Format> {
    let dir = root.join(".hack");
    let native = present(&dir.join("hack.project.json"))?;
    if !native && !marked {
        return Some(Format::Legacy);
    }
    let mut conflict = native && present(&dir.join("hack.config.json"))?;
    for path in [
        dir.join("hack.toml"),
        dir.join("docker-compose.yml"),
        root.join(".dev/hack.config.json"),
        root.join(".dev/hack.toml"),
        root.join(".dev/docker-compose.yml"),
    ] {
        conflict |= present(&path)?;
    }
    Some(if conflict {
        Format::Conflict
    } else {
        Format::Native
    })
}

pub(crate) fn legacy_only(json: bool) -> io::Result<std::process::ExitCode> {
    crate::output::failure(
        json,
        "E_NATIVE_PROJECT_UNSUPPORTED",
        "E_NATIVE_PROJECT_UNSUPPORTED: A native project file (.hack/hack.project.json, or .hack/hack.config.json with schema_version) marks this project. This command reads only the legacy format. Use hack config validate for the native file.",
    )
}

pub(crate) const CONFLICT: &str = "E_NATIVE_PROJECT_CONFLICT: A native project file (.hack/hack.project.json, or .hack/hack.config.json with schema_version) and other Hack project inputs coexist. Keep one project file and reconcile the rest before using project commands; no input was changed.";
pub(crate) fn conflict(json: bool) -> io::Result<std::process::ExitCode> {
    crate::output::failure(json, "E_NATIVE_PROJECT_CONFLICT", CONFLICT)
}

fn directory(path: &Path) -> Option<(u64, u64)> {
    let m = path.symlink_metadata().ok()?;
    (m.is_dir() && path.canonicalize().ok()? == path).then_some((m.dev(), m.ino()))
}

/// Return None for an unsafe selection and Some(None) only for proven absence.
/// Do not trust a preflight stat after opening, or follow a redirected name.
pub fn document(path: &Path) -> Option<Option<String>> {
    document_with_limit(path, MAX_INPUT_BYTES)
}

pub(crate) fn document_with_limit(path: &Path, limit: usize) -> Option<Option<String>> {
    let parent = path.parent()?;
    let dir = directory(parent)?;
    let observed = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return (directory(parent)? == dir).then_some(None);
        }
        Err(_) => return None,
    };
    if !observed.is_file()
        || observed.size() > limit as u64
        || observed.mode() & 0o444 == 0
        || path.canonicalize().ok()? != path
    {
        return None;
    }
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .ok()?;
    let before = f.metadata().ok()?;
    if !before.is_file() || identity(&before) != identity(&observed) {
        return None;
    }
    let mut data = String::with_capacity(before.size() as usize);
    f.by_ref()
        .take(before.size() + 1)
        .read_to_string(&mut data)
        .ok()?;
    let after = f.metadata().ok()?;
    let current = fs::symlink_metadata(path).ok()?;
    if !current.is_file()
        || data.len() as u64 != before.size()
        || identity(&after) != identity(&before)
        || identity(&current) != identity(&before)
        || path.canonicalize().ok()? != path
        || directory(parent)? != dir
    {
        return None;
    }
    Some(Some(data))
}

// Stay within the import reader's AST budget. Use the compatibility
// diagnostic for a document that is valid JSON but too large to inspect.
pub(crate) fn import_budget(doc: &serde_json::Value) -> Option<()> {
    fn within_bounds(v: &serde_json::Value, depth: usize, left: &mut usize) -> bool {
        if depth > 48 || *left == 0 {
            return false;
        }
        *left -= 1;
        match v {
            serde_json::Value::Object(values) => {
                values.values().all(|v| within_bounds(v, depth + 1, left))
            }
            serde_json::Value::Array(values) => {
                values.iter().all(|v| within_bounds(v, depth + 1, left))
            }
            _ => true,
        }
    }
    within_bounds(doc, 0, &mut 20_000).then_some(())
}

pub fn global_document(active: Option<&Path>) -> Option<Option<String>> {
    let config = match active {
        Some(home) => home.join("hack.config.json"),
        None => settings::config_path()?,
    };
    let path = std::path::absolute(config).ok()?;
    let mut parents = Vec::new();
    for p in path.ancestors().skip(1) {
        if !absent(p) {
            parents.push((p, directory(p)?));
        }
    }
    let bytes = if absent(&path) {
        None
    } else {
        document(&path)?
    };
    for (p, id) in parents {
        if directory(p)? != id {
            return None;
        }
    }
    Some(bytes)
}

pub fn global_domain(active: Option<&Path>) -> Option<Option<String>> {
    let Some(text) = global_document(active)? else {
        return Some(None);
    };
    let data: serde_json::Value =
        serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text)).ok()?;
    match data.as_object()?.get("default_domain") {
        None => Some(None),
        Some(value) => Some(Some(value.as_str()?.to_owned())),
    }
}

fn unambiguous(root: &Path) -> Option<PathBuf> {
    const MARKERS: [&str; 3] = ["docker-compose.yml", "hack.config.json", "hack.toml"];
    let dir = root.join(".hack");
    if !absent(&dir.join(".internal/legacy-compose-adoption-v1"))
        || MARKERS
            .iter()
            .any(|file| !absent(&root.join(".dev").join(file)))
        || !absent(&dir.join("docker-compose.yml"))
        || !absent(&dir.join("hack.toml"))
    {
        return None;
    }
    let project = dir.join("hack.project.json");
    let config = dir.join("hack.config.json");
    match (absent(&project), absent(&config)) {
        (false, true) => Some(project),
        (true, false) => Some(config),
        _ => None,
    }
}

pub struct Authored {
    pub root: PathBuf,
    path: PathBuf,
    root_id: (u64, u64),
    dir_id: (u64, u64),
    pub text: String,
}

impl Authored {
    pub fn select(project: &Project, start: &Path) -> Option<Self> {
        Self::selected_path(project, start)?;
        Self::from_root(&project.root)
    }

    /// An already-selected engine can observe a Ready run even after the source
    /// was edited. The unambiguous authored filename needs no compiler input.
    pub fn selected_path(project: &Project, start: &Path) -> Option<PathBuf> {
        // A native boundary below a legacy one is never a valid shortcut.
        // Keep lexical discovery with its owner for paths through aliases.
        let path = std::path::absolute(start).ok()?;
        if project.dir != project.root.join(".hack")
            || path.canonicalize().ok()? != path
            || !path.starts_with(&project.root)
        {
            return None;
        }
        for inner in path.ancestors().take_while(|p| p != &project.root) {
            if !absent(&inner.join(".hack/.internal/legacy-compose-adoption-v1")) {
                return None;
            }
        }
        directory(&project.dir)?;
        unambiguous(&project.root)
    }

    pub fn from_root(root: &Path) -> Option<Self> {
        let root_id = directory(root)?;
        let dir_id = directory(&root.join(".hack"))?;
        let path = unambiguous(root)?;
        let text = document(&path)??;
        if path.file_name()? == "hack.config.json" {
            let data: serde_json::Value = serde_json::from_str(&text).ok()?;
            data.as_object()?.get("schema_version")?;
        }
        let selected = Self {
            root: root.to_owned(),
            path,
            root_id,
            dir_id,
            text,
        };
        selected.unchanged().then_some(selected)
    }

    pub fn local(&self) -> Option<Option<String>> {
        let value = document(&self.root.join(".hack/hack.local.json"))?;
        self.unchanged().then_some(value)
    }

    pub fn unchanged(&self) -> bool {
        directory(&self.root) == Some(self.root_id)
            && directory(&self.root.join(".hack")) == Some(self.dir_id)
            && unambiguous(&self.root).as_ref() == Some(&self.path)
            && document(&self.path).flatten().as_ref() == Some(&self.text)
    }
}

/// Punctuation in commands, URLs, passwords and comments is data. Defer
/// actual graph references, type tags and directives before resolving YAML.
pub(crate) fn ordinary_yaml(text: &str) -> bool {
    use saphyr_parser::{Event, Parser};
    if !text.contains(['&', '*', '!', '%']) {
        return true;
    }
    if text
        .trim_start_matches('\u{feff}')
        .lines()
        .any(|line| line.starts_with('%'))
    {
        return false;
    }
    Parser::new_from_str(text).all(|token| {
        matches!(
            token,
            Ok((
                Event::StreamStart
                    | Event::StreamEnd
                    | Event::DocumentStart(_)
                    | Event::DocumentEnd
                    | Event::MappingStart(0, None)
                    | Event::MappingEnd
                    | Event::SequenceStart(0, None)
                    | Event::SequenceEnd
                    | Event::Scalar(_, _, 0, None),
                _
            ))
        )
    })
}

#[cfg(test)]
mod ordinary_yaml_tests {
    #[test]
    fn separators_and_shell_operators_are_not_yaml_references() {
        for value in [
            "cmd: ['x && y', '*', '!']",
            "message: |\n  %x&foo=true\n",
            "link: https://example.test/?one=a%3A&two=b # &tag",
            "name: 'hello!'",
        ] {
            assert!(super::ordinary_yaml(value));
        }
        for value in [
            "a: &x 5\nb: *x",
            "x: &x [1]",
            "x: &x {}",
            "x: !vault text",
            "x: !!str 2",
            "%YAML 1.2\n---\na: 1",
            "x: *unknown",
        ] {
            assert!(!super::ordinary_yaml(value));
        }
    }
}
