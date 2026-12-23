//! Publish a generated Compose file through held directories. Compare the
//! previous bytes immediately before rename, and recheck the installed bytes
//! before each use. This detects observed changes, not arbitrary future edits.
mod parents;
use crate::{inputs, saved};
use hack_config_compiler::MAX_INPUT_BYTES;
use parents::Parents;
use std::{
    ffi::{CStr, CString},
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub(in crate::compose) struct Generated {
    parents: Parents,
    file: CString,
    pub path: PathBuf,
    prior: Option<Prior>,
    retire: bool,
    script: bool,
    text: String,
}

#[derive(PartialEq)]
struct Prior {
    bytes: Vec<u8>,
    mode: u32,
    dev: u64,
    ino: u64,
}

fn read(path: &Path) -> Option<Option<Prior>> {
    if inputs::absent(path) {
        return Some(None);
    }
    let record = saved::Record::registry(path, MAX_INPUT_BYTES)?;
    let meta = record.observed();
    let mode = meta.mode() & 0o7777;
    if !matches!(mode, 0o600 | 0o640 | 0o644 | 0o604) {
        return None;
    }
    Some(Some(Prior {
        bytes: record.contents().to_vec(),
        mode,
        dev: meta.dev(),
        ino: meta.ino(),
    }))
}

impl Generated {
    pub fn prepare(dir: &Path, parent: &'static CStr, name: &str, text: String) -> Option<Self> {
        let dir_path = dir.join(parent.to_str().ok()?);
        Self::at(dir, &dir_path, name, text)
    }

    pub fn at(root: &Path, dir: &Path, name: &str, text: String) -> Option<Self> {
        Self::plan(root, dir, name, text, false)
    }
    pub(super) fn installer(root: &Path, name: &str, text: String) -> Option<Self> {
        Self::plan(root, &root.join(".internal"), name, text, true)
    }
    fn mode(&self) -> u32 {
        if self.script { 0o644 } else { 0o600 }
    }
    fn plan(root: &Path, dir: &Path, name: &str, text: String, script: bool) -> Option<Self> {
        if text.len() > MAX_INPUT_BYTES
            || name.is_empty()
            || name.contains('/')
            || matches!(name, "." | "..")
        {
            return None;
        }
        let file = CString::new(name).ok()?;
        let parents = Parents::prepare(root, dir)?;
        let path = dir.join(name);
        let prior = read(&path)?;
        // Recover a readable, owner-controlled file only when we can
        // reproduce it exactly. Its replacement is always private.
        if script {
            // The path is content addressed. Never replace an unrelated file.
            if prior
                .as_ref()
                .is_some_and(|old| old.bytes != text.as_bytes())
            {
                return None;
            }
        } else if let Some(old) = &prior
            && old.mode != 0o600
            && (!name.ends_with(".override.yml") || old.bytes != text.as_bytes())
        {
            return None;
        }
        let plan = Self {
            retire: false,
            script,
            parents,
            file,
            path,
            prior,
            text,
        };
        plan.ready()?;
        Some(plan)
    }

    pub fn ready(&self) -> Option<()> {
        self.parents.check()?;
        (read(&self.path)? == self.prior).then_some(())
    }

    /// The CLI releases the canonical override lock during an attached
    /// service start. Use the same stable alias as the other Compose client.
    pub(super) fn foreground_env(&self, dir: &Path) -> Option<Self> {
        use sha2::{Digest, Sha256};
        let hash = Sha256::digest(self.text.as_bytes());
        let name = format!(
            "foreground-env.{:x}.override.yml",
            hack_runtime_core::Hex(hash)
        );
        let alias = Self::prepare(dir, c".internal", &name, self.text.clone())?;
        if alias
            .previous()
            .is_some_and(|prior| prior != self.text.as_bytes())
        {
            return None;
        }
        Some(alias)
    }
    pub fn previous(&self) -> Option<&[u8]> {
        self.prior.as_ref().map(|file| file.bytes.as_slice())
    }

    pub fn publish(&mut self) -> io::Result<()> {
        self.install(None, || Some(()))
    }

    /// For edits computed from more than the destination, also revalidate
    /// the selected checkout and inherited inputs just before publication.
    /// Another branch may have installed the same reference-only document
    /// while we waited. Reuse it only under the shared lock and with the
    /// intended bytes, private mode, checked parents and single link.
    pub(super) fn accept_published_references(&mut self) -> Option<()> {
        if self.file.as_c_str() != c"compose.env.override.yml"
            || self.retire
            || self.prior.is_some()
        {
            return Some(());
        }
        self.parents.ensure().ok()?;
        if let Some(file) = read(&self.path)? {
            if file.mode != self.mode() || file.bytes != self.text.as_bytes() {
                return None;
            }
            self.prior = Some(file);
        }
        Some(())
    }

    pub fn publish_checked(&mut self, check: impl Fn() -> Option<()>) -> io::Result<()> {
        self.install(None, check)
    }

    /// An address lookup can yield no override. A refresh compares
    /// against the bytes we actually published before running the child.
    pub fn install_optional(&mut self, text: Option<String>, after: bool) -> Option<bool> {
        if after {
            self.current()?;
            let prior = read(&self.path)??;
            if prior.mode != 0o600 || prior.bytes != self.text.as_bytes() {
                return None;
            }
            self.prior = Some(prior);
        }
        self.ready()?;
        if let Some(text) = text {
            if text.len() > MAX_INPUT_BYTES {
                return None;
            }
            self.text = text;
            self.publish().ok()?;
            return Some(true);
        }
        if self.prior.is_some() {
            self.parents.destination()?.unlink(&self.file);
        }
        self.parents.check()?;
        inputs::absent(&self.path).then_some(false)
    }

    /// Only a recognized, machine-generated legacy environment file can be
    /// retired. Move it aside under the shared claim, inspect the moved inode,
    /// then remove it. Never replace a new owner when recovering a stale plan.
    pub fn retire_environment(&mut self) {
        self.retire = true;
    }

    fn remove_literal(
        &self,
        directory: &saved::Directory,
        validate: impl Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        let changed = || io::Error::other("the generated environment file changed during cleanup");
        if self.file.as_c_str() != c"compose.env.override.yml" || self.prior.is_none() {
            return Err(changed());
        }
        let name = format!(
            ".compose.env.override.yml.{}.remove",
            crate::process::uuid()?
        );
        let aside = CString::new(name.as_str()).map_err(|_| changed())?;
        let path = self.path.with_file_name(name);
        validate()?;
        directory.move_exclusive(&self.file, directory, &aside)?;
        let same = self
            .parents
            .check()
            .and_then(|()| read(&path))
            .is_some_and(|moved| moved == self.prior);
        if !same {
            directory.move_exclusive(&aside, directory, &self.file)?;
            return Err(changed());
        }
        directory.unlink(&aside);
        if !inputs::absent(&path) {
            return Err(changed());
        }
        Ok(())
    }

    pub fn publish_locked(
        &mut self,
        lock: &CStr,
        check: impl Fn() -> Option<()>,
    ) -> io::Result<()> {
        self.install(Some(lock), check)
    }

    fn install(&mut self, lock: Option<&CStr>, check: impl Fn() -> Option<()>) -> io::Result<()> {
        let changed = || io::Error::other("generated file changed during the update");
        self.parents.ensure()?;
        let directory = self.parents.destination().ok_or_else(changed)?;
        let claim = lock
            .map(|name| crate::registry_lock::try_claim(directory, name))
            .transpose()?;
        let validate = || {
            check().ok_or_else(changed)?;
            if let Some(claim) = &claim {
                claim.owns().ok_or_else(changed)?;
            }
            self.ready().ok_or_else(changed)
        };
        validate()?;
        if self.retire {
            self.remove_literal(directory, validate)?;
        } else if !self
            .prior
            .as_ref()
            .is_some_and(|file| file.mode == self.mode() && file.bytes == self.text.as_bytes())
        {
            if self.script {
                directory.publish_installer(
                    &self.file,
                    self.text.as_bytes(),
                    self.prior.is_none(),
                    validate,
                )?;
            } else {
                directory.replace(&self.file, self.text.as_bytes(), validate)?;
            }
        }
        if let Some(claim) = &claim {
            claim.owns().ok_or_else(changed)?;
        }
        self.current().ok_or_else(changed)
    }

    pub fn current(&self) -> Option<()> {
        self.parents.check()?;
        self.parents.destination()?;
        if self.retire {
            return inputs::absent(&self.path).then_some(());
        }
        let file = read(&self.path)??;
        (file.mode == self.mode() && file.bytes == self.text.as_bytes()).then_some(())
    }
}
