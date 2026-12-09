//! Targeted guest dentry revalidation for host filesystem change events (`CAP_FS_NOTIFY`).
//!
//! Resolves a virtiofs `mount_tag` to its guest mount root and forces dentry/attribute
//! revalidation (`statx(AT_STATX_FORCE_SYNC | AT_SYMLINK_NOFOLLOW)` on Linux, falling back to
//! `lstat`) without ever allowing `..` path traversal outside the mount root.
use crate::bootstrap::find_virtiofs_mount;
use hack_vm_protocol::Response;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Mutex,
};

const MAX_MOUNTS_FILE_BYTES: u64 = 64 * 1024;

/// Operating-system boundary for `CAP_FS_NOTIFY` mount resolution and dentry revalidation.
pub trait FsNotifyOps: Send + Sync {
    /// Resolve a virtiofs `mount_tag` to its guest mountpoint (e.g. from `/proc/mounts`).
    fn resolve_mount_root(&self, mount_tag: &str) -> Option<PathBuf>;

    /// Force kernel dentry/attribute revalidation for `full_path`.
    ///
    /// Returning `Ok(())` or `Err(NotFound)` both count as a successful invalidation because
    /// observing `ENOENT` drops stale positive dentries on virtiofs/FUSE.
    fn revalidate_path(&self, full_path: &Path) -> io::Result<()>;
}

/// Returns true if `path` is a safe relative path confined beneath a mount root.
pub fn is_safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\0')
        && path.split('/').all(|seg| seg != "..")
}

/// Handle `Request::InvalidatePaths`.
pub fn invalidate_paths(
    ops: &dyn FsNotifyOps,
    mounts: &Mutex<HashMap<String, PathBuf>>,
    mount_tag: &str,
    paths: &[String],
) -> Response {
    if mount_tag.is_empty() || paths.iter().any(|p| !is_safe_relative_path(p)) {
        return Response::Invalid {};
    }
    let root = mounts
        .lock()
        .ok()
        .and_then(|table| table.get(mount_tag).cloned())
        .or_else(|| ops.resolve_mount_root(mount_tag));
    let Some(root) = root else {
        return Response::Unknown {};
    };

    let mut count = 0u32;
    for rel in paths {
        let full = if rel == "." {
            root.clone()
        } else {
            root.join(rel)
        };
        match ops.revalidate_path(&full) {
            Ok(()) => {
                count = count.saturating_add(1);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                // Also revalidate parent directory within `root` so negative/deleted entries refresh.
                if let Some(parent) = full.parent()
                    && parent.starts_with(&root)
                {
                    let _ = ops.revalidate_path(parent);
                }
                count = count.saturating_add(1);
            }
            Err(_) => {}
        }
    }
    Response::Invalidated { count }
}

/// Production OS implementation of [`FsNotifyOps`] backed by `/proc/mounts` and `statx`/`lstat`.
#[derive(Debug)]
pub struct OsFsNotify {
    proc_root: PathBuf,
}

impl Default for OsFsNotify {
    fn default() -> Self {
        Self::new(PathBuf::from("/proc"))
    }
}

impl OsFsNotify {
    /// Construct an [`OsFsNotify`] reading `<proc_root>/mounts`.
    pub fn new(proc_root: PathBuf) -> Self {
        Self { proc_root }
    }
}

impl FsNotifyOps for OsFsNotify {
    fn resolve_mount_root(&self, mount_tag: &str) -> Option<PathBuf> {
        let file = File::open(self.proc_root.join("mounts")).ok()?;
        let mut content = String::new();
        file.take(MAX_MOUNTS_FILE_BYTES)
            .read_to_string(&mut content)
            .ok()?;
        find_virtiofs_mount(&content, mount_tag)
    }

    #[cfg(target_os = "linux")]
    fn revalidate_path(&self, full_path: &Path) -> io::Result<()> {
        use std::ffi::CString;

        let c_path = CString::new(full_path.as_os_str().as_encoded_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: `libc::statx` is a C POD struct valid when zero-initialized.
        let mut stx: libc::statx = unsafe { std::mem::zeroed() };
        // SAFETY: `c_path` is a valid NUL-terminated C string and `stx` is writable for `statx`.
        let rc = unsafe {
            libc::statx(
                libc::AT_FDCWD,
                c_path.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW | libc::AT_STATX_FORCE_SYNC,
                libc::STATX_BASIC_STATS,
                &mut stx,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOSYS) {
            fs::symlink_metadata(full_path).map(|_| ())
        } else {
            Err(err)
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn revalidate_path(&self, full_path: &Path) -> io::Result<()> {
        fs::symlink_metadata(full_path).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_relative_paths_and_revalidates_existing_and_deleted_files() {
        assert!(is_safe_relative_path("src/main.rs"));
        assert!(is_safe_relative_path("."));
        assert!(is_safe_relative_path("dir/a..b/file"));
        assert!(!is_safe_relative_path(""));
        assert!(!is_safe_relative_path("/etc/passwd"));
        assert!(!is_safe_relative_path(".."));
        assert!(!is_safe_relative_path("../secret"));
        assert!(!is_safe_relative_path("a/../b"));
        assert!(!is_safe_relative_path("a/b/.."));
        assert!(!is_safe_relative_path("a\0b"));

        let dir = std::env::temp_dir().join(format!("hva-fsnotify-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("workspace");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/main.rs"), b"fn main() {}").unwrap();

        let proc_root = dir.join("proc");
        fs::create_dir_all(&proc_root).unwrap();
        fs::write(
            proc_root.join("mounts"),
            format!("ws0 {} virtiofs rw 0 0\n", root.display()),
        )
        .unwrap();

        let ops = OsFsNotify::new(proc_root);
        let mounts = Mutex::new(HashMap::new());

        // Existing + deleted file both count as invalidated.
        assert_eq!(
            invalidate_paths(
                &ops,
                &mounts,
                "ws0",
                &["src/main.rs".into(), "src/deleted.rs".into(), ".".into(),]
            ),
            Response::Invalidated { count: 3 }
        );
        // Unknown mount tag -> Unknown.
        assert_eq!(
            invalidate_paths(&ops, &mounts, "nope", &["a".into()]),
            Response::Unknown {}
        );
        // Traversal rejected -> Invalid.
        assert_eq!(
            invalidate_paths(&ops, &mounts, "ws0", &["../escape".into()]),
            Response::Invalid {}
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
