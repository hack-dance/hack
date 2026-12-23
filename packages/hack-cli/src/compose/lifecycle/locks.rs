//! Same order, names and receipts as checkout/copy and project-name
//! admission in project-autostart-intent.ts. The effective Compose name
//! serializes two different checkouts targeting the same Docker project.
use super::*;
pub(super) use crate::registry_lock::wait::Error as WaitError;

const COMMAND_WAIT: Duration = Duration::from_secs(180);
use crate::{
    registry_lock::{self, Claim},
    saved::Directory,
};
use hack_runtime_core::Hex;
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString};

fn name(value: &str) -> Option<CString> {
    CString::new(format!("{:x}.lock", Hex(Sha256::digest(value.as_bytes())))).ok()
}

use crate::inputs::trusted;

pub(super) struct Locks {
    base: Directory,
    path: std::path::PathBuf,
    copy: CString,
    project: CString,
}

impl Locks {
    pub(super) fn select(selection: &Selection, project: &str) -> Option<Self> {
        let parent = crate::project::registration::home()?;
        if crate::inputs::absent(&parent) {
            let owner = Directory::hold(parent.parent()?, false)?;
            let name = CString::new(parent.file_name()?.as_encoded_bytes()).ok()?;
            owner.ensure_child(&name).ok()?;
            owner.check()?;
        }
        let base = Directory::hold(&parent, false)?;
        let path = parent.join("autostart-locks");
        let physical = selection.project.dir.canonicalize().ok()?;
        if physical != selection.project.dir {
            return None;
        }
        let copy = name(&format!(
            "checkout:{}\0{}",
            physical.to_str()?,
            selection.instance.branch.as_deref().unwrap_or_default()
        ))?;
        Some(Self {
            base,
            path,
            copy,
            project: name(project)?,
        })
    }

    fn directory(&self, signal: &AtomicUsize) -> Option<Directory> {
        self.base.check()?;
        self.base.ensure_child(c"autostart-locks").ok()?;
        let dir = Directory::hold(&self.path, false)?;
        trusted(&self.path, signal)?;
        self.base.check()?;
        Some(dir)
    }

    pub(super) fn run<T>(
        &self,
        signal: &AtomicUsize,
        f: impl FnOnce(&dyn Held) -> T,
    ) -> Result<T, WaitError> {
        let dir = self.directory(signal).ok_or(WaitError::Changed)?;
        let held = Claims::wait(
            &dir,
            vec![self.copy.as_c_str(), self.project.as_c_str()],
            signal,
            COMMAND_WAIT,
        )?;
        Ok(f(&held))
    }
}

/// User commands can call Hack recursively. Release all writer claims
/// before a hook, then reacquire them in the original order. There is
/// no transfer or second dispatch if admission has changed in between.
pub(in crate::compose) trait Held {
    fn check(&self) -> Option<()>;
    fn outside(&self, run: &dyn Fn() -> Result<(), Error>) -> Result<(), Error>;
}
pub(in crate::compose) struct Claims<'a> {
    directory: &'a Directory,
    names: Vec<&'a CStr>,
    signal: &'a AtomicUsize,
    claims: std::cell::RefCell<Vec<Claim<'a>>>,
}

impl<'a> Claims<'a> {
    pub(in crate::compose) fn acquire(
        directory: &'a Directory,
        names: Vec<&'a CStr>,
        signal: &'a AtomicUsize,
    ) -> Option<Self> {
        Self::wait(directory, names, signal, COMMAND_WAIT).ok()
    }

    fn wait(
        directory: &'a Directory,
        names: Vec<&'a CStr>,
        signal: &'a AtomicUsize,
        timeout: Duration,
    ) -> Result<Self, WaitError> {
        let held = Self {
            directory,
            names,
            signal,
            claims: Default::default(),
        };
        held.enter(timeout)?;
        Ok(held)
    }
    fn enter(&self, timeout: Duration) -> Result<(), WaitError> {
        self.directory.check().ok_or(WaitError::Changed)?;
        let claims = self
            .names
            .iter()
            .map(|key| registry_lock::wait::acquire(self.directory, key, self.signal, timeout))
            .collect::<Result<Vec<_>, _>>()?;
        self.claims.replace(claims);
        self.check().ok_or(WaitError::Changed)
    }
}
impl Held for Claims<'_> {
    fn check(&self) -> Option<()> {
        self.directory.check()?;
        let claims = self.claims.borrow();
        (claims.len() == self.names.len()).then_some(())?;
        for claim in claims.iter() {
            claim.owns()?;
        }
        Some(())
    }
    fn outside(&self, run: &dyn Fn() -> Result<(), Error>) -> Result<(), Error> {
        self.check().ok_or_else(conflict)?;
        self.claims.borrow_mut().clear();
        run()?;
        self.enter(COMMAND_WAIT).map_err(|_| conflict())?;
        Ok(())
    }
}

pub(in crate::compose) fn with_project<T>(
    project: &str,
    signal: &AtomicUsize,
    run: impl FnOnce(&dyn Fn() -> bool) -> T,
) -> Option<T> {
    let root = crate::project::registration::home()?;
    let base = crate::project::registration::directory(&root, true)?;
    base.ensure_child(c"autostart-locks").ok()?;
    let dir = Directory::hold(&root.join("autostart-locks"), false)?;
    let key = name(project)?;
    trusted(dir.path(), signal)?;
    let claim = registry_lock::wait::acquire(&dir, &key, signal, COMMAND_WAIT).ok()?;
    let valid = || {
        base.check().is_some()
            && dir.check().is_some()
            && claim.owns().is_some()
            && interrupted_exit(signal).is_none()
    };
    valid().then(|| run(&valid))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::inputs::read_only_acl as acl;

    #[test]
    fn a_second_lock_timeout_releases_only_the_callers_checkout() {
        use std::{fs, os::unix::fs::DirBuilderExt};
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(crate::process::uuid().unwrap());
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let dir = Directory::hold(&root, true).unwrap();
        let signal = AtomicUsize::new(0);
        let other = registry_lock::try_claim(&dir, c"project.lock").unwrap();
        let acquire = || {
            Claims::wait(
                &dir,
                vec![c"checkout.lock", c"project.lock"],
                &signal,
                Duration::ZERO,
            )
        };
        assert!(matches!(
            acquire(),
            Err(WaitError::Timeout {
                recovery_busy: false
            })
        ));
        assert!(other.owns().is_some());
        assert!(!root.join("checkout.lock").exists());
        drop(other);
        assert!(acquire().is_ok());
        signal.store(2, std::sync::atomic::Ordering::Relaxed);
        assert!(matches!(acquire(), Err(WaitError::Changed)));
        fs::remove_dir(root).unwrap();
    }
    #[test]
    fn darwin_acl_validation_refuses_unknown_or_mutable_grants() {
        assert!(acl(
            "drwx------ 1 user staff 0 .\n 0: group:everyone deny delete\n 1: user:reader allow read,readattr,list\n"
        ));
        assert!(!acl(" 0: group:staff allow read,writeattr"));
        assert!(!acl(" 1: group:staff allow read,unknown"));
        assert!(!acl(" 1: unexpected"));
    }
}
