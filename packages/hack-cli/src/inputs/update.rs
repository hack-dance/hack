//! Conditional, single-document updates shared by JSON and Compose writers.
//! Never switch executables once a writer has taken the project lock.
use crate::{
    inputs::{Prior, absent},
    process,
    project::registration,
    saved::Directory,
};
use crate::{output, registry_lock::wait};
use std::{
    ffi::CString,
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};
use std::{process::ExitCode, time::Duration};

pub(crate) struct Update {
    pub path: PathBuf,
    prior: Prior,
    directory: Directory,
    new_directory: bool,
    name: CString,
}

impl Update {
    pub fn read(path: &Path) -> Option<Self> {
        let parent = path.parent()?;
        let new_directory = absent(parent);
        let directory = Directory::hold(
            if new_directory {
                parent.parent()?
            } else {
                parent
            },
            false,
        )?;
        let prior = if new_directory {
            Prior {
                text: None,
                meta: None,
            }
        } else {
            Prior::read(path)?
        };
        Some(Self {
            path: path.into(),
            prior,
            directory,
            new_directory,
            name: CString::new(path.file_name()?.as_encoded_bytes()).ok()?,
        })
    }

    pub fn previous(&self) -> Option<&str> {
        self.prior.text.as_deref()
    }

    /// Only remove the exact file whose bytes and ownership the caller reviewed.
    /// Pin its inode as for publish, and leave any siblings or replacement alone.
    pub(crate) fn remove(&self, signal: &AtomicUsize) -> io::Result<()> {
        let stale = || io::Error::from(io::ErrorKind::InvalidData);
        let (dev, ino, ..) = self.prior.meta.ok_or_else(stale)?;
        if self.prior.readonly() || self.new_directory {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let file = self.directory.file(&self.name, libc::O_RDONLY)?;
        file.try_lock().map_err(io::Error::from)?;
        let meta = file.metadata()?;
        if (meta.dev(), meta.ino()) != (dev, ino)
            || Prior::read(&self.path).as_ref() != Some(&self.prior)
            || self.directory.check().is_none()
            || !self.directory.names(&self.name, &meta)
            || process::interrupted_exit(signal).is_some()
        {
            return Err(stale());
        }
        self.directory.unlink(&self.name);
        self.directory.sync()?;
        if !absent(&self.path) {
            return Err(stale());
        }
        Ok(())
    }

    pub fn publish(
        &self,
        text: &str,
        signal: &AtomicUsize,
        validate: impl Fn() -> Option<()>,
    ) -> io::Result<bool> {
        self.publish_to(text, signal, false, validate)
    }
    pub(crate) fn publish_local(
        &self,
        text: &str,
        signal: &AtomicUsize,
        validate: impl Fn() -> Option<()>,
    ) -> io::Result<bool> {
        self.publish_to(text, signal, true, validate)
    }
    fn publish_to(
        &self,
        text: &str,
        signal: &AtomicUsize,
        local: bool,
        validate: impl Fn() -> Option<()>,
    ) -> io::Result<bool> {
        let stale = || io::Error::from(io::ErrorKind::InvalidData);
        let parent = self.path.parent().ok_or_else(stale)?;
        let check = || {
            self.directory.check().ok_or_else(stale)?;
            if process::interrupted_exit(signal).is_some()
                || !(self.new_directory && absent(parent)
                    || Prior::read(&self.path).as_ref() == Some(&self.prior))
            {
                return Err(stale());
            }
            validate().ok_or_else(stale)
        };
        check()?;
        if self.previous() == Some(text) {
            return Ok(false);
        }
        if self.prior.readonly() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let created;
        let dir = if self.new_directory {
            if !absent(parent) {
                return Err(stale());
            }
            created = registration::directory(parent, true).ok_or_else(stale)?;
            &created
        } else {
            &self.directory
        };
        // Hold the original inode through validation and replacement. Otherwise two
        // Rust writers can both pass the final check before either rename. External
        // editors may ignore the advisory lock, so still compare identity and bytes.
        // Missing targets already use exclusive creation.
        let _existing = if let Some((dev, ino, ..)) = self.prior.meta {
            let file = dir.file(&self.name, libc::O_RDONLY)?;
            let meta = file.metadata()?;
            if (meta.dev(), meta.ino()) != (dev, ino) {
                return Err(stale());
            }
            file.try_lock().map_err(io::Error::from)?;
            Some(file)
        } else {
            None
        };
        if local {
            dir.publish_ignored(&self.name, text.as_bytes(), self.prior.perms(), check)?;
        } else {
            dir.publish_project(&self.name, text.as_bytes(), self.prior.perms(), check)?;
        }
        dir.sync()?;
        if Prior::read(&self.path)
            .as_ref()
            .and_then(|p| p.text.as_deref())
            != Some(text)
        {
            return Err(stale());
        }
        Ok(true)
    }
}

// Match JSON.stringify's two-space indentation and ECMAScript number
// spelling. serde_json still owns all escaping, including object keys.
fn timeout(path: &Path, lock_name: &str, busy: bool, json: bool) -> io::Result<ExitCode> {
    let lock = path.with_file_name(".internal").join(lock_name);
    let lock = lock.display();
    let path = path.display();
    let message = if busy {
        format!(
            "Refused to update {path}: its lock at {lock} was left by a process that has exited, and the recovery guard is busy (interrupted recovery requires offline inspection) at {lock}.recovery; gave up after waiting 10s. Nothing was written. If no hack env command is running, remove {lock}.recovery and {lock}, then retry."
        )
    } else {
        format!(
            "Another hack env command is writing {path}; gave up after waiting 10s for its lock at {lock}. Nothing was written. Retry when it finishes. If no hack env command is running, Hack cannot reclaim that lock itself: remove {lock} and retry."
        )
    };
    output::closed(json, &message)
}

pub(crate) fn locked(
    path: &Path,
    signal: &AtomicUsize,
    json: bool,
    validate: impl Fn() -> Option<()>,
    run: impl FnOnce(&dyn Fn() -> Option<()>) -> io::Result<ExitCode>,
) -> io::Result<ExitCode> {
    let changed = || match process::interrupted_exit(signal) {
        Some(code) => Ok(code),
        None => output::failure(
            json,
            "E_PATH_CONFLICT",
            "Could not confirm ownership of the selected file. Inspect it before retrying.",
        ),
    };
    let Some((parent, name)) = path.parent().zip(path.file_name().and_then(|n| n.to_str())) else {
        return changed();
    };
    let lock_name = format!("{name}.lock");
    let Ok(name) = CString::new(lock_name.as_bytes()) else {
        return changed();
    };
    let lock_dir = || {
        validate()?;
        if process::interrupted_exit(signal).is_some() {
            return None;
        }
        let dir = Directory::hold(parent, false)?;
        dir.ensure_child(c".internal").ok()?;
        Directory::hold(&parent.join(".internal"), false)
    };
    let Some(dir) = lock_dir() else {
        if parent
            .join(".internal")
            .symlink_metadata()
            .is_ok_and(|m| !m.is_dir())
        {
            return output::failure(
                json,
                "E_PATH_CONFLICT",
                &format!(
                    "Refused to update {}: the .internal entry beside it is a symlink or not a directory, so its write lock cannot be taken safely. Replace it with a regular directory and retry. Nothing was written.",
                    path.display()
                ),
            );
        }
        return changed();
    };
    let guard = match wait::acquire(&dir, &name, signal, Duration::from_secs(10)) {
        Ok(lock) => lock,
        Err(wait::Error::Timeout { recovery_busy }) => {
            return timeout(path, &lock_name, recovery_busy, json);
        }
        Err(wait::Error::Changed) => return changed(),
    };
    let owns = || {
        validate()?;
        dir.check()?;
        guard.owns()
    };
    if owns().is_none() || process::interrupted_exit(signal).is_some() {
        return changed();
    }
    run(&owns)
}
