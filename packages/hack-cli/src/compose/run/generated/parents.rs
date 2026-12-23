//! Keep a descriptor for every existing directory from the selected
//! root to the publication target. Only create missing children after
//! taking ownership of the request, one component at a time.
use crate::{inputs, saved::Directory};
use std::{
    ffi::CString,
    io,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

pub(super) struct Parents {
    held: Vec<Directory>,
    missing: Vec<PathBuf>,
}

impl Parents {
    pub(super) fn prepare(root: &Path, dir: &Path) -> Option<Self> {
        let mut held = vec![Directory::hold(root, false)?];
        let mut missing = Vec::new();
        let mut path = root.to_owned();
        for part in dir.strip_prefix(root).ok()?.components() {
            let Component::Normal(name) = part else {
                return None;
            };
            path.push(name);
            if !missing.is_empty() || inputs::absent(&path) {
                missing.push(path.clone());
            } else {
                held.push(Directory::hold(&path, false)?);
            }
        }
        let plan = Self { held, missing };
        plan.check()?;
        Some(plan)
    }

    pub(super) fn check(&self) -> Option<()> {
        for directory in &self.held {
            directory.check()?;
        }
        self.missing
            .first()
            .is_none_or(|p| inputs::absent(p))
            .then_some(())
    }

    /// Multiple files may share a previously missing parent. Accept the
    /// new directory only after verifying it and all the original parents.
    pub(super) fn ensure(&mut self) -> io::Result<()> {
        let changed = || io::ErrorKind::InvalidData;
        for path in std::mem::take(&mut self.missing) {
            self.check().ok_or_else(changed)?;
            let name = CString::new(path.file_name().ok_or_else(changed)?.as_bytes())?;
            self.held.last().ok_or_else(changed)?.ensure_child(&name)?;
            self.held
                .push(Directory::hold(&path, false).ok_or_else(changed)?);
        }
        self.check().ok_or_else(changed)?;
        Ok(())
    }

    pub(super) fn destination(&self) -> Option<&Directory> {
        if !self.missing.is_empty() {
            return None;
        }
        self.held.last()
    }
}
