//! File identity and content checks shared by staging, publication,
//! rollback and post-install verification.
use super::{Error, Result, archive, check};
use crate::saved::Directory;
use std::{
    ffi::{CStr, CString},
    fs::{self, File, Metadata, OpenOptions, Permissions},
    io::{self, Seek},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::atomic::AtomicUsize,
};

pub(super) const CHANGED: &str = "Installation identity changed; refusing to replace or remove it.";
const SPECIAL: &str = "Refused non-regular installation target; installation unchanged.";

pub(super) fn part(path: &Path) -> Result<CString> {
    let name = path.file_name().ok_or(CHANGED)?;
    CString::new(name.as_encoded_bytes()).map_err(|_| CHANGED.into())
}

pub(super) fn parent(path: &Path) -> Result<Directory> {
    let base = path.parent().ok_or(CHANGED)?.canonicalize()?;
    Directory::hold(&base, false).ok_or_else(|| CHANGED.into())
}

pub(super) fn present(path: &Path) -> Result<Option<Metadata>> {
    match path.symlink_metadata() {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// ctime changes during an exchange. Verify identity, content and mode
/// independently so the previous inode can be moved back on failure.
#[derive(Eq, PartialEq, Clone, Debug)]
pub(in crate::update) struct Stamp {
    dev: u64,
    ino: u64,
    size: u64,
    mode: u32,
    dir: bool,
    uid: u32,
    mtime: i64,
    nanos: i64,
}
impl Stamp {
    pub fn of(m: &Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            size: m.len(),
            mode: m.mode(),
            dir: m.is_dir(),
            uid: m.uid(),
            mtime: m.mtime(),
            nanos: m.mtime_nsec(),
        }
    }
    pub fn file(path: &Path) -> Result<Self> {
        let m = path.symlink_metadata()?;
        if !m.is_file() {
            return Err(SPECIAL.into());
        }
        Ok(Self::of(&m))
    }
    pub fn mode(&self) -> u32 {
        self.mode & 0o777
    }
    pub fn same_directory(&self, m: &Metadata) -> bool {
        self.dir && m.is_dir() && self.dev == m.dev() && self.ino == m.ino() && self.uid == m.uid()
    }
    pub fn directory(&self) -> bool {
        self.dir
    }
    pub fn verify(&self, path: &Path) -> Result<()> {
        if self != &Self::of(&path.symlink_metadata()?) {
            return Err(CHANGED.into());
        }
        Ok(())
    }
    pub fn open(&self, path: &Path) -> Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)?;
        let info = file.metadata()?;
        if !info.is_file() || self != &Self::of(&info) {
            return Err(CHANGED.into());
        }
        Ok(file)
    }
}

#[derive(Debug, Clone)]
pub(in crate::update) struct Verified {
    pub stamp: Stamp,
    pub digest: String,
}
impl Verified {
    pub fn verify(&self, path: &Path, signal: &AtomicUsize) -> Result<()> {
        let mut file = self.stamp.open(path)?;
        if archive::copy(&mut file, &mut io::sink(), signal)? != self.digest {
            return Err(CHANGED.into());
        }
        self.stamp.verify(path)
    }
}

pub(super) fn put(
    dir: &Directory,
    name: &CStr,
    from: &mut File,
    mode: u32,
    signal: &AtomicUsize,
) -> Result<Verified> {
    dir.check().ok_or(CHANGED)?;
    from.rewind()?;
    let mut file = dir.file(name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
    let digest = archive::copy(from, &mut file, signal)?;
    file.set_permissions(Permissions::from_mode(mode))?;
    file.sync_all()?;
    check(signal)?;
    let m = file.metadata()?;
    if !dir.names(name, &m) {
        return Err(CHANGED.into());
    }
    Ok(Verified {
        stamp: Stamp::of(&m),
        digest,
    })
}

pub(super) fn scratch(parent: &Directory, prefix: &str) -> Result<Directory> {
    for _ in 0..10 {
        let nonce = crate::process::uuid()?;
        let name = format!("{prefix}{}", &nonce[..6]);
        let part = CString::new(name.as_bytes()).map_err(|_| Error::from(CHANGED))?;
        match parent.create_child(&part) {
            Ok(()) => {
                return Directory::hold(&parent.path().join(name), true)
                    .ok_or_else(|| CHANGED.into());
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) if prefix == super::retention::BACKUP => return Err(access(parent.path(), e)),
            Err(e) => return Err(e.into()),
        }
    }
    Err("Could not reserve a unique update stage.".into())
}

pub(super) fn access(path: &Path, e: io::Error) -> Error {
    if matches!(
        e.raw_os_error(),
        Some(libc::EACCES | libc::EPERM | libc::EROFS)
    ) {
        let code = match e.raw_os_error() {
            Some(libc::EACCES) => "EACCES",
            Some(libc::EPERM) => "EPERM",
            _ => "EROFS",
        };
        return format!("Cannot create the update backup under {} ({code}). The updater needs write access to the parent of the assets directory. Check the location and permissions before retrying.",super::super::visible(path)).into();
    }
    e.into()
}

pub(super) fn create_parent(assets: &Path) -> Result<Directory> {
    let root = assets.parent().ok_or(CHANGED)?;
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)
        .map_err(|e| access(root, e))?;
    parent(assets)
}
