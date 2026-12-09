//! Reading a config file and replacing it atomically.
//!
//! A save writes a temp file in the same folder, syncs it, then renames it
//! over the original, so a reader sees either the old bytes or the new ones,
//! never half of each. The original's permissions carry over. Any failure
//! before the rename removes the temp file and leaves the original intact.

use std::{
    fs::{self, File, OpenOptions, Permissions},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use sha2::{Digest as _, Sha256};

pub type Hash = [u8; 32];

pub fn hash(bytes: &[u8]) -> Hash {
    Sha256::digest(bytes).into()
}

/// What is on disk right now.
#[derive(Clone, Debug)]
pub enum DiskState {
    Present {
        bytes: Vec<u8>,
        hash: Hash,
        permissions: Permissions,
    },
    Missing,
}

impl DiskState {
    pub fn hash(&self) -> Option<Hash> {
        match self {
            Self::Present { hash, .. } => Some(*hash),
            Self::Missing => None,
        }
    }
}

/// The largest config file the app reads. Real configs are kilobytes.
pub const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Why a path is not read: it isn't a plain file the app should open.
#[derive(Debug)]
pub struct Refused(pub &'static str);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Refused {}

fn refused(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, Refused(why))
}

/// The refusal inside an error from [`read`], if that's what it is.
pub fn refusal(error: &io::Error) -> Option<&'static str> {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<Refused>())
        .map(|refused| refused.0)
}

/// Read a config file: never through a symbolic link at the path itself,
/// only a regular file (not a FIFO or device), and at most [`MAX_BYTES`].
pub fn read(path: &Path) -> io::Result<DiskState> {
    use std::io::Read as _;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // No-follow for a planted link; non-blocking so a FIFO can't hang
        // the open.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(DiskState::Missing),
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err(refused("is a symbolic link"));
        }
        Err(error) => return Err(error),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(refused("is not a regular file"));
    }
    if meta.len() > MAX_BYTES {
        return Err(refused("is too large to be a Hack config"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(refused("is too large to be a Hack config"));
    }
    Ok(DiskState::Present {
        hash: hash(&bytes),
        bytes,
        permissions: meta.permissions(),
    })
}

/// The steps of a save, so tests can fail or race any one of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveStep {
    CreateTemp,
    Write,
    Sync,
    Rename,
    /// After the rename, before the app re-reads the file to verify it.
    AfterRename,
}

/// Fault injection for saves. Production uses [`NoFaults`].
pub trait Faults {
    fn at(&self, _step: SaveStep, _target: &Path) -> io::Result<()> {
        Ok(())
    }
}

pub struct NoFaults;

impl Faults for NoFaults {}

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn temp_path(target: &Path) -> io::Result<PathBuf> {
    let dir = target
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no parent folder"))?;
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    Ok(dir.join(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )))
}

/// Replace `target` with `bytes`: temp file, fsync, rename. `permissions`
/// are the original file's, or `None` for a new file.
pub fn write_atomic(
    target: &Path,
    bytes: &[u8],
    permissions: Option<Permissions>,
    faults: &dyn Faults,
) -> io::Result<()> {
    let temp = temp_path(target)?;
    faults.at(SaveStep::CreateTemp, target)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        // Private until the original's mode is applied, before any bytes.
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(&temp)?;
    let result = write_and_rename(file, &temp, target, bytes, permissions, faults);
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result?;
    if let Some(dir) = target.parent() {
        // Make the rename itself durable where the platform allows it.
        let _ = File::open(dir).and_then(|dir| dir.sync_all());
    }
    faults.at(SaveStep::AfterRename, target)
}

fn write_and_rename(
    mut file: File,
    temp: &Path,
    target: &Path,
    bytes: &[u8],
    permissions: Option<Permissions>,
    faults: &dyn Faults,
) -> io::Result<()> {
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)?;
    }
    faults.at(SaveStep::Write, target)?;
    file.write_all(bytes)?;
    faults.at(SaveStep::Sync, target)?;
    file.sync_all()?;
    drop(file);
    faults.at(SaveStep::Rename, target)?;
    fs::rename(temp, target)
}

/// Why the app must not write the config at `path`, matching the CLI's
/// checkout trust rule for config entries: the file and its folder must be
/// a plain file and a plain folder (not symbolic links), owned by this user
/// and not writable by group or others. Links higher up the path (such as
/// macOS `/var`) are fine. `None` means the app may save.
pub fn untrusted(path: &Path) -> Option<String> {
    let dir = path.parent()?;
    for (entry, missing_ok) in [(dir, false), (path, true)] {
        match fs::symlink_metadata(entry) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Some(format!("{} is a symbolic link", entry.display()));
                }
                if let Some(why) = not_private(&meta) {
                    return Some(format!("{} {why}", entry.display()));
                }
            }
            Err(error) if missing_ok && error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Some(format!("{} could not be read", entry.display())),
        }
    }
    None
}

#[cfg(unix)]
fn not_private(meta: &fs::Metadata) -> Option<&'static str> {
    use std::os::unix::fs::MetadataExt as _;
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    (meta.uid() != uid || meta.mode() & 0o022 != 0)
        .then_some("is not yours alone (owner or write permissions)")
}

#[cfg(not(unix))]
fn not_private(_meta: &fs::Metadata) -> Option<&'static str> {
    None
}

/// Whether the app may save `target`: the file (when it exists) and its
/// folder must be writable, because the save renames a new file into place.
pub fn writable(target: &Path) -> bool {
    let dir_ok = target.parent().is_some_and(access_writable);
    dir_ok && (!target.exists() || access_writable(target))
}

#[cfg(unix)]
fn access_writable(path: &Path) -> bool {
    use std::{ffi::CString, os::unix::ffi::OsStrExt as _};
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a valid NUL-terminated string for the call.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(not(unix))]
fn access_writable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| !metadata.permissions().readonly())
}
