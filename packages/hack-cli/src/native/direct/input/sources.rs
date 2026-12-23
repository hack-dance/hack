//! Project-local Compose source snapshots. Check exclusions before looking
//! up a name. A missing optional source is different from an unsafe file or
//! a file that disappeared after observation.
use super::{LIMIT, Project};
use crate::{inputs, saved::Directory, settings};
use hack_runtime_core::project::{env_key_filename, source_name_key};
use serde_yaml_ng::Value;
use std::{
    collections::BTreeMap,
    ffi::CString,
    fs::Metadata,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

pub(super) struct Spec<'a> {
    pub path: &'a str,
    pub required: bool,
    pub raw: bool,
}

fn spec(value: &Value) -> Option<Spec<'_>> {
    if let Some(path) = value.as_str() {
        return Some(Spec {
            path,
            required: true,
            raw: false,
        });
    }
    let fields = value.as_mapping()?;
    for field in fields.keys() {
        if !matches!(field.as_str()?, "path" | "format" | "required") {
            return None;
        }
    }
    let path = fields.get("path")?.as_str()?;
    let required = fields.get("required").map_or(Some(true), Value::as_bool)?;
    let raw = match fields.get("format").map_or(Some(""), Value::as_str)? {
        "raw" => true,
        "" => false,
        _ => return None,
    };
    Some(Spec {
        path,
        required,
        raw,
    })
}

pub(super) fn specs(value: Option<&Value>) -> Option<Vec<Spec<'_>>> {
    let Some(v) = value else {
        return Some(Vec::new());
    };
    if let Some(list) = v.as_sequence() {
        list.iter().map(spec).collect()
    } else {
        Some(vec![spec(v)?])
    }
}

type Identity = (u64, u64, i64, i64, u64);
pub(super) type Versions = BTreeMap<PathBuf, Option<Identity>>;

fn folded(path: &Path) -> Option<PathBuf> {
    Some(source_name_key(&path.to_str()?.to_uppercase().to_lowercase()).into())
}

pub(super) fn location(project: &Project, home: &Path, raw: &str) -> Option<PathBuf> {
    if raw.is_empty()
        || raw.encode_utf16().count() > 4096
        || raw.contains(['$', '~', '\0', '\n', '\r'])
    {
        return None;
    }
    let path = settings::absolute(&project.dir.join(raw))?;
    if path == project.root || !path.starts_with(&project.root) {
        return None;
    }
    let key = folded(&path)?;
    let name = key.file_name()?.to_str()?;
    if name == source_name_key(env_key_filename())
        || matches!(
            name,
            ".hack-secrets-file.key" | ".hack-secrets.enc.json" | ".ignore" | ".gitignore"
        )
    {
        return None;
    }
    let root = folded(&project.root)?;
    let native = crate::native::selected_home()?;
    for selected in [
        home,
        settings::home()?.as_path(),
        crate::native::selected_cli_home()?.as_path(),
        native.as_path(),
        super::super::physical_home(&native)?.as_path(),
    ] {
        let owned = folded(&settings::absolute(selected)?)?;
        if owned.starts_with(&root) && key.starts_with(&owned) {
            return None;
        }
    }
    Some(path)
}

fn safe(info: &Metadata) -> Option<Identity> {
    // SAFETY: getuid takes no arguments and has no preconditions.
    (info.is_file()
        && info.uid() == unsafe { libc::getuid() }
        && info.nlink() == 1
        && info.mode() & 0o422 == 0o400
        && info.size() <= LIMIT as u64)
        .then(|| inputs::identity(info))
}

fn snapshot(root: &Path, path: &Path) -> Option<Option<(Identity, Zeroizing<String>)>> {
    let mut parents = vec![Directory::hold(root, false)?];
    let check = |parents: &[Directory]| parents.iter().try_for_each(Directory::check);
    for part in path.parent()?.strip_prefix(root).ok()?.components() {
        let parent = parents.last()?;
        let next = parent.path().join(part);
        if inputs::absent(&next) {
            check(&parents)?;
            return Some(None);
        }
        let child = Directory::hold(&next, false)?;
        let member = CString::new(part.as_os_str().as_encoded_bytes()).ok()?;
        let info = next.symlink_metadata().ok()?;
        if !parent.names(&member, &info) || !child.same_location(&info) {
            return None;
        }
        parents.push(child);
    }
    if inputs::absent(path) {
        check(&parents)?;
        return Some(None);
    }
    let observed = safe(&path.symlink_metadata().ok()?)?;
    let parent = parents.last()?;
    let member = CString::new(path.file_name()?.as_encoded_bytes()).ok()?;
    let file = parent.file(&member, libc::O_RDONLY).ok()?;
    let stable = || {
        let info = file.metadata().ok()?;
        if safe(&info)? != observed
            || !parent.names(&member, &info)
            || safe(&path.symlink_metadata().ok()?)? != observed
        {
            return None;
        }
        check(&parents)
    };
    stable()?;
    let mut text = Zeroizing::new(String::new());
    let size = (&file)
        .take(LIMIT as u64 + 1)
        .read_to_string(&mut text)
        .ok()?;
    if size as u64 != observed.4 {
        return None;
    }
    stable()?;
    Some(Some((observed, text)))
}

pub(super) struct Sources<'a> {
    project: &'a Project,
    home: &'a Path,
    remaining: usize,
    references: usize,
    versions: Versions,
    text: BTreeMap<PathBuf, Zeroizing<String>>,
}

impl<'a> Sources<'a> {
    pub fn new(project: &'a Project, home: &'a Path) -> Self {
        Self {
            project,
            home,
            remaining: 1024 * 1024,
            references: 64,
            versions: Versions::new(),
            text: BTreeMap::new(),
        }
    }
    pub fn automatic(&mut self) -> Option<Option<&str>> {
        if inputs::absent(&self.project.dir.join(".env")) {
            return Some(None);
        }
        self.read(&Spec {
            path: ".env",
            required: true,
            raw: false,
        })
    }
    pub fn read(&mut self, spec: &Spec<'_>) -> Option<Option<&str>> {
        self.references = self.references.checked_sub(1)?;
        let path = location(self.project, self.home, spec.path)?;
        if folded(&path)? == folded(&self.project.dir.join(".env"))?
            && !inputs::absent(&self.project.dir.join(".env.state.json"))
        {
            return None;
        }
        if !self.versions.contains_key(&path) {
            let version = if let Some((id, text)) = snapshot(&self.project.root, &path)? {
                self.remaining = self.remaining.checked_sub(text.len())?;
                self.text.insert(path.clone(), text);
                Some(id)
            } else {
                None
            };
            self.versions.insert(path.clone(), version);
        }
        let result = self.text.get(&path).map(|s| s.as_str());
        (result.is_some() || !spec.required).then_some(result)
    }
    pub fn finish(self) -> Option<Versions> {
        let automatic = self.project.dir.join(".env");
        if !self.project.unchanged()
            || !inputs::absent(&automatic)
                && (!self.text.contains_key(&automatic)
                    || !inputs::absent(&self.project.dir.join(".env.state.json")))
        {
            return None;
        }
        for (path, version) in &self.versions {
            match version {
                Some(id) if safe(&path.symlink_metadata().ok()?)? == *id => (),
                None if inputs::absent(path) => (),
                _ => return None,
            }
        }
        Some(self.versions)
    }
}
