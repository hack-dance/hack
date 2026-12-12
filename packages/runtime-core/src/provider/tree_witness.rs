//! Boot-scoped witness of the prepared trees a running pool was booted from.
//!
//! A cold start (and `runtime repair-provider-tree`) proves each prepared tree by content:
//! SHA-256 over every file of the SmolVM tree and the Docker engine tree against the
//! preparation record, and the pool's guest rootfs copy against its pin. That is about
//! 317 MB of hashing, so repeating it on every later command of a running pool costs
//! about 1.85 s per command.
//!
//! When a boot that ran that full proof succeeds, it records a witness bound to the provider
//! process it started: for each tree, a SHA-256 over the tree's *metadata* (see
//! [`metadata_digest`]) observed immediately before and after the content proof. Later
//! commands of the same running pool recompute only the metadata digest and accept the tree
//! when it, and the content anchor the proof used, equal the witness recorded for that exact
//! process. Any difference, a missing or
//! unreadable witness, or a witness for another process takes the full content proof again.
//! A pool that is not running always takes the full proof.
//!
//! Threat model. Both proofs defend against drift: accidental damage, partial or interrupted
//! writers, cleanup or backup tools, and changes made without knowledge of this scheme. Neither
//! defends against a same-user adversary who knows it: the content proof's anchors (the
//! preparation records' `tree_sha256` and the receipt's rootfs pin) are themselves writable by
//! the same user, and so is this witness. Within that scope:
//!
//! - The content proof catches any byte that differs from the proven tree.
//! - The metadata check catches ordinary filesystem changes: `write`/`truncate` change the size
//!   or the status-change time (ctime), which user space cannot set directly; a replace or
//!   rename changes the inode; added, removed or re-linked entries change the entry list or
//!   link counts; `chmod`/`chown` change mode, owner and ctime; a retargeted symlink changes
//!   its target; a rewritten anchor no longer matches the content digest the witness names.
//! - It gives up content changes that keep all of that metadata: writing the block device or
//!   moving the clock (root), silent media corruption, stores through a shared writable mapping
//!   that the kernel has not yet reflected in ctime, a filesystem that keeps coarse or no
//!   ctime (FAT, some network filesystems), and a rewrite within the same kernel timestamp
//!   tick (milliseconds on Linux) as the file's previous write. Prepared trees are written at
//!   preparation, long before a boot witnesses them, and candidate homes live on the local
//!   system volume (APFS on macOS, nanosecond ctime).
//!
//! The witness is accepted only when every witnessed tree is on a filesystem whose change-time
//! behaviour was qualified (APFS, checked with `statfs`; see [`qualified`]), and only for the
//! runtime build that recorded it ([`runtime_build`]). Anywhere else, and after an in-place
//! upgrade, every start proves by content.
//!
//! That is acceptable only while the proven boot is still the running one: its provider and
//! guest were started from the proven bytes, the witness is bound to that provider's PID,
//! start time, executable and user, and the next boot proves the trees by content again. It is
//! not a substitute for the content proof before a boot.
//!
//! A boot applies the same comparison to its own proof. `start_pool` proves the SmolVM and
//! engine trees before it takes the startup lease, and under the lease compares each tree's
//! metadata digest with the one that proof returned (`lifecycle::leased_trees`): equal on a
//! qualified filesystem, the proof stands; otherwise the tree is proven by content again
//! before anything boots. The witness records the proofs that comparison left.
use super::{identity::ProcessIdentity, state};
use crate::{Candidate, CandidateError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const METADATA_CACHE_CAPACITY: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StatSnapshot {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
    mode: u32,
    uid: u32,
    gid: u32,
    nlink: u64,
}

impl StatSnapshot {
    fn from_metadata(m: &fs::Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            size: m.len(),
            mtime: m.mtime(),
            mtime_nsec: m.mtime_nsec(),
            ctime: m.ctime(),
            ctime_nsec: m.ctime_nsec(),
            mode: m.mode(),
            uid: m.uid(),
            gid: m.gid(),
            nlink: m.nlink(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct MetadataCacheKey {
    root: PathBuf,
    marker: Option<String>,
    fs_type: Option<String>,
}

struct CachedTreeMetadata {
    root_stat: StatSnapshot,
    entries: Vec<(PathBuf, StatSnapshot)>,
    digest: String,
    qualified: bool,
}

struct MetadataCacheEntry {
    tree: Arc<CachedTreeMetadata>,
    last_used: u64,
}

#[derive(Default)]
struct MetadataCache {
    entries: HashMap<MetadataCacheKey, MetadataCacheEntry>,
    clock: u64,
}

impl MetadataCache {
    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn get(&mut self, key: &MetadataCacheKey) -> Option<Arc<CachedTreeMetadata>> {
        let tick = self.next_tick();
        let entry = self.entries.get_mut(key)?;
        entry.last_used = tick;
        Some(Arc::clone(&entry.tree))
    }

    fn insert(&mut self, key: MetadataCacheKey, tree: CachedTreeMetadata) {
        let tick = self.next_tick();
        if !self.entries.contains_key(&key)
            && self.entries.len() >= METADATA_CACHE_CAPACITY
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(
            key,
            MetadataCacheEntry {
                tree: Arc::new(tree),
                last_used: tick,
            },
        );
    }

    fn evict(&mut self, key: &MetadataCacheKey) {
        self.entries.remove(key);
    }
}

fn metadata_cache() -> &'static Mutex<MetadataCache> {
    static CACHE: OnceLock<Mutex<MetadataCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(MetadataCache::default()))
}

#[cfg(test)]
thread_local! {
    /// Content proofs this thread ran, so tests can tell the cheap path from a proof.
    static CONTENT_PROOFS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Metadata walk cache hits this thread observed (tests only).
    static METADATA_CACHE_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Count one content proof (tests only).
pub(super) fn note_content_proof() {
    #[cfg(test)]
    CONTENT_PROOFS.with(|count| count.set(count.get() + 1));
}

#[cfg(test)]
pub(super) fn content_proofs() -> usize {
    CONTENT_PROOFS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn note_metadata_cache_hit() {
    METADATA_CACHE_HITS.with(|count| count.set(count.get() + 1));
}

#[cfg(test)]
fn metadata_cache_hits() -> usize {
    METADATA_CACHE_HITS.with(std::cell::Cell::get)
}

/// Names of the witnessed trees.
pub(super) const ENGINE: &str = "engine";
pub(super) const ROOTFS: &str = "rootfs";

const DOMAIN: &[u8] = b"hack.provider-tree.metadata.v1\0";
/// 3: bound to an identifier embedded in the running image, not its pathname.
const VERSION: u32 = 3;
/// Filesystems whose change-time behaviour was qualified for the metadata check: APFS keeps
/// nanosecond ctime that user space cannot set back (observed on Apple Silicon with SmolVM
/// 1.34.1). On any other filesystem every start proves the trees by content.
const QUALIFIED_FILESYSTEMS: [&str; 1] = ["apfs"];
/// Bounds a walk so a foreign tree cannot make the cheap check unbounded.
const MAX_ENTRIES: usize = 200_000;

/// One tree as a content proof saw it: its metadata digest, taken around the proof, and the
/// content digest (the tree's anchor: the preparation record's `tree_sha256`, or the pool's
/// rootfs pin) it was proven against. A witness is accepted only while both still hold, so
/// rewriting the anchor sends the tree back to a content proof.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Proven {
    pub(super) metadata: String,
    pub(super) content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Witness {
    version: u32,
    /// The runtime build that recorded it ([`runtime_build`]): an in-place upgrade of the
    /// bundle proves by content once.
    build: String,
    process: ProcessIdentity,
    trees: BTreeMap<String, Proven>,
}

fn path(candidate: &Candidate) -> PathBuf {
    candidate.state_root.join("run/smolvm/provider-trees.json")
}

/// The witness's temporary, under the lifecycle lease only. A leftover from an interrupted
/// write is removed by the next record under the lease.
fn temporary(candidate: &Candidate) -> PathBuf {
    candidate
        .state_root
        .join("run/smolvm/provider-trees.json.tmp")
}

/// The running image's version and build-input hash, embedded at compile time. Replacing
/// the executable pathname cannot make an old process claim the replacement's identity.
fn runtime_build() -> String {
    format!(
        "{}+{}:{}",
        crate::CANDIDATE_VERSION,
        env!("CARGO_PKG_VERSION"),
        env!("HACK_RUNTIME_BUILD_ID")
    )
}

#[cfg(test)]
thread_local! {
    /// A filesystem type this thread's tests report for every path, at the statfs boundary.
    static FILESYSTEM_TYPE: std::cell::RefCell<Option<&'static str>> =
        const { std::cell::RefCell::new(None) };
}

/// Make this test thread report `name` as every path's filesystem type.
#[cfg(test)]
pub(super) fn fake_filesystem_type(name: Option<&'static str>) {
    FILESYSTEM_TYPE.with(|fake| *fake.borrow_mut() = name);
}

#[cfg(test)]
pub(super) fn current_fake_filesystem_type() -> Option<&'static str> {
    FILESYSTEM_TYPE.with(|fake| *fake.borrow())
}

/// The filesystem type of `path` as the kernel names it, or None when unknown.
fn filesystem_type(path: &Path) -> Option<String> {
    #[cfg(test)]
    if let Some(name) = FILESYSTEM_TYPE.with(|fake| *fake.borrow()) {
        return Some(name.to_owned());
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: a NUL-terminated path and a properly sized out-pointer.
        if unsafe { libc::statfs(path.as_ptr(), info.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: statfs succeeded and filled the struct.
        let info = unsafe { info.assume_init() };
        // SAFETY: f_fstypename is a NUL-terminated array the kernel filled.
        let name = unsafe { std::ffi::CStr::from_ptr(info.f_fstypename.as_ptr()) };
        Some(name.to_string_lossy().into_owned())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        None
    }
}

/// Whether every entry is on its root's device and a qualified filesystem. Symlink targets
/// are not followed, just as in the content proof. An unreadable or bounded-out walk grants
/// no witness; callers still run the full content proof.
pub(super) fn qualified(roots: &[&Path]) -> bool {
    qualified_with(roots, filesystem_type, |_, metadata| metadata.dev())
}

fn qualified_with(
    roots: &[&Path],
    mut filesystem: impl FnMut(&Path) -> Option<String>,
    mut device: impl FnMut(&Path, &fs::Metadata) -> u64,
) -> bool {
    roots.iter().all(|root| {
        metadata_with(root, None, &mut filesystem, &mut device, None)
            .is_ok_and(|(_, qualified)| qualified)
    })
}

/// Metadata and filesystem qualification share one walk. An unqualified tree still has a
/// digest for bracketing its full content proof, but never one usable as a witness.
pub(super) fn qualified_digest(
    root: &Path,
    marker: Option<&str>,
) -> Result<Option<String>, CandidateError> {
    let (digest, qualified) = metadata_cached(root, marker)?;
    Ok(qualified.then_some(digest))
}

fn invalid(message: &'static str) -> CandidateError {
    CandidateError::new("artifact_invalid", message)
}

/// SHA-256 over the metadata of every entry under `root`, in name order: relative path,
/// type, permission bits, owner, device, inode and link count; for files also size,
/// modification and status-change times; for symlinks the target. Directory times are left
/// out, so creating or removing an excluded entry (the provider's readiness `marker` at the
/// top level) does not change the digest. A present marker must pass the checks the content
/// proof applies (`artifact::rootfs_digest`): a small, singly linked regular file owned by
/// this user. File contents are never read.
pub(super) fn metadata_digest(root: &Path, marker: Option<&str>) -> Result<String, CandidateError> {
    metadata_cached(root, marker).map(|(digest, _)| digest)
}

/// Both walks use the same bytewise sibling order. Charge all siblings before
/// descending so pending names at every depth share the same entry limit.
fn child_names(path: &Path, remaining: &mut usize) -> Result<Vec<OsString>, CandidateError> {
    let mut names = fs::read_dir(path)
        .map_err(state::io)?
        .take(*remaining + 1)
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(state::io)?;
    if names.len() > *remaining {
        return Err(invalid("Prepared tree has too many entries to witness."));
    }
    *remaining -= names.len();
    names.sort_unstable();
    Ok(names)
}

fn validate_cached_tree(root: &Path, cached: &CachedTreeMetadata, root_stat: StatSnapshot) -> bool {
    // A new name can leave every stat unchanged within one timestamp tick.
    // Compare the live directory listings with the depth-first snapshot, including
    // the excluded marker. Any doubt sends the caller through the full walk.
    fn visit(
        dir: &Path,
        entries: &mut std::slice::Iter<'_, (PathBuf, StatSnapshot)>,
        remaining: &mut usize,
    ) -> bool {
        let Ok(names) = child_names(dir, remaining) else {
            return false;
        };
        for name in names {
            let Some((expected_path, expected)) = entries.next() else {
                return false;
            };
            let path = dir.join(name);
            if path.as_os_str() != expected_path.as_os_str() {
                return false;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                return false;
            };
            if StatSnapshot::from_metadata(&meta) != *expected
                || (meta.is_dir() && !visit(&path, entries, remaining))
            {
                return false;
            }
        }
        true
    }
    let mut entries = cached.entries.iter();
    let mut remaining = entries.len();
    cached.root_stat == root_stat && visit(root, &mut entries, &mut remaining) && entries.len() == 0
}

fn metadata_cached(root: &Path, marker: Option<&str>) -> Result<(String, bool), CandidateError> {
    let root_meta = fs::symlink_metadata(root).map_err(state::io)?;
    if !root_meta.is_dir() {
        return metadata_with(
            root,
            marker,
            &mut filesystem_type,
            &mut |_, m| m.dev(),
            None,
        );
    }
    let root_stat = StatSnapshot::from_metadata(&root_meta);
    let fs_type = filesystem_type(root);
    let cache_key = fs::canonicalize(root)
        .ok()
        .map(|canonical| MetadataCacheKey {
            root: canonical,
            marker: marker.map(ToOwned::to_owned),
            fs_type: fs_type.clone(),
        });
    if let Some(key) = &cache_key {
        let existing = metadata_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key);
        if let Some(cached) = existing {
            if validate_cached_tree(root, &cached, root_stat) {
                #[cfg(test)]
                note_metadata_cache_hit();
                return Ok((cached.digest.clone(), cached.qualified));
            }
            metadata_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .evict(key);
        }
    }
    let mut snapshot = cache_key.as_ref().map(|_| Vec::new());
    let (digest, qualified) = metadata_with(
        root,
        marker,
        &mut |p| {
            if p == root {
                fs_type.clone()
            } else {
                filesystem_type(p)
            }
        },
        &mut |_, m| m.dev(),
        snapshot.as_mut(),
    )?;
    if let (Some(key), Some(entries)) = (cache_key, snapshot) {
        // Re-check root_stat after walk so a concurrent modification during the walk
        // never gets cached under a stale root snapshot.
        if fs::symlink_metadata(root)
            .ok()
            .is_some_and(|m| StatSnapshot::from_metadata(&m) == root_stat)
        {
            metadata_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    key,
                    CachedTreeMetadata {
                        root_stat,
                        entries,
                        digest: digest.clone(),
                        qualified,
                    },
                );
        }
    }
    Ok((digest, qualified))
}

fn metadata_with(
    root: &Path,
    marker: Option<&str>,
    filesystem: &mut impl FnMut(&Path) -> Option<String>,
    device: &mut impl FnMut(&Path, &fs::Metadata) -> u64,
    snapshot: Option<&mut Vec<(PathBuf, StatSnapshot)>>,
) -> Result<(String, bool), CandidateError> {
    struct Walk<'a, D> {
        remaining: usize,
        root_device: u64,
        qualified: bool,
        device: &'a mut D,
        snapshot: Option<&'a mut Vec<(PathBuf, StatSnapshot)>>,
    }
    fn visit<D: FnMut(&Path, &fs::Metadata) -> u64>(
        base: &Path,
        path: &Path,
        hash: &mut Sha256,
        marker: Option<&str>,
        walk: &mut Walk<'_, D>,
    ) -> Result<(), CandidateError> {
        for name in child_names(path, &mut walk.remaining)? {
            let path = path.join(name);
            let relative = path.strip_prefix(base).expect("tree child");
            let text = relative
                .to_str()
                .ok_or_else(|| invalid("Non-UTF8 prepared tree path."))?;
            let m = fs::symlink_metadata(&path).map_err(state::io)?;
            walk.qualified &= (walk.device)(&path, &m) == walk.root_device;
            if marker == Some(text) {
                if !m.is_file()
                    || m.nlink() != 1
                    || m.len() > 1024
                    || m.uid() != unsafe { libc::geteuid() }
                {
                    return Err(invalid("Unsafe readiness marker."));
                }
                if let Some(entries) = walk.snapshot.as_deref_mut() {
                    entries.push((path, StatSnapshot::from_metadata(&m)));
                }
                continue;
            }
            if let Some(entries) = walk.snapshot.as_deref_mut() {
                entries.push((path.clone(), StatSnapshot::from_metadata(&m)));
            }
            hash.update((text.len() as u64).to_le_bytes());
            hash.update(text.as_bytes());
            for value in [
                u64::from(m.mode()),
                u64::from(m.uid()),
                u64::from(m.gid()),
                m.dev(),
                m.ino(),
                m.nlink(),
            ] {
                hash.update(value.to_le_bytes());
            }
            if m.is_dir() {
                hash.update(b"directory");
                visit(base, &path, hash, marker, walk)?;
            } else if m.is_file() {
                hash.update(b"file");
                hash.update(m.len().to_le_bytes());
                for value in [m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()] {
                    hash.update(value.to_le_bytes());
                }
            } else if m.file_type().is_symlink() {
                hash.update(b"symlink");
                let target = fs::read_link(&path).map_err(state::io)?;
                hash.update(target.as_os_str().as_encoded_bytes());
            } else {
                return Err(invalid("Unexpected special file in a prepared tree."));
            }
        }
        Ok(())
    }
    let mut hash = Sha256::new();
    hash.update(DOMAIN);
    let metadata = fs::symlink_metadata(root).map_err(state::io)?;
    let mut walk = Walk {
        remaining: MAX_ENTRIES,
        root_device: device(root, &metadata),
        qualified: metadata.is_dir()
            && filesystem(root).is_some_and(|kind| QUALIFIED_FILESYSTEMS.contains(&kind.as_str())),
        device,
        snapshot,
    };
    visit(root, root, &mut hash, marker, &mut walk)?;
    Ok((format!("{:x}", crate::Hex(hash.finalize())), walk.qualified))
}

/// All trees the boot of exactly `process` witnessed, if a valid witness for this build
/// was recorded. A missing, unreadable or foreign witness returns None.
pub(super) fn load_for_process(
    candidate: &Candidate,
    process: &ProcessIdentity,
) -> Option<BTreeMap<String, Proven>> {
    let witness: Witness = state::read(&path(candidate)).ok()?;
    let build = runtime_build();
    (witness.version == VERSION && witness.build == build && witness.process == *process)
        .then_some(witness.trees)
}

/// What the boot of exactly `process` witnessed for `tree`, if anything was recorded.
/// A missing, unreadable or foreign witness is no witness: the caller proves by content.
#[cfg(any(test, target_os = "macos"))]
pub(super) fn witnessed(
    candidate: &Candidate,
    process: &ProcessIdentity,
    tree: &str,
) -> Option<Proven> {
    load_for_process(candidate, process)?.remove(tree)
}

/// Whether the boot of `process` witnessed `tree` with exactly this metadata digest, proven
/// against exactly this content anchor.
#[cfg(any(test, target_os = "macos"))]
pub(super) fn matches(
    candidate: &Candidate,
    process: &ProcessIdentity,
    tree: &str,
    metadata: &str,
    content: &str,
) -> bool {
    witnessed(candidate, process, tree)
        .is_some_and(|proven| proven.metadata == metadata && proven.content == content)
}

/// After a boot under `lease`: record what its content proofs witnessed, only when the boot
/// succeeded and recorded its provider. Best effort: without a witness the next command
/// proves the trees by content.
pub(super) fn record_boot(
    candidate: &Candidate,
    lease: &state::Lock,
    booted: bool,
    process: Option<&ProcessIdentity>,
    trees: BTreeMap<String, Proven>,
) {
    if booted && let Some(process) = process {
        let _ = record(candidate, lease, process, trees);
    }
}

/// Record what content proofs just witnessed for the running `process`, under the pool's
/// lifecycle `lease`. Callers record only trees proven by content for this process's boot,
/// or proven again while it runs.
///
/// The committed witness stays in place until the new one replaces it by rename. The
/// temporary has a fixed name and is written only under the lease. A leftover is removed
/// only if its type, owner, mode and link count match our private temporary contract. A
/// foreign entry disables publication and is left in place.
pub(super) fn record(
    candidate: &Candidate,
    _lease: &state::Lock,
    process: &ProcessIdentity,
    trees: BTreeMap<String, Proven>,
) -> Result<(), CandidateError> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let target = path(candidate);
    let temporary = temporary(candidate);
    let leftovers = [temporary.clone(), target.with_extension("pending")];
    for leftover in &leftovers {
        match fs::symlink_metadata(leftover) {
            Ok(metadata) => {
                if !metadata.is_file()
                    || metadata.uid() != unsafe { libc::geteuid() }
                    || metadata.mode() & 0o7777 != 0o600
                    || metadata.nlink() != 1
                {
                    return Err(invalid("Foreign witness temporary; leaving it in place."));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(state::io(error)),
        }
    }
    for leftover in &leftovers {
        match fs::remove_file(leftover) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(state::io(error)),
        }
    }
    let bytes = serde_json::to_vec_pretty(&Witness {
        version: VERSION,
        build: runtime_build(),
        process: process.clone(),
        trees,
    })
    .map_err(|error| CandidateError::new("invalid_receipt", error.to_string()))?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)
        .map_err(state::io)?;
    // Creation mode is filtered through umask. Normalize our own new descriptor so an
    // interrupted write has the exact mode the next writer is allowed to reclaim.
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(state::io)?;
    file.write_all(&bytes).map_err(state::io)?;
    file.sync_all().map_err(state::io)?;
    drop(file);
    fs::rename(&temporary, &target).map_err(state::io)?;
    fs::File::open(target.parent().expect("witness parent"))
        .map_err(state::io)?
        .sync_all()
        .map_err(state::io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    /// The digest is the same whichever SHA-256 backend the build selected: the FIPS 180-4
    /// vectors for the empty input, "abc", the two-block message and one million "a".
    #[test]
    fn sha256_backend_matches_the_standard_vectors() {
        let hex = |bytes: &[u8]| format!("{:x}", crate::Hex(Sha256::digest(bytes)));
        assert_eq!(
            hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(
            hex(&vec![b'a'; 1_000_000]),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
        // One-shot and incremental hashing agree across uneven update boundaries.
        let bytes = fixture_bytes(200_000, 31, 7);
        let mut hash = Sha256::new();
        for chunk in bytes.chunks(4099) {
            hash.update(chunk);
        }
        assert_eq!(format!("{:x}", crate::Hex(hash.finalize())), hex(&bytes));
    }

    /// `(index * multiplier + offset) % 251` as bytes: fixture content that any tool can
    /// regenerate.
    fn fixture_bytes(length: usize, multiplier: usize, offset: usize) -> Vec<u8> {
        (0..length)
            .map(|index| ((index * multiplier + offset) % 251) as u8)
            .collect()
    }

    /// Records and pins written by earlier builds stay valid: the file digest and the tree
    /// digest of a fixed fixture equal values computed outside this code. The file digest is
    /// `/usr/bin/shasum -a 256` of the same bytes; the tree digest was built from the format in
    /// `artifact::rootfs_digest` with Python's `hashlib` over `shasum` file digests. Both
    /// matched this test on the `sha2 0.10.9` build before the dependency moved.
    #[test]
    fn file_and_tree_digests_match_values_pinned_from_the_previous_build() {
        use crate::provider::artifact;
        let tree = Tree(crate::private_test_root(
            &std::env::temp_dir().canonicalize().unwrap(),
            "hack-sha256-pinned",
        ));
        // 200,000 bytes: more than three of the 64 KiB reads, and not a whole number of blocks.
        let fixed = tree.0.join("fixed.bin");
        fs::write(&fixed, fixture_bytes(200_000, 31, 7)).unwrap();
        assert_eq!(
            artifact::digest(&fixed).unwrap(),
            "3d46a15a54cf33991f077e628582a654e184f139cf03fcbcd7c89fb4213e1023"
        );

        // Explicit modes: the tree digest covers each entry's mode, and the umask must not.
        // No symlink: its mode differs between macOS and Linux.
        let root = tree.0.join("tree");
        let entry = |name: &str, mode: u32, content: Option<&[u8]>| {
            let path = root.join(name);
            match content {
                Some(bytes) => fs::write(&path, bytes).unwrap(),
                None => fs::create_dir(&path).unwrap(),
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        };
        fs::create_dir(&root).unwrap();
        entry("a.txt", 0o644, Some(b"alpha\n"));
        entry("bin", 0o755, None);
        entry("bin/tool", 0o755, Some(&fixture_bytes(70_000, 17, 3)));
        entry("empty", 0o700, None);
        entry("z-last", 0o600, Some(b""));
        assert_eq!(
            artifact::digest(&root.join("bin/tool")).unwrap(),
            "cf7eefd3f527f190312ad269f30ec5c241e6fc431a90fda414fe4953601cd7a5"
        );
        assert_eq!(
            artifact::rootfs_digest(&root, None).unwrap(),
            "c3c45c2af7cbe575c10547066025415644dd9f51c960a1fa7ea0e0a9a833b7f0"
        );
    }

    /// Prints the SHA-256 rate of this build, to compare builds on one host. `black_box`
    /// keeps the input opaque and the digest used, so the timed work cannot be removed. Run
    /// with `cargo test --release --lib sha256_rate_of_this_build -- --ignored --nocapture`.
    #[test]
    #[ignore = "prints a rate; run by hand in a release build"]
    fn sha256_rate_of_this_build() {
        const MIB: usize = 64;
        let buffer = vec![0x5a_u8; MIB * 1024 * 1024];
        let mut rates = (0..5)
            .map(|_| {
                let started = std::time::Instant::now();
                std::hint::black_box(Sha256::digest(std::hint::black_box(buffer.as_slice())));
                MIB as f64 / started.elapsed().as_secs_f64()
            })
            .collect::<Vec<_>>();
        rates.sort_by(f64::total_cmp);
        println!("sha256: {:.0} MiB/s (median of 5, {MIB} MiB)", rates[2]);
    }

    struct Tree(PathBuf);
    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    impl Tree {
        fn new(name: &str) -> Self {
            let root = crate::private_test_root(
                &std::env::temp_dir().canonicalize().unwrap(),
                &format!("hack-tree-witness-{name}"),
            );
            state::private_directory(&root).unwrap();
            fs::create_dir_all(root.join("lib/empty")).unwrap();
            fs::write(root.join("smolvm-bin"), b"binary").unwrap();
            fs::write(root.join("lib/libfixture.dylib"), b"library").unwrap();
            symlink("libfixture.dylib", root.join("lib/libalias.dylib")).unwrap();
            Self(root)
        }
        fn digest(&self) -> String {
            metadata_digest(&self.0, Some(".smolvm-ready.fixture")).unwrap()
        }
    }

    fn process(pid: i32) -> ProcessIdentity {
        ProcessIdentity {
            linux_boot_id: None,
            linux_pid_ns_ino: None,
            linux_pidfs_ino: None,
            pid,
            start_micros: 1_700_000_000_000_000,
            uid: unsafe { libc::geteuid() },
            executable: PathBuf::from("/fixture/smolvm-bin"),
        }
    }

    #[test]
    fn every_filesystem_change_an_unprivileged_writer_can_make_changes_the_digest() {
        type Change = fn(&Path);
        let changes: [(&str, Change); 9] = [
            ("rewrite same size", |r| {
                fs::write(r.join("smolvm-bin"), b"BINARY").unwrap()
            }),
            ("append", |r| {
                fs::write(r.join("lib/libfixture.dylib"), b"library+").unwrap()
            }),
            ("replace by rename", |r| {
                fs::write(r.join("new"), b"binary").unwrap();
                fs::rename(r.join("new"), r.join("smolvm-bin")).unwrap();
            }),
            ("add a file", |r| {
                fs::write(r.join("lib/extra"), b"").unwrap()
            }),
            ("remove an empty directory", |r| {
                fs::remove_dir(r.join("lib/empty")).unwrap()
            }),
            ("chmod", |r| {
                fs::set_permissions(r.join("smolvm-bin"), fs::Permissions::from_mode(0o755))
                    .unwrap()
            }),
            ("retarget a symlink", |r| {
                fs::remove_file(r.join("lib/libalias.dylib")).unwrap();
                symlink("smolvm-bin", r.join("lib/libalias.dylib")).unwrap();
            }),
            ("add a hard link", |r| {
                fs::hard_link(r.join("smolvm-bin"), r.join("lib/linked")).unwrap()
            }),
            ("restore mtime after a write", |r| {
                let path = r.join("smolvm-bin");
                let before = fs::metadata(&path).unwrap().modified().unwrap();
                fs::write(&path, b"forged").unwrap();
                fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(before)
                    .unwrap();
            }),
        ];
        for (name, change) in changes {
            let tree = Tree::new("change");
            let before = tree.digest();
            assert_eq!(tree.digest(), before, "stable before {name}");
            // A change is visible one status-change clock tick after the previous write;
            // prepared trees are written long before any boot witnesses them.
            std::thread::sleep(std::time::Duration::from_millis(20));
            change(&tree.0);
            assert_ne!(tree.digest(), before, "{name}");
        }
    }

    #[test]
    fn the_readiness_marker_and_reads_leave_the_digest_unchanged() {
        let tree = Tree::new("marker");
        let before = tree.digest();
        fs::write(tree.0.join(".smolvm-ready.fixture"), b"ready").unwrap();
        let _ = fs::read(tree.0.join("smolvm-bin")).unwrap();
        assert_eq!(tree.digest(), before);
        fs::remove_file(tree.0.join(".smolvm-ready.fixture")).unwrap();
        assert_eq!(tree.digest(), before);
        // Another top-level name is not the marker.
        fs::write(tree.0.join(".smolvm-ready.other"), b"ready").unwrap();
        assert_ne!(tree.digest(), before);
    }

    fn proven(metadata: char, content: char) -> Proven {
        Proven {
            metadata: metadata.to_string().repeat(64),
            content: content.to_string().repeat(64),
        }
    }

    fn home(name: &str) -> (Tree, Candidate, state::Lock) {
        let home = Tree::new(name);
        let candidate = Candidate::discover(&home.0).unwrap();
        state::private_directory(&candidate.state_root.join("run/smolvm")).unwrap();
        let lease = state::Lock::acquire(&candidate.state_root.join("run/smolvm")).unwrap();
        (home, candidate, lease)
    }

    #[test]
    fn a_witness_counts_only_for_the_exact_process_and_content_anchor_that_recorded_it() {
        let (_home, candidate, lease) = home("witness");
        let booted = process(41);
        let (a, b, c) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        assert!(witnessed(&candidate, &booted, ENGINE).is_none());
        record(
            &candidate,
            &lease,
            &booted,
            BTreeMap::from([(ENGINE.to_owned(), proven('a', 'c'))]),
        )
        .unwrap();
        assert!(matches(&candidate, &booted, ENGINE, &a, &c));
        // Other metadata, another content anchor, another tree or another process: no match.
        assert!(!matches(&candidate, &booted, ENGINE, &b, &c));
        assert!(!matches(&candidate, &booted, ENGINE, &a, &b));
        assert!(!matches(&candidate, &booted, ROOTFS, &a, &c));
        assert!(!matches(&candidate, &process(42), ENGINE, &a, &c));
        let mut restarted = booted.clone();
        restarted.start_micros += 1;
        assert!(!matches(&candidate, &restarted, ENGINE, &a, &c));
        // A rewrite replaces the witness; a damaged one is no witness.
        record(
            &candidate,
            &lease,
            &booted,
            BTreeMap::from([(ENGINE.to_owned(), proven('b', 'c'))]),
        )
        .unwrap();
        assert!(matches(&candidate, &booted, ENGINE, &b, &c));
        fs::remove_file(path(&candidate)).unwrap();
        fs::write(path(&candidate), b"{").unwrap();
        fs::set_permissions(path(&candidate), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(witnessed(&candidate, &booted, ENGINE).is_none());
    }

    #[test]
    fn only_a_successful_boot_with_a_recorded_provider_records_a_witness() {
        let (_home, candidate, lease) = home("boot");
        let trees = || BTreeMap::from([(ENGINE.to_owned(), proven('a', 'c'))]);
        let booted = process(41);
        record_boot(&candidate, &lease, false, Some(&booted), trees());
        assert!(witnessed(&candidate, &booted, ENGINE).is_none());
        record_boot(&candidate, &lease, true, None, trees());
        assert!(!path(&candidate).exists());
        record_boot(&candidate, &lease, true, Some(&booted), trees());
        assert_eq!(
            witnessed(&candidate, &booted, ENGINE),
            Some(proven('a', 'c'))
        );
        // A later failed boot leaves the earlier witness, which names another process.
        record_boot(&candidate, &lease, false, Some(&process(43)), trees());
        assert!(witnessed(&candidate, &process(43), ENGINE).is_none());
    }

    #[test]
    fn replacing_the_executable_path_does_not_change_the_running_images_witness() {
        let (home, mut candidate, lease) = home("image-identity");
        candidate.executable = home.0.join("runtime");
        fs::write(&candidate.executable, b"old image").unwrap();
        let booted = process(41);
        let trees = || BTreeMap::from([(ENGINE.to_owned(), proven('a', 'c'))]);
        record(&candidate, &lease, &booted, trees()).unwrap();
        let before: Witness = state::read(&path(&candidate)).unwrap();
        fs::write(home.0.join("replacement"), b"new image").unwrap();
        fs::rename(home.0.join("replacement"), &candidate.executable).unwrap();
        assert_eq!(
            witnessed(&candidate, &booted, ENGINE),
            Some(proven('a', 'c'))
        );
        record(&candidate, &lease, &booted, trees()).unwrap();
        let after: Witness = state::read(&path(&candidate)).unwrap();
        assert_eq!(before.build, after.build);
        assert!(after.build.ends_with(env!("HACK_RUNTIME_BUILD_ID")));
        let mut other = after;
        other.build.push_str("-another-build");
        fs::remove_file(path(&candidate)).unwrap();
        state::write(&path(&candidate), &other).unwrap();
        assert!(witnessed(&candidate, &booted, ENGINE).is_none());
    }

    #[test]
    fn a_filesystem_boundary_anywhere_in_a_tree_disqualifies_it() {
        let tree = Tree::new("filesystem-boundary");
        let nested = tree.0.join("lib/empty");
        let roots = [tree.0.as_path()];
        let mut probes = 0;
        assert!(qualified_with(
            &roots,
            |_| {
                probes += 1;
                Some("apfs".into())
            },
            |_, m| m.dev()
        ));
        assert_eq!(probes, 1, "one filesystem type probe per root");
        assert!(!qualified_with(
            &roots,
            |_| Some("apfs".into()),
            |path, m| {
                if path == nested {
                    m.dev().wrapping_add(1)
                } else {
                    m.dev()
                }
            }
        ));
        for kind in [Some("nfs"), None] {
            assert!(!qualified_with(
                &roots,
                |_| kind.map(str::to_owned),
                |_, m| m.dev()
            ));
        }
        // The full metadata/content proof remains available when no witness is qualified.
        tree.digest();
    }

    #[test]
    fn foreign_entries_at_either_temporary_name_survive_and_prevent_publication() {
        for name in ["provider-trees.json.tmp", "provider-trees.pending"] {
            for kind in ["regular", "hardlink", "symlink", "fifo"] {
                let (home, candidate, lease) = home("foreign-temporary");
                let temporary = path(&candidate).parent().unwrap().join(name);
                match kind {
                    "regular" => {
                        fs::write(&temporary, b"foreign").unwrap();
                        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o644)).unwrap();
                    }
                    "hardlink" => {
                        fs::set_permissions(
                            home.0.join("smolvm-bin"),
                            fs::Permissions::from_mode(0o600),
                        )
                        .unwrap();
                        fs::hard_link(home.0.join("smolvm-bin"), &temporary).unwrap();
                    }
                    "symlink" => symlink(home.0.join("smolvm-bin"), &temporary).unwrap(),
                    _ => {
                        let name = std::ffi::CString::new(temporary.as_os_str().as_encoded_bytes())
                            .unwrap();
                        // SAFETY: the path is NUL-terminated and lies in this test's private root.
                        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
                    }
                }
                let before = fs::symlink_metadata(&temporary).unwrap();
                assert!(
                    record(&candidate, &lease, &process(41), BTreeMap::new()).is_err(),
                    "{name}: {kind}"
                );
                let after = fs::symlink_metadata(&temporary).unwrap();
                assert_eq!(
                    (before.dev(), before.ino(), before.mode(), before.nlink()),
                    (after.dev(), after.ino(), after.mode(), after.nlink())
                );
                assert!(!path(&candidate).exists());
                if kind == "regular" {
                    assert_eq!(fs::read(&temporary).unwrap(), b"foreign");
                }
            }
        }
    }

    #[test]
    fn an_unsafe_readiness_marker_is_refused_as_the_content_proof_refuses_it() {
        let tree = Tree::new("unsafe-marker");
        let marker = tree.0.join(".smolvm-ready.fixture");
        symlink("smolvm-bin", &marker).unwrap();
        let refused = metadata_digest(&tree.0, Some(".smolvm-ready.fixture")).unwrap_err();
        assert_eq!(refused.code, "artifact_invalid");
        fs::remove_file(&marker).unwrap();
        fs::hard_link(tree.0.join("smolvm-bin"), &marker).unwrap();
        assert!(metadata_digest(&tree.0, Some(".smolvm-ready.fixture")).is_err());
        fs::remove_file(&marker).unwrap();
        fs::write(&marker, vec![b'x'; 2048]).unwrap();
        assert!(metadata_digest(&tree.0, Some(".smolvm-ready.fixture")).is_err());
        fs::write(&marker, b"ready").unwrap();
        metadata_digest(&tree.0, Some(".smolvm-ready.fixture")).unwrap();
    }

    #[test]
    fn matching_directory_stats_cannot_hide_new_names_or_an_unsafe_marker() {
        const MARKER: &str = ".smolvm-ready.fixture";
        for name in ["lib/empty/.extra", MARKER] {
            let tree = Tree::new("same-tick");
            let mut entries = Vec::new();
            let (digest, qualified) = metadata_with(
                &tree.0,
                Some(MARKER),
                &mut |_| Some("apfs".into()),
                &mut |_, m| m.dev(),
                Some(&mut entries),
            )
            .unwrap();
            if name == MARKER {
                symlink("smolvm-bin", tree.0.join(name)).unwrap();
            } else {
                fs::write(tree.0.join(name), b"added").unwrap();
            }
            // Model a single clock tick on any host: keep the old membership and
            // digest but give the cache the exact directory stats it will observe.
            let stat =
                |path: &Path| StatSnapshot::from_metadata(&fs::symlink_metadata(path).unwrap());
            let parent = tree.0.join("lib/empty");
            for (path, expected) in &mut entries {
                if *path == parent {
                    *expected = stat(path);
                }
            }
            let root_stat = stat(&tree.0);
            let cached = CachedTreeMetadata {
                root_stat,
                entries,
                digest,
                qualified,
            };
            assert!(!validate_cached_tree(&tree.0, &cached, root_stat), "{name}");
        }
    }

    #[test]
    fn metadata_cache_hits_when_unchanged_and_invalidates_on_any_change() {
        let tree = Tree::new("cache-invalidation");
        let marker_name = Some(".smolvm-ready.fixture");
        let marker = tree.0.join(".smolvm-ready.fixture");
        fs::write(&marker, b"ready").unwrap();

        let hits_before = metadata_cache_hits();
        let d1 = metadata_digest(&tree.0, marker_name).unwrap();
        assert_eq!(metadata_cache_hits(), hits_before);

        // Repeated call on unchanged tree hits the cache and returns the exact digest.
        let d2 = metadata_digest(&tree.0, marker_name).unwrap();
        assert_eq!(d2, d1);
        assert_eq!(metadata_cache_hits(), hits_before + 1);

        // Mutating a nested file invalidates immediately and returns a new digest.
        fs::write(tree.0.join("lib/libkrun.dylib"), b"updated-library-bytes").unwrap();
        let d3 = metadata_digest(&tree.0, marker_name).unwrap();
        assert_ne!(d3, d1);
        assert_eq!(metadata_cache_hits(), hits_before + 1);

        // Chmod invalidates immediately.
        fs::set_permissions(tree.0.join("smolvm-bin"), fs::Permissions::from_mode(0o700)).unwrap();
        let d4 = metadata_digest(&tree.0, marker_name).unwrap();
        assert_ne!(d4, d3);

        // Adding a file in a subdirectory invalidates immediately.
        fs::write(tree.0.join("lib/extra"), b"new").unwrap();
        let d5 = metadata_digest(&tree.0, marker_name).unwrap();
        assert_ne!(d5, d4);

        // Adding and retargeting a symlink invalidates immediately.
        symlink("smolvm-bin", tree.0.join("link")).unwrap();
        let d5_link = metadata_digest(&tree.0, marker_name).unwrap();
        assert_ne!(d5_link, d5);
        fs::remove_file(tree.0.join("link")).unwrap();
        symlink("lib/extra", tree.0.join("link")).unwrap();
        let d6 = metadata_digest(&tree.0, marker_name).unwrap();
        assert_ne!(d6, d5_link);

        // Replacing the excluded marker with an unsafe symlink invalidates immediately and refuses.
        fs::remove_file(&marker).unwrap();
        symlink("smolvm-bin", &marker).unwrap();
        assert!(metadata_digest(&tree.0, marker_name).is_err());

        // Bounded capacity: walking > METADATA_CACHE_CAPACITY distinct trees never exceeds the cap.
        let extras: Vec<Tree> = (0..(METADATA_CACHE_CAPACITY + 4))
            .map(|i| Tree::new(&format!("cache-cap-{i}")))
            .collect();
        for extra in &extras {
            let _ = metadata_digest(&extra.0, None).unwrap();
        }
        assert!(
            metadata_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entries
                .len()
                <= METADATA_CACHE_CAPACITY
        );
    }
}
