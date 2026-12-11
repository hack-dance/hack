//! Targeted guest dentry revalidation for host filesystem change events (`CAP_FS_NOTIFY`).
//!
//! Resolves a virtiofs `mount_tag` to its guest mount root and forces dentry/attribute
//! revalidation (`statx(AT_STATX_FORCE_SYNC | AT_SYMLINK_NOFOLLOW)` on Linux, falling back to
//! `lstat`) without ever allowing `..` path traversal outside the mount root.
//!
//! # Performance & Freshness Invariants
//!
//! - `/proc/smolvm-fsnotify` is opened lazily once and kept open across batches to avoid
//!   per-path open/close overhead.
//! - Parent directory `statx(AT_STATX_FORCE_SYNC)` is deduplicated per unique parent across
//!   each `InvalidatePaths` batch.
//! - Kernel `/proc/smolvm-fsnotify` injection runs **first**; when it succeeds, `utimensat`
//!   is skipped completely so the guest never writes a synchronous FUSE `SETATTR` back to
//!   macOS APFS (which would emit a second FSEvent echo storm and clobber `mtime` backwards
//!   during active guest writes). `utimensat` is used only as a fallback when
//!   `/proc/smolvm-fsnotify` is absent or returns an error.
//! - `posix_fadvise(POSIX_FADV_DONTNEED)` runs only for regular files within
//!   [`MAX_PAGE_CACHE_EVICT_BYTES`] (16 MiB) whose host-synced `statx(AT_STATX_FORCE_SYNC)`
//!   metadata differs from the guest's pre-sync `statx(AT_STATX_DONT_SYNC)` cached inode stamp
//!   (or when the pre-sync probe was unavailable). This preserves hot-reload freshness for
//!   host-originated edits while avoiding page-cache thrashing on guest-originated writes
//!   echoed back through macOS FSEvents (e.g. `cargo build` under `target/` or SQLite writes)
//!   and on large files (> 16 MiB).
use crate::bootstrap::find_virtiofs_mount;
use hack_vm_protocol::Response;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

const MAX_MOUNTS_FILE_BYTES: u64 = 64 * 1024;

/// Operating-system boundary for `CAP_FS_NOTIFY` mount resolution and dentry revalidation.
pub trait FsNotifyOps: Send + Sync {
    /// Resolve a virtiofs `mount_tag` to its guest mountpoint (e.g. from `/proc/mounts`).
    fn resolve_mount_root(&self, mount_tag: &str) -> Option<PathBuf>;

    /// Force kernel dentry/attribute revalidation for a parent directory once per batch.
    ///
    /// Default implementation is a no-op so mock implementations that only implement
    /// [`Self::revalidate_path`] remain compatible.
    fn revalidate_parent(&self, _parent: &Path) -> io::Result<()> {
        Ok(())
    }

    /// Force kernel dentry/attribute revalidation for `full_path`.
    ///
    /// Returning `Ok(())` or `Err(NotFound)` both count as a successful invalidation because
    /// observing `ENOENT` drops stale positive dentries on virtiofs/FUSE.
    fn revalidate_path(&self, full_path: &Path) -> io::Result<()>;

    /// Revalidate `full_path` as part of a batch whose unique parent directories have
    /// already been revalidated via [`Self::revalidate_parent`].
    ///
    /// Default implementation delegates to [`Self::revalidate_path`].
    fn revalidate_path_in_batch(&self, full_path: &Path) -> io::Result<()> {
        self.revalidate_path(full_path)
    }
}

/// Returns true if `path` is a safe relative path confined beneath a mount root.
pub fn is_safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\0')
        && path.split('/').all(|seg| seg != "..")
}

/// Maximum regular-file size (16 MiB) eligible for explicit `posix_fadvise(POSIX_FADV_DONTNEED)`
/// after `statx(AT_STATX_FORCE_SYNC)`. Covers normal hot-reloaded source files while protecting
/// large SQLite databases and binary build outputs from full-file page-cache eviction.
#[cfg(any(target_os = "linux", test))]
pub(crate) const MAX_PAGE_CACHE_EVICT_BYTES: u64 = 16 * 1024 * 1024;

/// Comparable inode metadata snapshot used to distinguish host-originated edits from
/// guest-originated write echoes.
///
/// When a guest process writes a file through VirtioFS (e.g. a build under `target/` or a
/// SQLite database), the guest kernel's own FUSE write path updates the cached inode's
/// `(ino, size, mtime, ctime)` synchronously before the host FSEvent echoes `InvalidatePaths`
/// back into the guest. Reading `statx(AT_STATX_DONT_SYNC)` before `statx(AT_STATX_FORCE_SYNC)`
/// then sees an identical stamp, whereas an out-of-band host edit updates the host file so the
/// synced stamp differs from the cached one.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CachedInodeStamp {
    pub ino: u64,
    pub size: u64,
    pub mtime_sec: i64,
    pub mtime_nsec: u32,
    pub ctime_sec: i64,
    pub ctime_nsec: u32,
}

#[cfg(target_os = "linux")]
impl CachedInodeStamp {
    const fn from_statx(stx: &libc::statx) -> Self {
        Self {
            ino: stx.stx_ino,
            size: stx.stx_size,
            mtime_sec: stx.stx_mtime.tv_sec,
            mtime_nsec: stx.stx_mtime.tv_nsec,
            ctime_sec: stx.stx_ctime.tv_sec,
            ctime_nsec: stx.stx_ctime.tv_nsec,
        }
    }
}

/// Returns true when explicit `posix_fadvise(POSIX_FADV_DONTNEED)` should run for a path.
///
/// Evicts clean cached pages only for regular files up to [`MAX_PAGE_CACHE_EVICT_BYTES`] whose
/// synced host metadata differs from the pre-sync cached guest metadata, skipping both
/// guest-originated write echoes (where the guest already holds the latest pages hot in cache)
/// and oversized files.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn should_evict_page_cache(
    is_regular: bool,
    file_size: u64,
    cached_before_sync: Option<CachedInodeStamp>,
    synced: CachedInodeStamp,
) -> bool {
    if !is_regular || file_size > MAX_PAGE_CACHE_EVICT_BYTES {
        return false;
    }
    cached_before_sync != Some(synced)
}

/// Returns true when `utimensat` fallback is needed because `/proc/smolvm-fsnotify` was
/// absent (`Ok(false)`) or returned an error (`Err(_)`).
#[cfg(any(target_os = "linux", test))]
pub(crate) const fn should_fallback_to_utimensat(kernel_notify_result: &io::Result<bool>) -> bool {
    !matches!(kernel_notify_result, Ok(true))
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
    let cached_root = mounts
        .lock()
        .ok()
        .and_then(|table| table.get(mount_tag).cloned());
    let root = match cached_root {
        Some(root) => root,
        None => {
            let Some(resolved) = ops.resolve_mount_root(mount_tag) else {
                return Response::Unknown {};
            };
            // Cache fallback mount root resolution so subsequent batches avoid re-reading `/proc/mounts`.
            if let Ok(mut table) = mounts.lock() {
                table.insert(mount_tag.to_owned(), resolved.clone());
            }
            resolved
        }
    };

    // Deduplicate parent directory revalidation across the entire batch so host atomic
    // renames refresh stale guest dentries without running `statx(parent)` N times for N
    // files in the same directory.
    let mut full_paths = Vec::with_capacity(paths.len());
    let mut unique_parents = HashSet::new();
    for rel in paths {
        let full = if rel == "." {
            root.clone()
        } else {
            root.join(rel)
        };
        if rel != "."
            && let Some(parent) = full.parent()
            && parent.starts_with(&root)
            && !parent.as_os_str().is_empty()
            && unique_parents.insert(parent.to_path_buf())
        {
            let _ = ops.revalidate_parent(parent);
        }
        full_paths.push(full);
    }

    let mut count = 0u32;
    for full in &full_paths {
        match ops.revalidate_path_in_batch(full) {
            Ok(()) => {
                count = count.saturating_add(1);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                // Parent was already revalidated above when inside `root`; ensure any
                // standalone/edge parent within `root` that wasn't tracked still refreshes.
                if let Some(parent) = full.parent()
                    && parent.starts_with(&root)
                    && unique_parents.insert(parent.to_path_buf())
                {
                    let _ = ops.revalidate_parent(parent);
                }
                count = count.saturating_add(1);
            }
            Err(_) => {}
        }
    }
    Response::Invalidated { count }
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug)]
enum KernelFsNotifyHook {
    /// `<proc_root>/smolvm-fsnotify` has not been probed yet.
    Unopened,
    /// Persistent write handle to `<proc_root>/smolvm-fsnotify`.
    Open(File),
    /// `<proc_root>/smolvm-fsnotify` returned `ENOENT`; skip re-probing every path.
    Absent,
}

/// Production OS implementation of [`FsNotifyOps`] backed by `/proc/mounts`,
/// persistent `/proc/smolvm-fsnotify`, and `statx`/`lstat`.
#[derive(Debug)]
pub struct OsFsNotify {
    proc_root: PathBuf,
    #[cfg(any(target_os = "linux", test))]
    kernel_hook: Mutex<KernelFsNotifyHook>,
}

impl Default for OsFsNotify {
    fn default() -> Self {
        Self::new(PathBuf::from("/proc"))
    }
}

impl OsFsNotify {
    /// Construct an [`OsFsNotify`] reading `<proc_root>/mounts` and lazily caching
    /// `<proc_root>/smolvm-fsnotify`.
    pub fn new(proc_root: PathBuf) -> Self {
        Self {
            proc_root,
            #[cfg(any(target_os = "linux", test))]
            kernel_hook: Mutex::new(KernelFsNotifyHook::Unopened),
        }
    }

    /// Inject a VFS fsnotify event using the lazily opened, persistently cached
    /// `<proc_root>/smolvm-fsnotify` handle.
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn inject_kernel_fsnotify(&self, full_path: &Path, mask: u32) -> io::Result<bool> {
        let raw = validate_fsnotify_path_bytes(full_path)?;
        let mut guard = self
            .kernel_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(*guard, KernelFsNotifyHook::Absent) {
            return Ok(false);
        }
        if matches!(*guard, KernelFsNotifyHook::Unopened) {
            let hook = self.proc_root.join("smolvm-fsnotify");
            match OpenOptions::new().write(true).open(&hook) {
                Ok(file) => {
                    *guard = KernelFsNotifyHook::Open(file);
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    *guard = KernelFsNotifyHook::Absent;
                    return Ok(false);
                }
                Err(err) => return Err(err),
            }
        }
        let KernelFsNotifyHook::Open(ref mut file) = *guard else {
            return Ok(false);
        };
        match write_kernel_fsnotify_with_fallback(file, raw, mask) {
            Ok(()) => Ok(true),
            Err(err) => {
                // If the descriptor itself became invalid, drop it so the next call can reopen;
                // path-level errors such as ENOENT/EINVAL leave the procfs handle valid.
                if err.raw_os_error() == Some(libc::EBADF) {
                    *guard = KernelFsNotifyHook::Unopened;
                }
                Err(err)
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn statx_with_flags(path: &Path, sync_flag: libc::c_int) -> io::Result<libc::statx> {
        use std::ffi::CString;

        let c_path = CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: `libc::statx` is a C POD struct valid when zero-initialized.
        let mut stx: libc::statx = unsafe { std::mem::zeroed() };
        // SAFETY: `c_path` is a valid NUL-terminated C string and `stx` is writable for `statx`.
        let rc = unsafe {
            libc::statx(
                libc::AT_FDCWD,
                c_path.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW | sync_flag,
                libc::STATX_BASIC_STATS,
                &mut stx,
            )
        };
        if rc == 0 {
            Ok(stx)
        } else {
            Err(io::Error::last_os_error())
        }
    }

    #[cfg(target_os = "linux")]
    fn statx_force_sync(path: &Path) -> io::Result<libc::statx> {
        Self::statx_with_flags(path, libc::AT_STATX_FORCE_SYNC)
    }

    #[cfg(target_os = "linux")]
    fn statx_cached_stamp(path: &Path) -> Option<CachedInodeStamp> {
        Self::statx_with_flags(path, libc::AT_STATX_DONT_SYNC)
            .ok()
            .map(|stx| CachedInodeStamp::from_statx(&stx))
    }

    #[cfg(target_os = "linux")]
    fn revalidate_path_inner(&self, full_path: &Path, revalidate_parent: bool) -> io::Result<()> {
        use std::ffi::CString;

        if revalidate_parent
            && let Some(parent) = full_path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = Self::statx_force_sync(parent);
        }

        let cached_before_sync = Self::statx_cached_stamp(full_path);
        let stx = match Self::statx_force_sync(full_path) {
            Ok(stx) => stx,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                // Deliver IN_DELETE via the persistent kernel procfs hook when available so
                // directory watchers observe host deletions immediately.
                let _ = self.inject_kernel_fsnotify(full_path, IN_DELETE);
                return Err(err);
            }
            Err(err) if err.raw_os_error() == Some(libc::ENOSYS) => {
                fs::symlink_metadata(full_path)?;
                let _ = self.inject_kernel_fsnotify(full_path, EXISTING_PATH_NOTIFY_MASK);
                return Ok(());
            }
            Err(err) => return Err(err),
        };

        let is_regular = (stx.stx_mode as libc::mode_t & libc::S_IFMT) == libc::S_IFREG;
        let synced_stamp = CachedInodeStamp::from_statx(&stx);
        let c_path = if should_evict_page_cache(
            is_regular,
            stx.stx_size,
            cached_before_sync,
            synced_stamp,
        ) {
            let c_path = CString::new(full_path.as_os_str().as_encoded_bytes())
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            // Drop clean cached pages BEFORE injecting fsnotify so host-side edits are never
            // served stale from the VirtioFS/FUSE page cache, while skipping guest-originated
            // write echoes and >16 MiB files.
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
            Some(c_path)
        } else {
            None
        };

        // Inject kernel fsnotify FIRST via `/proc/smolvm-fsnotify`. When the procfs hook
        // succeeds, skip `utimensat` completely so we never emit a FUSE `SETATTR` write back
        // to macOS APFS (preventing APFS FSEvent echo storms and backwards mtime clobbering).
        let notify_res = self.inject_kernel_fsnotify(full_path, EXISTING_PATH_NOTIFY_MASK);
        if should_fallback_to_utimensat(&notify_res) {
            let c_path = match c_path {
                Some(existing) => existing,
                None => CString::new(full_path.as_os_str().as_encoded_bytes())
                    .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?,
            };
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
        }
        Ok(())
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

fn validate_fsnotify_path_bytes(full_path: &Path) -> io::Result<&[u8]> {
    let raw = full_path.as_os_str().as_encoded_bytes();
    if raw.is_empty() || raw.contains(&b'\n') || raw.contains(&b'\0') {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    Ok(raw)
}

fn write_kernel_fsnotify_line(file: &mut File, raw_path: &[u8], mask: u32) -> io::Result<()> {
    let mut buf = Vec::with_capacity(16 + raw_path.len());
    let _ = write!(&mut buf, "{mask:x} ");
    buf.extend_from_slice(raw_path);
    buf.push(b'\n');
    file.write_all(&buf)
}

fn write_kernel_fsnotify_with_fallback(
    file: &mut File,
    raw_path: &[u8],
    mask: u32,
) -> io::Result<()> {
    match write_kernel_fsnotify_line(file, raw_path, mask) {
        Ok(()) => Ok(()),
        Err(err)
            if err.raw_os_error() == Some(libc::EINVAL) && mask == EXISTING_PATH_NOTIFY_MASK =>
        {
            // Fall back to the minimal universally accepted `IN_MODIFY | IN_CLOSE_WRITE` mask.
            write_kernel_fsnotify_line(file, raw_path, IN_MODIFY | IN_CLOSE_WRITE)
        }
        Err(err) => Err(err),
    }
}

/// Attempt to inject a VFS fsnotify event directly via `<proc_root>/smolvm-fsnotify`.
///
/// Returns `Ok(true)` if the kernel procfs hook accepted the event, `Ok(false)` if the
/// hook is unavailable (`ENOENT`), or `Err` if opening/writing failed unexpectedly.
pub fn try_inject_kernel_fsnotify(
    proc_root: &Path,
    full_path: &Path,
    mask: u32,
) -> io::Result<bool> {
    let raw = validate_fsnotify_path_bytes(full_path)?;

    let hook = proc_root.join("smolvm-fsnotify");
    let mut file = match OpenOptions::new().write(true).open(&hook) {
        Ok(f) => f,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };

    write_kernel_fsnotify_with_fallback(&mut file, raw, mask)?;
    Ok(true)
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
    fn revalidate_parent(&self, parent: &Path) -> io::Result<()> {
        if parent.as_os_str().is_empty() {
            return Ok(());
        }
        Self::statx_force_sync(parent).map(|_| ())
    }

    #[cfg(not(target_os = "linux"))]
    fn revalidate_parent(&self, _parent: &Path) -> io::Result<()> {
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn revalidate_path(&self, full_path: &Path) -> io::Result<()> {
        self.revalidate_path_inner(full_path, true)
    }

    #[cfg(target_os = "linux")]
    fn revalidate_path_in_batch(&self, full_path: &Path) -> io::Result<()> {
        self.revalidate_path_inner(full_path, false)
    }

    #[cfg(not(target_os = "linux"))]
    fn revalidate_path(&self, full_path: &Path) -> io::Result<()> {
        fs::symlink_metadata(full_path).map(|_| ())
    }

    #[cfg(not(target_os = "linux"))]
    fn revalidate_path_in_batch(&self, full_path: &Path) -> io::Result<()> {
        fs::symlink_metadata(full_path).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct RecordingOps {
        root: PathBuf,
        resolve_calls: AtomicUsize,
        parent_calls: Mutex<Vec<PathBuf>>,
        batch_calls: Mutex<Vec<PathBuf>>,
    }

    impl RecordingOps {
        fn new(root: PathBuf) -> Self {
            Self {
                root,
                resolve_calls: AtomicUsize::new(0),
                parent_calls: Mutex::new(Vec::new()),
                batch_calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl FsNotifyOps for RecordingOps {
        fn resolve_mount_root(&self, mount_tag: &str) -> Option<PathBuf> {
            self.resolve_calls.fetch_add(1, Ordering::SeqCst);
            (mount_tag == "ws0").then(|| self.root.clone())
        }

        fn revalidate_parent(&self, parent: &Path) -> io::Result<()> {
            self.parent_calls.lock().unwrap().push(parent.to_path_buf());
            Ok(())
        }

        fn revalidate_path(&self, full_path: &Path) -> io::Result<()> {
            self.revalidate_path_in_batch(full_path)
        }

        fn revalidate_path_in_batch(&self, full_path: &Path) -> io::Result<()> {
            self.batch_calls
                .lock()
                .unwrap()
                .push(full_path.to_path_buf());
            Ok(())
        }
    }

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
                &["src/main.rs".into(), "src/deleted.rs".into(), ".".into()]
            ),
            Response::Invalidated { count: 3 }
        );
        // Fallback mount resolution must have cached `ws0` in `mounts`.
        assert_eq!(mounts.lock().unwrap().get("ws0"), Some(&root));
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
    fn caches_fallback_mount_root_and_deduplicates_parent_revalidation_per_batch() {
        let root = PathBuf::from("/workspace");
        let ops = RecordingOps::new(root.clone());
        let mounts = Mutex::new(HashMap::new());

        let batch = vec![
            "src/a.ts".to_owned(),
            "src/b.ts".to_owned(),
            "src/c.ts".to_owned(),
            "web/index.ts".to_owned(),
            "web/app.ts".to_owned(),
        ];
        assert_eq!(
            invalidate_paths(&ops, &mounts, "ws0", &batch),
            Response::Invalidated { count: 5 }
        );
        assert_eq!(ops.resolve_calls.load(Ordering::SeqCst), 1);
        assert_eq!(mounts.lock().unwrap().get("ws0"), Some(&root));

        let parents = ops.parent_calls.lock().unwrap().clone();
        assert_eq!(
            parents.len(),
            2,
            "expected exactly 2 unique parent revalidations for 5 files in 2 dirs; got {parents:?}"
        );
        assert!(parents.contains(&root.join("src")));
        assert!(parents.contains(&root.join("web")));

        let batch_calls = ops.batch_calls.lock().unwrap().clone();
        assert_eq!(batch_calls.len(), 5);

        // Second call hits the cached mount root without re-calling resolve_mount_root.
        assert_eq!(
            invalidate_paths(&ops, &mounts, "ws0", &["src/a.ts".to_owned()]),
            Response::Invalidated { count: 1 }
        );
        assert_eq!(ops.resolve_calls.load(Ordering::SeqCst), 1);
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

        // OsFsNotify caches missing hook as Absent without erroring.
        let absent_ops = OsFsNotify::new(dir.clone());
        assert!(
            !absent_ops
                .inject_kernel_fsnotify(Path::new("/workspace/a.ts"), IN_MODIFY)
                .unwrap()
        );

        // Present hook receives "<hex-mask> <path>\n" across persistent handle writes.
        let hook = dir.join("smolvm-fsnotify");
        fs::write(&hook, b"").unwrap();
        let live_ops = OsFsNotify::new(dir.clone());
        assert!(
            live_ops
                .inject_kernel_fsnotify(
                    Path::new("/workspace/web/src/token.ts"),
                    EXISTING_PATH_NOTIFY_MASK
                )
                .unwrap()
        );
        assert!(
            live_ops
                .inject_kernel_fsnotify(Path::new("/workspace/web/src/deleted.ts"), IN_DELETE)
                .unwrap()
        );
        assert_eq!(
            fs::read_to_string(&hook).unwrap(),
            format!(
                "{EXISTING_PATH_NOTIFY_MASK:x} /workspace/web/src/token.ts\n{IN_DELETE:x} /workspace/web/src/deleted.ts\n"
            )
        );

        // Paths containing newlines or NULs are rejected before writing.
        assert!(
            try_inject_kernel_fsnotify(&dir, Path::new("/workspace/bad\npath"), IN_MODIFY).is_err()
        );
        assert!(
            live_ops
                .inject_kernel_fsnotify(Path::new("/workspace/bad\0path"), IN_MODIFY)
                .is_err()
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn page_cache_eviction_and_utimensat_fallback_policies() {
        let before = CachedInodeStamp {
            ino: 100,
            size: 4096,
            mtime_sec: 1_700_000_000,
            mtime_nsec: 10,
            ctime_sec: 1_700_000_000,
            ctime_nsec: 10,
        };
        let host_edited = CachedInodeStamp {
            mtime_nsec: 20,
            ..before
        };
        let host_replaced = CachedInodeStamp { ino: 101, ..before };

        // Host-originated edits (cached stamp differs or absent) up to 16 MiB evict page cache.
        assert!(should_evict_page_cache(
            true,
            4096,
            Some(before),
            host_edited
        ));
        assert!(should_evict_page_cache(
            true,
            4096,
            Some(before),
            host_replaced
        ));
        assert!(should_evict_page_cache(true, 4096, None, host_edited));
        assert!(should_evict_page_cache(
            true,
            MAX_PAGE_CACHE_EVICT_BYTES,
            Some(before),
            host_edited
        ));

        // Guest-originated write echoes (e.g. `target/` builds or SQLite files where the guest's
        // cached inode already matches the host-synced stamp) skip eviction to preserve hot cache.
        assert!(!should_evict_page_cache(true, 4096, Some(before), before));
        assert!(!should_evict_page_cache(
            true,
            4 * 1024 * 1024,
            Some(host_edited),
            host_edited
        ));

        // Files above the 16 MiB guard skip explicit `fadvise` eviction even on host edits.
        assert!(!should_evict_page_cache(
            true,
            MAX_PAGE_CACHE_EVICT_BYTES + 1,
            Some(before),
            host_edited
        ));
        assert!(!should_evict_page_cache(
            true,
            512 * 1024 * 1024,
            None,
            host_edited
        ));

        // Non-regular files (directories/symlinks) never call fadvise.
        assert!(!should_evict_page_cache(
            false,
            0,
            Some(before),
            host_edited
        ));
        assert!(!should_evict_page_cache(false, 4096, None, host_edited));

        // When /proc/smolvm-fsnotify succeeds, skip utimensat completely.
        assert!(!should_fallback_to_utimensat(&Ok(true)));
        // When /proc/smolvm-fsnotify is absent or fails, fall back to utimensat.
        assert!(should_fallback_to_utimensat(&Ok(false)));
        assert!(should_fallback_to_utimensat(&Err(io::Error::other("io"))));
    }
}
