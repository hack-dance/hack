use super::super::Tree;
use super::{Check, MANUAL, layer};
use crate::{config, inputs};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};
use zeroize::Zeroizing;

pub(super) fn yaml(text: &str) -> Check<Value> {
    if !inputs::ordinary_yaml(text) {
        return Err(MANUAL);
    }
    let doc: Value = serde_yaml_ng::from_str(text).map_err(|_| MANUAL)?;
    inputs::import_budget(&doc).ok_or(MANUAL)?;
    let mut queue = vec![&doc];
    let mut left = 16384usize;
    while let Some(value) = queue.pop() {
        match value {
            Value::Array(items) => queue.extend(items),
            Value::Object(items) if !items.contains_key("<<") => queue.extend(items.values()),
            Value::Object(_) => return Err(MANUAL),
            _ => continue,
        }
        left = left.checked_sub(1).ok_or(MANUAL)?;
        if queue.len() > 16384 {
            return Err(MANUAL);
        }
    }
    Ok(doc)
}
fn suffix(name: &str) -> bool {
    [".yml", ".yaml", ".json"]
        .iter()
        .any(|ext| name.ends_with(ext))
}
fn generated(
    tree: &mut Tree<'_>,
    dir: &Path,
    depth: usize,
    seen: &mut BTreeSet<PathBuf>,
) -> Option<()> {
    let held = tree.path(dir)?;
    if depth > 16 || seen.len() >= 4096 {
        return None;
    }
    if !held.complete {
        return Some(());
    }
    if !held.info.is_dir() || !seen.insert(held.path.clone()) {
        return None;
    }
    for item in fs::read_dir(held.path).ok()? {
        let entry = item.ok()?;
        let path = entry.path();
        let file_type = entry.file_type().ok()?;
        let name = entry.file_name();
        let name = name.to_str()?;
        if file_type.is_dir() || file_type.is_symlink() && fs::metadata(&path).ok()?.is_dir() {
            generated(tree, &path, depth + 1, seen)?;
        } else if suffix(name) || name.starts_with(".env") {
            let e = tree.path(&path)?;
            if !e.complete || !e.info.is_file() {
                return None;
            }
        }
    }
    Some(())
}

pub(super) fn checkout(root: &Path, dir: &Path, signal: &AtomicUsize) -> Option<()> {
    let mut tree = Tree::new(signal, false);
    for path in [root, dir] {
        let held = tree.path(path)?;
        if !held.complete || !held.info.is_dir() {
            return None;
        }
    }
    let mut files = vec![root.join(".env")];
    for item in fs::read_dir(dir).ok()? {
        let item = item.ok()?;
        let file = item.file_name();
        let name = file.to_str()?;
        if name == ".env"
            || name.starts_with(".env.")
            || suffix(name)
                && ["hack.config.", "hack.env.", "docker-compose."]
                    .iter()
                    .any(|s| name.starts_with(s))
        {
            files.push(item.path());
        }
    }
    for path in files {
        let entry = tree.path(&path)?;
        if entry.complete && !entry.info.is_file() {
            return None;
        }
    }
    let mut seen = BTreeSet::new();
    for directory in [".internal", ".branch"] {
        generated(&mut tree, &dir.join(directory), 0, &mut seen)?;
    }
    tree.finish()
}

pub(super) struct Inputs<'a> {
    tree: Tree<'a>,
    left: usize,
}

impl<'a> Inputs<'a> {
    pub fn new(signal: &'a AtomicUsize) -> Self {
        Self {
            tree: Tree::new(signal, false),
            left: 4 * 1024 * 1024,
        }
    }

    pub fn read(&mut self, path: &Path) -> Check<Option<Zeroizing<String>>> {
        let held = self.tree.path(path).ok_or(MANUAL)?;
        if !held.complete {
            return if inputs::absent(path) {
                Ok(None)
            } else {
                Err(MANUAL)
            };
        }
        // SAFETY: getuid has no arguments or failure case.
        let uid = unsafe { libc::getuid() };
        if !held.info.is_file()
            || held.path != path
            || held.info.uid() != uid
            || held.info.len() > self.left.min(1024 * 1024) as u64
        {
            return Err(MANUAL);
        }
        let bytes = Zeroizing::new(inputs::document(path).flatten().ok_or(MANUAL)?);
        let now = fs::symlink_metadata(path).map_err(|_| MANUAL)?;
        if inputs::identity(&held.info) != inputs::identity(&now)
            || now.mode() != held.info.mode()
            || now.uid() != uid
        {
            return Err(MANUAL);
        }
        self.left = self.left.checked_sub(bytes.len()).ok_or(MANUAL)?;
        Ok(Some(bytes))
    }
    pub fn project(&mut self, dir: &Path) -> Check<Value> {
        if let Some(text) = self.read(&dir.join("hack.config.json"))? {
            return object(&text);
        }
        match self.read(&dir.join("hack.toml"))? {
            None => Ok(json!({})),
            Some(text) => toml::from_str(&text).map_err(|_| MANUAL),
        }
    }
    pub fn global(&mut self, home: &Path) -> Check<Value> {
        match self.read(&home.join("hack.config.json"))? {
            None => Ok(json!({})),
            Some(text) => object(&text),
        }
    }
    pub fn environment(&mut self, dir: &Path, local: bool) -> Check {
        let mut files = BTreeSet::new();
        for item in fs::read_dir(dir).map_err(|_| MANUAL)? {
            let name = item
                .map_err(|_| MANUAL)?
                .file_name()
                .into_string()
                .map_err(|_| MANUAL)?;
            if name == ".env"
                || name
                    .strip_prefix(".env.")
                    .is_some_and(|v| !config::ignored_dotenv(v))
                || name == "hack.env.json"
                || managed(&name)
            {
                files.insert(name);
                if files.len() > 64 {
                    return Err(MANUAL);
                }
            }
        }
        if local
            && files.contains(".env")
            && !files.contains("hack.env.json")
            && files.iter().any(|s| managed(s))
            && self
                .read(&dir.join(".env.state.json"))?
                .is_some_and(|value| config::materialized_state(&value).is_some())
        {
            files.remove(".env");
        }
        for name in files {
            let text = self.read(&dir.join(&name))?.ok_or(MANUAL)?;
            layer(&name, &text)?;
        }
        Ok(())
    }
    pub fn finish(self) -> Check {
        self.tree.finish().ok_or(MANUAL)
    }
}

fn managed(name: &str) -> bool {
    name.starts_with("hack.env.") && name.ends_with(".yaml")
}
fn object(text: &str) -> Check<Value> {
    let doc = hack_config_compiler::read_document(text.as_bytes()).map_err(|_| MANUAL)?;
    doc.is_object().then_some(doc).ok_or(MANUAL)
}
