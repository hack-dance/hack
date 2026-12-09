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

/// Linux `<linux/inotify.h>` masks for kernel `/proc/smolvm-fsnotify` injection.
pub const IN_MODIFY: u32 = 0x0000_0002;
pub const IN_ATTRIB: u32 = 0x0000_0004;
pub const IN_CLOSE_WRITE: u32 = 0x0000_0008;
pub const IN_MOVED_TO: u32 = 0x0000_0080;
pub const IN_DELETE: u32 = 0x0000_0200;

/// Combined mask emitted for existing changed/replaced paths so both file-level
/// watchers (`bun --watch`, `IN_MODIFY | IN_CLOSE_WRITE | IN_MOVED_TO`) and
/// directory watchers (`fs.watch`) fire immediately.
const EXISTING_PATH_NOTIFY_MASK: u32 = IN_MODIFY | IN_ATTRIB | IN_CLOSE_WRITE | IN_MOVED_TO;

/// Attempt to inject a VFS fsnotify event directly via `<proc_root>/smolvm-fsnotify`.
///
/// Returns `Ok(true)` if the kernel procfs hook accepted the event, `Ok(false)` if the
/// hook is unavailable (`ENOENT`), or `Err` if opening/writing failed unexpectedly.
pub fn try_inject_kernel_fsnotify(
    proc_root: &Path,
    full_path: &Path,
    mask: u32,
) -> io::Result<bool> {
    use std::{fs::OpenOptions, io::Write};

    let raw = full_path.as_os_str().as_encoded_bytes();
    if raw.is_empty() || raw.contains(&b'\n') || raw.contains(&b'\0') {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }

    let hook = proc_root.join("smolvm-fsnotify");
    let mut file = match OpenOptions::new().write(true).open(&hook) {
        Ok(f) => f,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };

    let write_event = |f: &mut File, m: u32| -> io::Result<()> {
        let mut buf = Vec::with_capacity(16 + raw.len());
        let _ = write!(&mut buf, "{m:x} ");
        buf.extend_from_slice(raw);
        buf.push(b'\n');
        f.write_all(&buf)
    };

    match write_event(&mut file, mask) {
        Ok(()) => Ok(true),
        Err(err)
            if err.raw_os_error() == Some(libc::EINVAL) && mask == EXISTING_PATH_NOTIFY_MASK =>
        {
            // Fall back to the minimal universally accepted `IN_MODIFY | IN_CLOSE_WRITE` mask.
            write_event(&mut file, IN_MODIFY | IN_CLOSE_WRITE)?;
            Ok(true)
        }
        Err(err) => Err(err),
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

        let statx_force_sync = |path: &Path| -> io::Result<libc::statx> {
            let c_path = CString::new(path.as_os_str().as_encoded_bytes())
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
                Ok(stx)
            } else {
                Err(io::Error::last_os_error())
            }
        };

        // Revalidate parent dentry first so host atomic renames replace stale guest dentries
        // before looking up `full_path`.
        if let Some(parent) = full_path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = statx_force_sync(parent);
        }

        let stx = match statx_force_sync(full_path) {
            Ok(stx) => stx,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                // Deliver IN_DELETE via the kernel procfs hook when available so directory
                // watchers observe host deletions immediately.
                let _ = try_inject_kernel_fsnotify(&self.proc_root, full_path, IN_DELETE);
                return Err(err);
            }
            Err(err) if err.raw_os_error() == Some(libc::ENOSYS) => {
                fs::symlink_metadata(full_path)?;
                let _ = try_inject_kernel_fsnotify(
                    &self.proc_root,
                    full_path,
                    EXISTING_PATH_NOTIFY_MASK,
                );
                return Ok(());
            }
            Err(err) => return Err(err),
        };

        let c_path = CString::new(full_path.as_os_str().as_encoded_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;

        // For regular files, drop cached pages unconditionally BEFORE delivering fsnotify
        // so immediate in-place edits are never served stale from FUSE/VirtioFS page cache
        // even if mtime/size collide.
        if (stx.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFREG {
            // SAFETY: `c_path` is a valid NUL-terminated C string.
            let fd = unsafe {
                libc::open(
                    c_path.as_ptr(),
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                )
            };
            if fd >= 0 {
                // SAFETY: `fd` is a valid open file descriptor; `posix_fadvise` is advisory.
                unsafe {
                    let _ = libc::posix_fadvise(fd, 0, 0, libc::POSIX_FADV_DONTNEED);
                    let _ = libc::close(fd);
                }
            }
        }

        // Refresh guest VFS/FUSE metadata via exact-mtime `utimensat` (host stamp deduplication
        // suppresses any FSEvents echo) AND inject direct kernel fsnotify (`/proc/smolvm-fsnotify`)
        // when available so both file-level (`bun --watch`) and directory-level (`fs.watch`)
        // watchers observe in-place edits and atomic renames immediately.
        let times = [
            libc::timespec {
                tv_sec: 0,
                tv_nsec: libc::UTIME_OMIT,
            },
            libc::timespec {
                tv_sec: stx.stx_mtime.tv_sec as _,
                tv_nsec: stx.stx_mtime.tv_nsec as _,
            },
        ];
        // SAFETY: `c_path` is NUL-terminated and `times` points to a 2-element `timespec` array.
        let _ = unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                c_path.as_ptr(),
                times.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        let _ = try_inject_kernel_fsnotify(&self.proc_root, full_path, EXISTING_PATH_NOTIFY_MASK);
        Ok(())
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

    #[test]
    fn kernel_fsnotify_hook_formats_hex_mask_and_handles_absent_hook() {
        let dir = std::env::temp_dir().join(format!("hva-fsnotify-hook-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Missing procfs hook returns Ok(false) cleanly.
        assert!(
            !try_inject_kernel_fsnotify(&dir, Path::new("/workspace/a.ts"), IN_MODIFY).unwrap()
        );

        // Present hook receives "<hex-mask> <path>\n".
        let hook = dir.join("smolvm-fsnotify");
        fs::write(&hook, b"").unwrap();
        assert!(
            try_inject_kernel_fsnotify(
                &dir,
                Path::new("/workspace/web/src/token.ts"),
                EXISTING_PATH_NOTIFY_MASK
            )
            .unwrap()
        );
        assert_eq!(
            fs::read_to_string(&hook).unwrap(),
            format!("{EXISTING_PATH_NOTIFY_MASK:x} /workspace/web/src/token.ts\n")
        );

        // Paths containing newlines or NULs are rejected before writing.
        assert!(
            try_inject_kernel_fsnotify(&dir, Path::new("/workspace/bad\npath"), IN_MODIFY).is_err()
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
