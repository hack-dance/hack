//! Protect generated files without editing a tracked .gitignore. Add only
//! the selected project's block. A damaged or outdated block needs the
//! complete merge logic, so hand it off before making any change.
use crate::{inputs, project::Project, saved::Directory, settings, worktree};
use hack_config_compiler::MAX_INPUT_BYTES;
use std::{
    io,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

enum Info {
    Existing(Directory),
    Missing { common: Directory },
}

pub(crate) struct Addition {
    repository: worktree::Repository,
    info: Info,
    path: PathBuf,
    prior: Option<String>,
    permissions: Option<(u32, u32)>,
    text: String,
}

fn block(prefix: &str) -> Option<String> {
    if prefix.is_empty() || prefix.contains(['\r', '\n']) {
        return None;
    }
    let anchor = format!("/{prefix}/");
    let mut escaped = String::new();
    for c in anchor.chars() {
        if "\\*?[]".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    let mut text = format!(
        "# managed by hack — machine-local generated files under {anchor} (do not edit between markers)\n"
    );
    for entry in hack_runtime_core::project::project_ignore_patterns() {
        let pattern = if let Some(pattern) = entry.strip_prefix('!') {
            text.push('!');
            pattern
        } else {
            &entry
        };
        text.push_str(&escaped);
        text.push_str(pattern);
        text.push('\n');
    }
    text.push_str(&format!("# end managed by hack: {anchor}\n"));
    Some(text)
}

fn permission(path: &Path, existing: bool) -> Option<Option<(u32, u32)>> {
    if !existing {
        return inputs::absent(path).then_some(None);
    }
    let meta = path.symlink_metadata().ok()?;
    // SAFETY: getuid has no preconditions.
    (meta.is_file() && meta.uid() == unsafe { libc::getuid() } && meta.nlink() == 1)
        .then_some(Some((meta.mode() & 0o7777, meta.gid())))
}

impl Addition {
    pub fn prepare(project: &Project, signal: &AtomicUsize) -> Option<Option<Self>> {
        Self::plan(project, || worktree::repository(&project.root, signal))
    }

    /// The remote selection and its active-service check belong to the same
    /// checkout even when invoked by a Git hook in another repository.
    pub fn for_selection(project: &Project, signal: &AtomicUsize) -> Option<Option<Self>> {
        Self::plan(project, || {
            worktree::selected_repository(&project.root, signal)
        })
    }

    fn plan(
        project: &Project,
        resolve: impl FnOnce() -> Option<Option<worktree::Repository>>,
    ) -> Option<Option<Self>> {
        if !inputs::absent(&project.dir.join(".git")) {
            return None;
        }
        let Some(repository) = resolve()? else {
            return Some(None);
        };
        let block = block(project.dir.strip_prefix(&repository.root).ok()?.to_str()?)?;
        let parent = repository.common().join("info");
        let path = parent.join("exclude");
        // An empty Git template omits info/. Preparing a command must not
        // create Git state or follow a replacement through the working tree.
        if inputs::absent(&parent) {
            let common = Directory::hold(repository.common(), false)?;
            if block.len() > MAX_INPUT_BYTES
                || !repository.still_bound()
                || !inputs::absent(&parent)
            {
                return None;
            }
            return Some(Some(Self {
                repository,
                info: Info::Missing { common },
                path,
                prior: None,
                permissions: None,
                text: block,
            }));
        }
        let info = Directory::hold(&parent, false)?;
        let prior = inputs::document(&path)?;
        let mut text = String::new();
        if let Some(current) = prior.as_deref() {
            let begin = block.lines().next()?;
            if let Some((offset, _)) = current.match_indices(begin).next() {
                return ((offset == 0 || current[..offset].ends_with('\n'))
                    && current[offset..].starts_with(&block)
                    && current.ends_with('\n'))
                .then_some(None);
            }
            text.push_str(current);
            if !current.ends_with('\n') {
                text.push('\n');
            }
            if !settings::trim(current).is_empty() {
                text.push('\n');
            }
        }
        text.push_str(&block);
        let permissions = permission(&path, prior.is_some())?;
        if let Some((mode, _)) = permissions {
            if mode & 0o222 == 0 {
                return Some(None);
            }
            if !matches!(mode, 0o600 | 0o640 | 0o644) {
                return None;
            }
        }
        if text.len() > MAX_INPUT_BYTES {
            return None;
        }
        info.check()?;
        Some(Some(Self {
            repository,
            info: Info::Existing(info),
            path,
            prior,
            permissions,
            text,
        }))
    }

    pub fn publish(self, signal: &AtomicUsize) -> io::Result<()> {
        let info = match self.info {
            Info::Existing(info) => info,
            Info::Missing { common } => {
                if !self.repository.unchanged(signal) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                let path = self.repository.common().join("info");
                let created = common.create_git_info().is_ok();
                common.check().ok_or(io::ErrorKind::InvalidData)?;
                if !self.repository.still_bound() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                if !created {
                    // Read-only checkout or another writer won. Never open
                    // the winner for repair. A new link is a path conflict.
                    if inputs::absent(&path) || path.symlink_metadata()?.is_dir() {
                        return Ok(());
                    }
                    return Err(io::ErrorKind::InvalidData.into());
                }
                Directory::hold(&path, false).ok_or(io::ErrorKind::InvalidData)?
            }
        };
        // Git repairs are best effort. Private dotenv edits independently
        // require Git to confirm that the target is ignored before writing.
        let _ = info.replace_exclude(self.text.as_bytes(), self.permissions, || {
            if !self.repository.unchanged(signal)
                || inputs::document(&self.path).as_ref() != Some(&self.prior)
                || permission(&self.path, self.prior.is_some()) != Some(self.permissions)
                // SAFETY: a single constant component relative to a held fd.
                || (self.prior.is_some() && unsafe {
                    libc::faccessat(info.as_raw_fd(), c"exclude".as_ptr(), libc::W_OK, 0)
                } != 0)
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(())
        });
        Ok(())
    }
}
