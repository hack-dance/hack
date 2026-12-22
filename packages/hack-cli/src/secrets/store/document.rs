use super::{Error, Result};
use crate::{inputs, registry_lock::wait, saved::Directory, settings, worktree};
use std::{
    ffi::CString, io, os::unix::fs::MetadataExt, path::Path, sync::atomic::AtomicUsize,
    time::Duration,
};
use zeroize::Zeroizing;
pub(super) type Identity = (u64, u64, i64, i64, u64);

#[derive(PartialEq)]
pub(super) struct Snapshot {
    id: Option<Identity>,
    mode: u32,
    pub bytes: Zeroizing<Vec<u8>>,
}
impl Snapshot {
    pub fn read(path: &Path, limit: usize) -> Option<Self> {
        if inputs::absent(path) {
            return Some(Self {
                id: None,
                mode: 0,
                bytes: Zeroizing::new(vec![]),
            });
        }
        let before = path.symlink_metadata().ok()?;
        // SAFETY: getuid takes no arguments.
        if !before.is_file()
            || before.nlink() != 1
            || before.uid() != unsafe { libc::getuid() }
            || path.canonicalize().ok()? != path
        {
            return None;
        }
        let bytes = Zeroizing::new(settings::read_regular(path, limit).ok()?);
        let id = inputs::identity(&before);
        (inputs::identity(&path.symlink_metadata().ok()?) == id).then_some(Self {
            id: Some(id),
            mode: before.mode() & 0o777,
            bytes,
        })
    }
    pub fn unchanged(&self, path: &Path) -> Option<()> {
        (Self::read(path, self.bytes.len())?.eq(self)).then_some(())
    }
    pub fn text(&self) -> Result<&str> {
        std::str::from_utf8(&self.bytes).map_err(|_| Error::Changed)
    }
    pub fn identity(&self) -> Option<Identity> {
        self.id
    }
    pub fn mode(&self) -> u32 {
        self.mode
    }
}
fn directory(path: &Path) -> Option<Directory> {
    let base = path.ancestors().find(|p| !inputs::absent(p))?;
    let mut active = Directory::hold(base, false)?;
    let mut current = base.to_path_buf();
    for part in path.strip_prefix(base).ok()?.iter() {
        let name = CString::new(part.as_encoded_bytes()).ok()?;
        active.ensure_child(&name).ok()?;
        current.push(part);
        active = Directory::hold(&current, false)?;
    }
    Some(active)
}

pub(super) fn locked<T>(
    path: &Path,
    signal: &AtomicUsize,
    run: impl FnOnce(&Directory, &dyn Fn() -> Option<()>) -> Result<T>,
) -> Result<T> {
    let dir = path.parent().and_then(directory).ok_or(Error::Aliased)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(Error::Aliased)?;
    let lock = CString::new(format!("{name}.lock")).map_err(|_| Error::Aliased)?;
    let guard =
        wait::acquire(&dir, &lock, signal, Duration::from_secs(10)).map_err(|err| match err {
            wait::Error::Timeout { recovery_busy } => Error::Busy(recovery_busy),
            wait::Error::Changed => Error::Changed,
        })?;
    let owns = || {
        dir.check()?;
        guard.owns()
    };
    owns().ok_or(Error::Changed)?;
    run(&dir, &owns)
}

pub(super) fn publish(
    path: &Path,
    dir: &Directory,
    before: &Snapshot,
    bytes: &[u8],
    signal: &AtomicUsize,
    validate: impl Fn() -> Option<()>,
) -> Result<()> {
    let parent = path.parent().ok_or(Error::Changed)?;
    let name = CString::new(path.file_name().ok_or(Error::Changed)?.as_encoded_bytes())
        .map_err(|_| Error::Aliased)?;
    let check = || {
        let stale = || io::Error::from(io::ErrorKind::InvalidData);
        validate().ok_or_else(stale)?;
        before.unchanged(path).ok_or_else(stale)
    };
    let repo = worktree::repository(parent, signal).ok_or(Error::Changed)?;
    let write = if repo.is_some() {
        // A killed writer must not leave any key material available to git add.
        if name.as_c_str() == c".gitignore" {
            return Err(Error::Aliased);
        }
        let prior = if before.id.is_some() {
            Some((
                0o600,
                path.symlink_metadata().map_err(|_| Error::Changed)?.gid(),
            ))
        } else {
            None
        };
        dir.publish_ignored(&name, bytes, prior, check)
    } else {
        dir.publish_secret(&name, bytes, before.id.is_none(), check)
    };
    write.and_then(|_| dir.sync()).map_err(|_| Error::Changed)?;
    let after = Snapshot::read(path, bytes.len()).ok_or(Error::Changed)?;
    if after.mode != 0o600 || after.bytes.as_slice() != bytes {
        return Err(Error::Changed);
    }
    Ok(())
}
