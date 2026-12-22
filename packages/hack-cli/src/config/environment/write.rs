//! Publish one ordinary YAML layer or a private legacy dotenv. The TypeScript owner uses the same
//! .internal/<layer>.lock and managed ignore block. Acquire a busy lock
//! through that owner before making any changes here.
use super::*;
use crate::{registry_lock, saved::Directory};
use std::{
    ffi::CString,
    os::unix::fs::{MetadataExt, PermissionsExt},
};

const BEGIN: &str =
    "# managed by hack — machine-local generated files (do not edit between markers)";
const END: &str = "# end managed by hack";
pub(crate) const READ_ONLY: &str = "WARN: .hack/.gitignore is read-only and lacks Hack's current managed block, so Hack left it unchanged. Make it writable (chmod u+w .hack/.gitignore), then run 'hack doctor --fix' and commit it.";

fn block() -> String {
    let rules = crate::private_files::load();
    std::iter::once(BEGIN.to_owned())
        .chain(
            rules
                .generated_state_dirs
                .into_iter()
                .map(|dir| format!("{dir}/")),
        )
        .chain(rules.hack_dir_ignore)
        .chain(std::iter::once(END.to_owned()))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn merged(text: Option<&str>) -> Option<String> {
    let block = block();
    let Some(text) = text else {
        return Some(format!("{block}\n"));
    };
    let lines: Vec<_> = text.split('\n').collect();
    let mut result = if let Some(begin) = lines.iter().position(|s| settings::trim(s) == BEGIN) {
        let end = lines
            .iter()
            .enumerate()
            .skip(begin + 1)
            .find(|(_, s)| settings::trim(s) == END)?
            .0;
        if lines[begin + 1..end]
            .iter()
            .any(|s| settings::trim(s) == BEGIN)
        {
            return None;
        }
        let mut next = lines[..begin].to_vec();
        next.push(&block);
        next.extend_from_slice(&lines[end + 1..]);
        next.join("\n")
    } else {
        let mut next = text.to_owned();
        if !next.ends_with('\n') {
            next.push('\n');
        }
        if !settings::trim(text).is_empty() {
            next.push('\n');
        }
        next + &block
    };
    if !result.ends_with('\n') {
        result.push('\n');
    }
    Some(result)
}

pub(super) use crate::inputs::Prior;

#[derive(PartialEq)]
pub(super) enum Destination {
    Overlay,
    Shared,
    Local,
    Dotenv(Box<super::mutate::dotenv::Policy>),
}

impl Destination {
    fn private(&self) -> bool {
        matches!(self, Self::Local | Self::Dotenv(_))
    }
}

pub(super) struct Write<'a> {
    cmd: &'a Invocation,
    destination: Destination,
    pub(super) selected: Selection,
    directory: Directory,
    layer: CString,
    pub(super) path: PathBuf,
    lock: CString,
    pub(super) before: Prior,
    pub(super) secret: bool,
    pub(super) authority: Option<authority::Authority>,
    ignore: Prior,
    merged: String,
}

fn stale() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

impl<'a> Write<'a> {
    pub(super) fn prepare(
        cmd: &'a Invocation,
        selected: Selection,
        filename: &str,
        destination: Destination,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let dir = &selected.project.dir;
        if dir != &selected.project.root.join(".hack") {
            return None;
        }
        let directory = Directory::hold(dir, false)?;
        let internal = dir.join(".internal");
        let stage = dir.join(".hack-staging");
        if !inputs::absent(&stage) {
            Directory::hold(&stage, true)?;
            let marker = stage.join(".gitignore");
            if !inputs::absent(&marker)
                && crate::saved::private_bytes(&marker, 2).as_deref() != Some(b"*\n")
            {
                return None;
            }
        }
        let layer = CString::new(filename).ok()?;
        let path = dir.join(filename);
        let before = Prior::read(&path)?;
        let ignore = Prior::read(&dir.join(".gitignore"))?;
        let merged = merged(ignore.text.as_deref())?;
        let lock = format!("{filename}.lock");
        if !inputs::absent(&internal) {
            Directory::hold(&internal, false)?;
            if !inputs::absent(&internal.join(&lock))
                || !inputs::absent(&internal.join(format!("{lock}.recovery")))
            {
                return None;
            }
        }
        selected.overlays(signal)?;
        let plan = Self {
            cmd,
            destination,
            selected,
            directory,
            layer,
            path,
            lock: CString::new(lock).ok()?,
            before,
            secret: cmd.flag("secret"),
            authority: None,
            ignore,
            merged,
        };
        plan.check(signal)?;
        Some(plan)
    }

    pub(super) fn check(&self, signal: &AtomicUsize) -> Option<()> {
        self.directory.check()?;
        self.selected.unchanged()?;
        if let Some(owner) = &self.authority {
            owner.check(&self.selected.project.root, signal)?;
        }
        if self.destination.private() {
            worktree::untracked(&self.selected.project.root, &self.path, signal)?;
        }
        if bundle::interrupted(signal).is_some()
            || Selection::read(self.cmd, signal)? != self.selected
        {
            return None;
        }
        // Git and project resolution may run child processes. Confirm the
        // layer family and the backend after both have settled.
        let modern = super::mutate::has_layers(
            &self.selected,
            matches!(self.destination, Destination::Dotenv(_)),
        )?;
        if let Destination::Dotenv(policy) = &self.destination {
            (!modern).then_some(())?;
            policy.check(&self.selected)?;
        } else {
            if matches!(self.cmd.path.as_str(), "env set" | "env unset") && !modern {
                if !self.cmd.flag("ref") {
                    return None;
                }
                execution::no_legacy(&self.selected.project.dir)?;
            }
            if !inputs::absent(&self.selected.project.dir.join("hack.env.json")) {
                super::migration::local_inputs(&self.selected.project.dir)?;
            }
        }
        if bundle::interrupted(signal).is_some() || Prior::read(&self.path)? != self.before {
            return None;
        }
        Some(())
    }

    pub(super) fn private_destination(&self, signal: &AtomicUsize) -> Option<()> {
        let root = &self.selected.project.root;
        if worktree::repository(root, signal)?.is_some()
            && !worktree::ignored(root, &self.path, signal)?
        {
            return None;
        }
        Some(())
    }

    pub(super) fn store(
        &self,
        doc: &mut yaml::Document,
        scope: &str,
        key: &str,
        value: String,
    ) -> Option<yaml::Cell> {
        match &self.authority {
            Some(owner) => owner.store(doc, scope, key, value),
            None if !self.secret => Some(yaml::Cell::Plain(value)),
            None => None,
        }
    }
    pub(super) fn created_key(&self) -> bool {
        self.authority.as_ref().is_some_and(|reader| reader.created)
    }

    pub(super) fn encrypting(&self) -> bool {
        self.secret
    }

    /// Publication can change the ignore file first. Even if a late conflict
    /// prevents the layer write, the caller must never replay this mutation.
    pub(super) fn publish(&self, text: &str, signal: &AtomicUsize) -> io::Result<()> {
        self.check(signal).ok_or_else(stale)?;
        self.directory.ensure_child(c".internal")?;
        let dir = &self.selected.project.dir;
        let internal = Directory::hold(&dir.join(".internal"), false).ok_or_else(stale)?;
        // The batch lock always precedes the layer lock, as in the TypeScript writer.
        let batch = if self.cmd.path == "env hydrate" {
            Some(registry_lock::try_claim(&internal, c"env-hydrate.lock")?)
        } else {
            None
        };
        let claim = registry_lock::try_claim(&internal, &self.lock)?;
        let check = || {
            internal.check().ok_or_else(stale)?;
            if let Some(owner) = &batch {
                owner.owns().ok_or_else(stale)?;
            }
            claim.owns().ok_or_else(stale)?;
            self.check(signal).ok_or_else(stale)
        };
        if batch.is_some() && self.before.text.as_deref() == Some(text) {
            return check();
        }
        let ignore = dir.join(".gitignore");
        let verify = || {
            check()?;
            (Prior::read(&ignore).as_ref() == Some(&self.ignore))
                .then_some(())
                .ok_or_else(stale)
        };
        verify()?;
        let root = &self.selected.project.root;
        let repair = !matches!(self.cmd.path.as_str(), "env unset" | "env protect")
            || (worktree::repository(root, signal)
                .ok_or_else(stale)?
                .is_some()
                && !worktree::ignored(root, &self.path, signal).ok_or_else(stale)?);
        let update = repair
            && matches!(self.destination, Destination::Overlay | Destination::Local)
            && self.ignore.text.as_deref() != Some(&self.merged);
        if update && self.ignore.readonly() {
            output::diagnostic(READ_ONLY);
        } else if update {
            self.directory.publish_ignored(
                c".gitignore",
                self.merged.as_bytes(),
                self.ignore.perms(),
                verify,
            )?;
        }
        let validate = || {
            check()?;
            let expected = if update && !self.ignore.readonly() {
                Some(self.merged.as_str())
            } else {
                self.ignore.text.as_deref()
            };
            if inputs::document(&ignore).ok_or_else(stale)?.as_deref() != expected {
                return Err(stale());
            }
            if self.destination.private() {
                self.private_destination(signal).ok_or_else(stale)?;
                check()?;
            }
            Ok(())
        };
        if self.destination.private() {
            // Even an identical set must repair the ignore rules and
            // tighten the existing inode without rewriting its contents.
            if self.before.text.as_deref() == Some(text) {
                let file = self.directory.file(&self.layer, libc::O_RDONLY)?;
                validate()?;
                let meta = file.metadata()?;
                if !self.directory.names(&self.layer, &meta)
                    || meta.nlink() != 1
                    || self.before.meta
                        != Some((meta.dev(), meta.ino(), meta.mode() & 0o777, meta.gid()))
                {
                    return Err(stale());
                }
                if meta.mode() & 0o077 != 0 {
                    file.set_permissions(fs::Permissions::from_mode(0o600))?;
                    file.sync_all()?;
                }
                return self
                    .directory
                    .names(&self.layer, &file.metadata()?)
                    .then_some(())
                    .ok_or_else(stale);
            }
            self.directory.publish_ignored(
                &self.layer,
                text.as_bytes(),
                self.before.perms(),
                validate,
            )
        } else {
            self.directory.publish_project(
                &self.layer,
                text.as_bytes(),
                self.before.perms(),
                validate,
            )
        }
    }
}
