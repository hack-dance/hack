//! Exclusive publication for HTTPS configuration, endpoints and release
//! receipts. Never follow a replaced directory or remove a competing file.
use super::{Directory, Record};
use crate::process::uuid;
use serde::Serialize;
use std::{
    ffi::CString,
    io::{self, Write},
    os::fd::AsRawFd,
    path::Path,
};

fn component(s: &str) -> Option<CString> {
    if s.is_empty() || matches!(s, "." | "..") || s.contains('/') {
        return None;
    }
    CString::new(s).ok()
}

impl Directory {
    pub(crate) fn sync(&self) -> io::Result<()> {
        self.check().ok_or(io::ErrorKind::InvalidData)?;
        self.file.sync_all()
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
    pub(crate) fn private_child(&self, name: &str) -> Option<Self> {
        let part = component(name)?;
        self.ensure_child(&part).ok()?;
        let held = Self::hold(&self.path.join(name), true)?;
        self.check()?;
        Some(held)
    }
    /// Only AlreadyExists is contention. Never adopt a failed new directory.
    pub(crate) fn container_directory(mut self) -> Option<Self> {
        use std::os::unix::fs::PermissionsExt;
        self.check()?;
        if !self.private {
            return None;
        }
        self.file
            .set_permissions(std::fs::Permissions::from_mode(0o755))
            .ok()?;
        self.private = false;
        self.sync().ok()?;
        Some(self)
    }

    pub(crate) fn claim_child(&self, name: &str) -> Option<Option<Self>> {
        let part = component(name)?;
        self.check()?;
        if unsafe { libc::mkdirat(self.as_raw_fd(), part.as_ptr(), 0o700) } != 0 {
            return (io::Error::last_os_error().kind() == io::ErrorKind::AlreadyExists)
                .then_some(None);
        }
        let held = Self::hold(&self.path.join(name), true)?;
        self.check()?;
        self.file.sync_all().ok()?;
        Some(Some(held))
    }
    pub(crate) fn retire_child(&self, child: &Self) -> Option<()> {
        self.check()?;
        child.check()?;
        let part = component(child.path.file_name()?.to_str()?)?;
        if !child.private
            || child.path.parent()? != self.path
            || !self.names(&part, &child.file.metadata().ok()?)
        {
            return None;
        }
        if unsafe { libc::unlinkat(self.as_raw_fd(), part.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
            return None;
        }
        self.file.sync_all().ok()?;
        self.check()?;
        // Another frontend can claim the free name at once. The held descriptor
        // keeps this inode from being reused, so only the old entry is a failure.
        (!self.names(&part, &child.file.metadata().ok()?)).then_some(())
    }
    pub(crate) fn publish_json(
        &self,
        name: &str,
        value: &impl Serialize,
        limit: usize,
    ) -> Option<Record> {
        let mut bytes = serde_json::to_vec(value).ok()?;
        bytes.push(b'\n');
        self.publish_bytes(name, &bytes, limit, &format!("{}.pending", uuid().ok()?))
    }

    pub(crate) fn publish_bytes(
        &self,
        name: &str,
        bytes: &[u8],
        limit: usize,
        temporary: &str,
    ) -> Option<Record> {
        let target = component(name)?;
        let stage = component(temporary)?;
        if !self.private || bytes.is_empty() || bytes.len() > limit || target == stage {
            return None;
        }
        self.check()?;
        let mut file = self
            .file(&stage, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)
            .ok()?;
        let publish = (|| {
            file.write_all(bytes)?;
            file.sync_all()?;
            self.publish_exclusive(&stage, &target, &file)
        })();
        let metadata = file.metadata().ok()?;
        if self.names(&stage, &metadata) {
            self.unlink(&stage);
        }
        publish.ok()?;
        self.file.sync_all().ok()?;
        self.check()?;
        let record = Record::read(&self.path.join(name), limit)?;
        (record.contents() == bytes && self.names(&target, &metadata)).then_some(record)
    }
}
