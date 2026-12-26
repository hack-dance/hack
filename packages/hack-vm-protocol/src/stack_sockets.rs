//! Host addresses of a Direct VM stack. Persistent state and the stack lock
//! always live in the selected home. Only Unix endpoints and their sibling
//! lock files can use the short directory.
use std::{
    fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

/// Portable pathname limit, excluding the terminating NUL (macOS sun_path).
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 103;

/// Derive addresses from the stack directory itself, never a path in a saved
/// record or the caller's TMPDIR. The control socket has the longest name
/// (forward ports are in 6000..=65535). Missing endpoints are normal during
/// admission and recovery. An existing private directory must pass every
/// ownership check before this returns a path.
pub fn directory(state: &Path) -> io::Result<PathBuf> {
    resolve(state, false)
}

/// Reserve the address directory while holding the exclusive stack lock.
pub fn prepare(state: &Path) -> io::Result<PathBuf> {
    resolve(state, true)
}

fn resolve(state: &Path, create: bool) -> io::Result<PathBuf> {
    if state.join("control.sock").as_os_str().len() <= MAX_UNIX_SOCKET_PATH_BYTES {
        return Ok(state.to_owned());
    }

    // SAFETY: geteuid takes no arguments.
    let uid = unsafe { libc::geteuid() };
    let meta = state.symlink_metadata()?;
    if !private(&meta, uid) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let tmp = if cfg!(target_os = "macos") {
        Path::new("/private/tmp")
    } else {
        Path::new("/tmp")
    };
    let parent = tmp.symlink_metadata()?;
    if !parent.is_dir() || parent.uid() != 0 || parent.mode() & 0o1000 == 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let dir = tmp.join(format!("hkv-{uid}-{:x}-{:x}", meta.dev(), meta.ino()));
    if create {
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    // Never follow a link, repair permissions or remove an unexpected entry.
    match dir.symlink_metadata() {
        Ok(m) if private(&m, uid) => {}
        Ok(_) => return Err(io::ErrorKind::PermissionDenied.into()),
        Err(e) if !create && e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(dir)
}

fn private(meta: &fs::Metadata, uid: u32) -> bool {
    meta.is_dir() && meta.uid() == uid && meta.mode() & 0o777 == 0o700
}
