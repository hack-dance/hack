//! Runtime commands update checkout-local usage only. The tracked branch
//! registry belongs to explicit branch management. A one-off has a slug, but
//! only up or restart knows which original branch name the user launched.
use crate::{
    inputs, output,
    project::Project,
    saved::{self, Directory},
};
use hack_config_compiler::MAX_INPUT_BYTES;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u8,
    branches: IndexMap<String, Entry>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub(super) last_used_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) name: Option<String>,
}

// Read-only views accept historical files with ordinary permissions.
// Updates still require the private-file and identity checks in read().
pub(super) fn observed(project: &Project) -> Option<IndexMap<String, Entry>> {
    let file = project.dir.join(".internal/branch-usage.json");
    if inputs::absent(&file) {
        return Some(IndexMap::new());
    }
    let text = inputs::document(&file)?;
    Some(Document::parse(text.as_deref().map(str::as_bytes))?.branches)
}
pub(super) fn last_used(project: &Project) -> Option<IndexMap<String, String>> {
    Some(
        observed(project)?
            .into_iter()
            .map(|(slug, e)| (slug, e.last_used_at))
            .collect(),
    )
}

impl Document {
    fn parse(bytes: Option<&[u8]>) -> Option<Self> {
        let Some(bytes) = bytes else {
            return Some(Self {
                version: 1,
                branches: IndexMap::new(),
            });
        };
        // Defer unfamiliar records while the request can still transfer.
        // Never edit a file we cannot account for in its entirety.
        let doc = hack_config_compiler::read_document(bytes).ok()?;
        inputs::import_budget(&doc)?;
        let data: Self = serde_json::from_slice(bytes).ok()?;
        if data.version != 1
            || data.branches.iter().any(|(slug, entry)| {
                slug == "__proto__"
                    || entry.last_used_at.is_empty()
                    || entry
                        .name
                        .as_deref()
                        .is_some_and(|name| name.is_empty() || name.encode_utf16().count() > 1024)
            })
        {
            return None;
        }
        Some(data)
    }

    fn update(mut self, slug: &str, now: String) -> Option<Vec<u8>> {
        let entry = self
            .branches
            .entry(slug.to_owned())
            .or_insert_with(|| Entry {
                last_used_at: String::new(),
                name: None,
            });
        entry.last_used_at = now;
        self.bytes()
    }

    fn bytes(mut self) -> Option<Vec<u8>> {
        self.branches.sort_by(|a, _, b, _| output::locale_cmp(a, b));
        // JSON.stringify enumerates array indexes before other keys.
        output::object_order(&mut self.branches);
        let mut bytes = serde_json::to_vec_pretty(&self).ok()?;
        bytes.push(b'\n');
        (bytes.len() <= MAX_INPUT_BYTES).then_some(bytes)
    }
}

fn read(path: &Path) -> Option<Option<Vec<u8>>> {
    if inputs::absent(path) {
        return Some(None);
    }
    saved::private_bytes(path, MAX_INPUT_BYTES).map(Some)
}

pub(super) struct Update {
    project: Directory,
    internal: Option<Directory>,
    path: PathBuf,
    prior: Option<Vec<u8>>,
    bytes: Vec<u8>,
}

impl Update {
    pub fn prepare(project: &Project, branch: &str) -> Option<Self> {
        Self::recorded_at(project, branch, output::now())
    }

    pub(super) fn recorded_at(project: &Project, slug: &str, now: String) -> Option<Self> {
        Self::plan(project, |doc| doc.update(slug, now))
    }

    pub(super) fn forget(project: &Project, slugs: &[&str]) -> Option<Option<Self>> {
        let mut removed = false;
        let update = Self::plan(project, |mut doc| {
            for slug in slugs {
                removed |= doc.branches.shift_remove(*slug).is_some();
            }
            doc.bytes()
        })?;
        Some(removed.then_some(update))
    }

    fn plan(project: &Project, render: impl FnOnce(Document) -> Option<Vec<u8>>) -> Option<Self> {
        let parent = Directory::hold(&project.dir, false)?;
        let root = project.dir.join(".internal");
        let internal = if inputs::absent(&root) {
            None
        } else {
            Some(Directory::hold(&root, false)?)
        };
        let path = root.join("branch-usage.json");
        let prior = read(&path)?;
        let bytes = render(Document::parse(prior.as_deref())?)?;
        parent.check()?;
        if let Some(dir) = &internal {
            dir.check()?;
        }
        Some(Self {
            project: parent,
            internal,
            path,
            prior,
            bytes,
        })
    }

    fn publish(&self) -> io::Result<()> {
        let changed = || io::Error::other("branch usage changed during the update");
        self.project.check().ok_or_else(changed)?;
        let created;
        let dir = if let Some(held) = &self.internal {
            held
        } else {
            self.project.ensure_child(c".internal")?;
            created = Directory::hold(self.path.parent().ok_or_else(changed)?, false)
                .ok_or_else(changed)?;
            &created
        };
        if self.prior.as_ref() == Some(&self.bytes) {
            return Ok(());
        }
        dir.replace(c"branch-usage.json", &self.bytes, || {
            self.project.check().ok_or_else(changed)?;
            if read(&self.path).ok_or_else(changed)? != self.prior {
                return Err(changed());
            }
            Ok(())
        })
    }

    pub(super) fn record_if_active(
        self,
        signal: &std::sync::atomic::AtomicUsize,
    ) -> io::Result<()> {
        if crate::process::interrupted_exit(signal).is_none()
            && let Some(message) = self.record()
        {
            output::stream::line(io::stderr(), &message, signal)?;
        }
        Ok(())
    }

    /// Usage is best effort. Never retry the command to repair metadata.
    pub fn record(self) -> Option<String> {
        self.publish()
            .err()
            .map(|err| format!("WARN: Failed to update {}: {err}", self.path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::DirBuilderExt};

    struct Checkout(PathBuf);
    impl Checkout {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .canonicalize()
                .unwrap()
                .join(crate::process::uuid().unwrap());
            fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
            let dir = root.join(".hack");
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            fs::write(dir.join("hack.config.json"), "{}").unwrap();
            Self(root)
        }
        fn project(&self) -> Project {
            Project::exact(&self.0, &self.0.join(".hack")).unwrap()
        }
    }

    impl Drop for Checkout {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_competing_update_replaces_neither_the_winner_nor_an_unrelated_entry() {
        let checkout = Checkout::new();
        let project = checkout.project();
        let first = Update::prepare(&project, "alpha").unwrap();
        assert!(!project.dir.join(".internal").exists());
        assert!(first.record().is_none());
        let old = Update::prepare(&project, "beta").unwrap();
        let new = Update::prepare(&project, "gamma").unwrap();
        let path = new.path.clone();
        assert!(new.record().is_none());
        let written = fs::read(&path).unwrap();
        assert!(old.record().unwrap().contains("changed during the update"));
        assert_eq!(fs::read(&path).unwrap(), written);
        let doc = Document::parse(Some(&written)).unwrap();
        assert!(doc.branches.contains_key("alpha") && doc.branches.contains_key("gamma"));
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn replacing_the_internal_directory_does_not_redirect_a_prepared_write() {
        let checkout = Checkout::new();
        let project = checkout.project();
        assert!(
            Update::prepare(&project, "alpha")
                .unwrap()
                .record()
                .is_none()
        );
        let next = Update::prepare(&project, "other").unwrap();
        let old = project.dir.join("previous");
        let internal = project.dir.join(".internal");
        let previous = fs::read(&next.path).unwrap();
        fs::rename(&internal, &old).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&internal).unwrap();
        assert!(next.record().is_some());
        assert_eq!(fs::read_dir(internal).unwrap().count(), 0);
        assert_eq!(fs::read(old.join("branch-usage.json")).unwrap(), previous);
    }
}
