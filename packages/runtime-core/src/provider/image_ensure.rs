//! Candidate-owned bounded image acquisition cache; import remains image_load's operation.
use super::image_platform::{ImagePlatform, PlatformPolicy};
use super::{
    engine, image_load,
    image_policy::{ARCHIVE_CEILING, CACHE_CEILING, ImagePolicy, ImageTagMode},
    image_tag_store::{self, TagSource},
    lifecycle, registry_image, state,
};
use crate::timings::{Step, measure, measure_attributed};
use crate::{Candidate, CandidateError, reject_aliased_state};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard},
};
/// Content-addressed archives one candidate's cache may hold.
const MAX_ARCHIVES: usize = 64;
const IMAGE_WORKERS: usize = 3;

#[derive(Default)]
struct CacheState {
    lease: Option<state::Lock>,
    users: usize,
    staging_reserved: u64,
    disk_reserved: u64,
}

/// Told when the download of an archive starts (`true`) and when it ends (`false`), with
/// the pinned reference.
type DownloadReporter = Box<dyn Fn(bool, &str) + Send + Sync>;
type ArchiveConsumer = Box<dyn Fn(&Path, &str) -> Result<(), CandidateError> + Send + Sync>;

#[derive(Default)]
struct ImageCache {
    state: Mutex<CacheState>,
    changed: Condvar,
    importer: Mutex<()>,
    pins: Mutex<BTreeMap<String, Arc<Mutex<()>>>>,
    /// Set only for a request that asked for the report (HACK-3032). No other request,
    /// batch or build reports a download.
    download_report: Option<DownloadReporter>,
    /// Read a validated archive while the cache still holds its eviction lock.
    /// No guest engine or relay participates in a direct image import.
    direct_import: Option<ArchiveConsumer>,
    /// Set when at least one archive was actually uploaded into the guest engine during this
    /// ensure operation (used to trigger bounded, quiescent post-import cold-page release).
    imported_any: std::sync::atomic::AtomicBool,
}

/// One archive download as its request's reporter sees it: the start when this is made,
/// the end when it is dropped, whatever the download's result.
struct DownloadReport<'a>(Option<(&'a DownloadReporter, &'a str)>);

impl<'a> DownloadReport<'a> {
    fn begin(cache: &'a ImageCache, reference: &'a str) -> Self {
        let report = cache.download_report.as_ref();
        if let Some(report) = report {
            report(true, reference);
        }
        Self(report.map(|report| (report, reference)))
    }
}

impl Drop for DownloadReport<'_> {
    fn drop(&mut self) {
        if let Some((report, reference)) = self.0 {
            report(false, reference);
        }
    }
}

impl ImageCache {
    fn reserve_disk(
        &self,
        needed: u64,
        available: impl Fn() -> Result<u64, CandidateError>,
    ) -> Result<DiskReservation<'_>, CandidateError> {
        let mut cache = self.state.lock().unwrap();
        loop {
            if available()?.saturating_sub(cache.disk_reserved) >= needed {
                cache.disk_reserved += needed;
                return Ok(DiskReservation {
                    cache: self,
                    bytes: needed,
                });
            }
            if cache.disk_reserved == 0 {
                return Err(CandidateError::new(
                    "image_disk_space",
                    "The image archive and its temporary layer exceed available disk space.",
                ));
            }
            cache = self.changed.wait(cache).unwrap();
        }
    }

    fn enter(&self, root: &Path, policy: &ImagePolicy) -> Result<CacheLease<'_>, CandidateError> {
        let mut cache = self.state.lock().unwrap();
        if let Some(lease) = &cache.lease {
            lease.verify_path(root)?;
        } else {
            let lease = if policy.retention_root.is_some() {
                state::Lock::acquire(root)?
            } else {
                state::wait_for_image_lock(
                    policy.image_wait(std::time::Duration::from_secs(590))?,
                    "image-cache",
                    || state::Lock::acquire(root),
                )?
            };
            // Recover a clean crash remnant eagerly. An unknown retired file
            // cannot affect active entries. Only an eviction needs this path
            // cleared, and it repeats the check before renaming any victim.
            let _ = remove_retired_archive(&root.with_file_name(".image-archive-retired"));
            let staging = root.with_file_name("image-staging");
            if staging.try_exists().map_err(state::io)? {
                clean_staging(&staging, 0)?;
            }
            lease.verify_path(root)?;
            cache.lease = Some(lease);
        }
        cache.users += 1;
        Ok(CacheLease(self))
    }
}

/// Only workers using the cache hold this lease. Workers still resolving tags
/// can never keep it alive while another command needs it to confirm a tag.
struct CacheLease<'a>(&'a ImageCache);

impl CacheLease<'_> {
    fn lock(&self, root: &Path) -> Result<MutexGuard<'_, CacheState>, CandidateError> {
        let cache = self.0.state.lock().unwrap();
        cache.lease.as_ref().unwrap().verify_path(root)?;
        Ok(cache)
    }
}

impl Drop for CacheLease<'_> {
    fn drop(&mut self) {
        let mut cache = self.0.state.lock().unwrap();
        cache.users -= 1;
        if cache.users == 0 {
            cache.lease = None;
        }
    }
}

struct DiskReservation<'a> {
    cache: &'a ImageCache,
    bytes: u64,
}
impl Drop for DiskReservation<'_> {
    fn drop(&mut self) {
        self.cache.state.lock().unwrap().disk_reserved -= self.bytes;
        self.cache.changed.notify_all();
    }
}

fn disk_available(path: &Path) -> Result<u64, CandidateError> {
    const RESERVE: u64 = 512 * 1024 * 1024;
    let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| refused("Invalid image staging path."))?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: The path is terminated and stat points to writable storage.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(state::io(std::io::Error::last_os_error()));
    }
    // SAFETY: statvfs initialized the buffer on success.
    let stat = unsafe { stat.assume_init() };
    let bytes = u64::try_from((stat.f_bavail as u128) * (stat.f_frsize as u128))
        .map_err(|_| refused("Invalid image disk headroom."))?;
    Ok(bytes.saturating_sub(RESERVE))
}

fn generated_sequence(name: &str) -> bool {
    name.split_once('-').is_some_and(|(pid, sequence)| {
        pid.parse::<u32>()
            .is_ok_and(|value| value > 0 && value.to_string() == pid)
            && sequence
                .parse::<u64>()
                .is_ok_and(|value| value.to_string() == sequence)
    })
}

fn clean_staging(path: &Path, level: u8) -> Result<(), CandidateError> {
    if !path.try_exists().map_err(state::io)? {
        return Ok(());
    }
    state::check_private_directory(path)?;
    for entry in fs::read_dir(path).map_err(state::io)? {
        let entry = entry.map_err(state::io)?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let metadata = fs::symlink_metadata(entry.path()).map_err(state::io)?;
        if metadata.uid() != current_uid() {
            continue;
        }
        let generated_dir = (level == 0 && hex(&name))
            || (level == 1
                && name
                    .strip_prefix("attempt-")
                    .is_some_and(generated_sequence));
        if generated_dir && metadata.is_dir() && metadata.mode() & 0o077 == 0 {
            clean_staging(&entry.path(), level + 1)?;
        }
        let generated_file = matches!(&*name, "image.tar" | "receipt.json" | "receipt.pending")
            || [".hack-image-", ".hack-layer-"].iter().any(|prefix| {
                name.strip_prefix(prefix)
                    .and_then(|tail| tail.strip_suffix(".tmp"))
                    .is_some_and(generated_sequence)
            });
        if level > 0 && generated_file && metadata.is_file() {
            fs::remove_file(entry.path()).map_err(state::io)?;
        }
    }
    match fs::remove_dir(path) {
        Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
        result => result.map_err(state::io),
    }
}

fn create_staging(root: &Path, reference: &str) -> Result<PathBuf, CandidateError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let key_dir = root.with_file_name("image-staging").join(key(reference));
    state::private_directory(&key_dir)?;
    loop {
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let attempt = key_dir.join(format!("attempt-{}-{sequence}", std::process::id()));
        match fs::DirBuilder::new().mode(0o700).create(&attempt) {
            Ok(()) => return Ok(attempt),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(state::io(error)),
        }
    }
}

struct Reservation<'a> {
    cache: &'a ImageCache,
    bytes: u64,
    path: PathBuf,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let _ = clean_staging(&self.path, 2);
        if let Some(key_dir) = self.path.parent() {
            let _ = fs::remove_dir(key_dir);
        }
        self.cache.state.lock().unwrap().staging_reserved -= self.bytes;
        self.cache.changed.notify_all();
    }
}
fn refused(message: impl Into<crate::ErrorMessage>) -> CandidateError {
    CandidateError::new("image_cache", message)
}
fn current_uid() -> u32 {
    // SAFETY: geteuid takes no arguments and has no caller preconditions.
    unsafe { libc::geteuid() }
}
fn hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn key(value: &str) -> String {
    format!("{:x}", crate::Hex(Sha256::digest(value.as_bytes())))
}
/// Cache address of one pinned reference for one platform. An arm64 entry keeps its original
/// address; an emulated platform of the same index is a separate entry, never a reuse.
fn entry_key(reference: &str, platform: ImagePlatform) -> String {
    match platform {
        ImagePlatform::LinuxArm64 => key(reference),
        ImagePlatform::LinuxAmd64 => key(&format!("{reference}\n{}", platform.name())),
    }
}
fn native(platform: &ImagePlatform) -> bool {
    *platform == ImagePlatform::LinuxArm64
}
/// Canonical pinned form by syntax alone, so recorded entries stay readable when the
/// policy that admitted their registry changes; new acquisition admits under the policy.
fn canonical(value: &str) -> Result<String, CandidateError> {
    registry_image::pinned_syntax(value).map(|(canonical, _)| canonical)
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CacheReceipt {
    version: u32,
    checkout: PathBuf,
    reference: String,
    archive_sha256: String,
    image_id: String,
    archive_bytes: u64,
    #[serde(default, skip_serializing_if = "native")]
    platform: ImagePlatform,
}
impl CacheReceipt {
    fn validate(&self, candidate: &Candidate, reference: &str) -> Result<(), CandidateError> {
        if self.version != 1
            || self.checkout != candidate.checkout
            || self.reference != reference
            || canonical(reference)? != reference
            || !hex(&self.archive_sha256)
            || !self.image_id.strip_prefix("sha256:").is_some_and(hex)
            || self.archive_bytes == 0
            || self.archive_bytes > ARCHIVE_CEILING
        {
            return Err(refused(
                "Conflicting image cache receipt; no entry was adopted or removed.",
            ));
        }
        Ok(())
    }
}
fn open_receipt(path: &Path) -> Result<fs::File, CandidateError> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(state::io)?;
    let m = file.metadata().map_err(state::io)?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != current_uid()
        || m.mode() & 0o077 != 0
        || m.len() > 4096
    {
        return Err(refused("Unsafe image cache receipt."));
    }
    Ok(file)
}

/// Pin this exact platform entry under the cache lease and worker mutex, before
/// either can admit an evictor. Import may then take the provider lease without
/// holding the cache lease in reverse order to build retention.
fn lock_archive_for_load(dir: &Path) -> Result<fs::File, CandidateError> {
    let file = open_receipt(&dir.join("receipt.json"))?;
    state::flock(&file, libc::LOCK_SH | libc::LOCK_NB).map_err(state::io)?;
    Ok(file)
}

fn read_receipt(path: &Path) -> Result<CacheReceipt, CandidateError> {
    let file = open_receipt(path)?;
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes).map_err(state::io)?;
    if bytes.len() > 4096 {
        return Err(refused("Oversized image cache receipt."));
    }
    serde_json::from_slice(&bytes).map_err(|_| refused("Invalid image cache receipt."))
}
fn archive_size(path: &Path) -> Result<u64, CandidateError> {
    reject_aliased_state(
        path.parent()
            .ok_or_else(|| refused("Archive parent is missing."))?,
    )?;
    let m = fs::symlink_metadata(path).map_err(state::io)?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != current_uid()
        || m.mode() & 0o077 != 0
        || m.len() == 0
        || m.len() > ARCHIVE_CEILING
    {
        return Err(refused(
            "Unsafe image archive cache entry; no files were removed.",
        ));
    }
    Ok(m.len())
}
fn inspect_entry(
    candidate: &Candidate,
    dir: &Path,
    reference: &str,
    platform: ImagePlatform,
) -> Result<CacheReceipt, CandidateError> {
    state::check_private_directory(dir)?;
    let mut count = 0;
    for entry in fs::read_dir(dir).map_err(state::io)? {
        count += 1;
        let entry = entry.map_err(state::io)?;
        if count > 2
            || !matches!(
                entry.file_name().to_str(),
                Some("image.tar" | "receipt.json")
            )
        {
            return Err(refused(
                "Incomplete or unknown image cache files require explicit inspection.",
            ));
        }
    }
    if count != 2 {
        return Err(refused(
            "Incomplete image cache entry requires explicit inspection.",
        ));
    }
    let receipt: CacheReceipt = read_receipt(&dir.join("receipt.json"))?;
    receipt.validate(candidate, reference)?;
    if receipt.platform != platform {
        return Err(refused(
            "Image cache entry platform differs from its address.",
        ));
    }
    if archive_size(&dir.join("image.tar"))? != receipt.archive_bytes {
        return Err(refused("Cached archive size differs from its receipt."));
    }
    Ok(receipt)
}
fn usage(candidate: &Candidate, root: &Path) -> Result<(usize, u64), CandidateError> {
    let mut count = 0;
    let mut bytes = 0u64;
    for entry in fs::read_dir(root).map_err(state::io)? {
        let entry = entry.map_err(state::io)?;
        let name = entry.file_name();
        if name == "operation.lock" {
            continue;
        }
        count += 1;
        if count > MAX_ARCHIVES || !name.to_str().is_some_and(hex) {
            return Err(refused(
                "Image cache permits 64 content-addressed archives; unexpected entries refuse admission.",
            ));
        }
        let dir = entry.path();
        state::check_private_directory(&dir)?;
        let receipt: CacheReceipt = read_receipt(&dir.join("receipt.json"))?;
        if entry_key(&receipt.reference, receipt.platform) != name.to_string_lossy() {
            return Err(refused("Image cache address conflicts with its receipt."));
        }
        bytes = bytes
            .checked_add(
                inspect_entry(candidate, &dir, &receipt.reference, receipt.platform)?.archive_bytes,
            )
            .ok_or_else(|| refused("Image cache size overflow."))?;
        if bytes > CACHE_CEILING {
            return Err(refused(
                "Image cache exceeds its fixed ceiling; no files were removed.",
            ));
        }
    }
    Ok((count, bytes))
}
/// The caller owns the process-wide cache lease and the worker mutex through
/// publication. Only a verified, fully staged archive can displace old entries.
/// Take the graph inventory lease across reference discovery and all renames:
/// a run cannot acquire a victim between the scan and its removal.
fn make_archive_room(
    candidate: &Candidate,
    root: &Path,
    incoming: u64,
    budget: u64,
    resolve: impl FnOnce() -> Option<super::direct_vmm::ImageStoreCli>,
) -> Result<(), CandidateError> {
    let (mut count, mut bytes) = usage(candidate, root)?;
    if count < MAX_ARCHIVES && bytes + incoming <= budget {
        return Ok(());
    }
    let _graph_lease = lifecycle::graph_inventory_lease(candidate)?;
    let referenced = super::image_build::reclaim::referenced_images(candidate)?;
    let store = resolve();
    let mut projected = BTreeMap::new();
    let mut eligible = Vec::new();
    let mut referenced_bytes = 0;
    for entry in fs::read_dir(root).map_err(state::io)? {
        let entry = entry.map_err(state::io)?;
        if entry.file_name() == "operation.lock" {
            continue;
        }
        let dir = entry.path();
        let receipt_path = dir.join("receipt.json");
        let receipt = read_receipt(&receipt_path)?;
        let (_, pin) = registry_image::pinned_syntax(&receipt.reference)?;
        if referenced.contains(&receipt.image_id) || referenced.contains(pin.as_str()) {
            referenced_bytes += receipt.archive_bytes;
            continue;
        }
        // An importer may have released the cache lease to take the provider
        // lease. Its shared receipt lock survives that handoff across processes.
        // No new reader can pin this inode until we release the cache lease.
        let file = open_receipt(&receipt_path)?;
        match state::flock(&file, libc::LOCK_EX | libc::LOCK_NB) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                referenced_bytes += receipt.archive_bytes;
                continue;
            }
            Err(err) => return Err(state::io(err)),
        }
        let modified = file
            .metadata()
            .and_then(|m| m.modified())
            .map_err(state::io)?;
        // A surviving import receipt alone cannot prove a disk survived GC.
        // A failed inspection leaves the archive in the ordinary LRU class.
        let duplicate = *projected
            .entry(receipt.image_id.clone())
            .or_insert_with(|| {
                store.as_ref().is_some_and(|binary| {
                    super::direct_project::images::projection_present(
                        candidate,
                        binary,
                        &receipt.image_id,
                    )
                    .unwrap_or(false)
                })
            });
        eligible.push((!duplicate, modified, dir, receipt.archive_bytes));
    }
    if referenced_bytes + incoming > budget || (count == MAX_ARCHIVES && eligible.is_empty()) {
        return Err(CandidateError::new(
            "image_archive_cache_budget",
            format!(
                "New archive needs {incoming} bytes and one slot; {referenced_bytes} bytes are referenced or in use. Cache limits: {budget} bytes and {MAX_ARCHIVES} archives."
            ),
        ));
    }
    eligible.sort_unstable();
    let parent = root
        .parent()
        .ok_or_else(|| refused("Archive cache parent is missing."))?;
    let retired = root.with_file_name(".image-archive-retired");
    remove_retired_archive(&retired)?;
    for (_, _, victim, size) in eligible {
        if count < MAX_ARCHIVES && bytes + incoming <= budget {
            break;
        }
        // Renaming the directory removes archive and receipt from the active
        // inventory together. If unlink stops halfway, the next lease holder
        // finishes the retired directory and recomputes usage from active entries.
        fs::rename(victim, &retired).map_err(state::io)?;
        sync_directory(root)?;
        sync_directory(parent)?;
        remove_retired_archive(&retired)?;
        sync_directory(parent)?;
        bytes -= size;
        count -= 1;
    }
    Ok(())
}

fn sync_directory(path: &Path) -> Result<(), CandidateError> {
    fs::File::open(path)
        .and_then(|dir| dir.sync_all())
        .map_err(state::io)
}

fn remove_retired_archive(path: &Path) -> Result<(), CandidateError> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(state::io(error)),
        Ok(_) => state::check_private_directory(path)?,
    }
    // With the cache lease held a prior unlink may already have removed either
    // of these files. Check both before removing either, and preserve unknown files.
    let mut files = Vec::new();
    for entry in fs::read_dir(path).map_err(state::io)?.take(3) {
        let entry = entry.map_err(state::io)?;
        let file = entry.path();
        match entry.file_name().to_str() {
            Some("image.tar") => {
                archive_size(&file)?;
            }
            Some("receipt.json") => {
                read_receipt(&file)?;
            }
            _ => {
                return Err(refused(
                    "Unknown retired archive cache files; no files were removed.",
                ));
            }
        }
        files.push(file);
    }
    for file in files {
        fs::remove_file(file).map_err(state::io)?;
    }
    fs::remove_dir(path).map_err(state::io)
}

#[derive(Debug, Serialize)]
pub struct EnsuredTag {
    pub reference: String,
    pub registry: String,
    pub source_digest: String,
    pub resolved_at_unix_seconds: u64,
    pub source: TagSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct EnsuredImage {
    pub pinned_reference: String,
    pub image_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archive_sha256: Option<String>,
    pub archive_reused: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag_resolution: Option<EnsuredTag>,
    pub phase: &'static str,
    /// The platform loaded; `linux/amd64` runs only under the pool's x86_64 translation.
    pub platform: ImagePlatform,
}
fn manifest_path(candidate: &Candidate, pin: &str, policy: PlatformPolicy) -> PathBuf {
    let address = key(&format!("{pin}\n{policy:?}"));
    candidate
        .state_root
        .join("artifacts/image-proofs")
        .join(format!("{address}.json"))
}

pub(super) fn recorded_proof(
    candidate: &Candidate,
    pin: &str,
    policy: PlatformPolicy,
) -> Result<Option<registry_image::ManifestProof>, CandidateError> {
    let path = manifest_path(candidate, pin, policy);
    reject_aliased_state(
        path.parent()
            .ok_or_else(|| refused("Image proof parent is missing."))?,
    )?;
    match fs::symlink_metadata(&path) {
        Ok(_) => state::read_bounded(&path, registry_image::MANIFEST_PROOF_LIMIT).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(state::io(error)),
    }
}

pub(super) fn publish_proof(
    candidate: &Candidate,
    pin: &str,
    platform: PlatformPolicy,
    proof: &registry_image::ManifestProof,
) -> Result<(), CandidateError> {
    let path = manifest_path(candidate, pin, platform);
    let parent = path
        .parent()
        .ok_or_else(|| refused("Image proof parent is missing."))?;
    let lock = lifecycle::startup_lease(parent, lifecycle::STARTUP_LEASE_WAIT)?;
    let pending = path.with_extension("pending");
    match fs::symlink_metadata(&pending) {
        Ok(metadata)
            if metadata.is_file()
                && metadata.uid() == current_uid()
                && metadata.nlink() == 1
                && metadata.mode() & 0o077 == 0 =>
        {
            lock.verify_path(parent)?;
            fs::remove_file(pending).map_err(state::io)?;
        }
        Ok(_) => {
            let name = pending.file_name().unwrap().to_string_lossy();
            let location = format!("artifacts/image-proofs/{name}");
            return Err(CandidateError::new(
                "image_proof_pending",
                format!("Unsafe pending image proof at {location} was left in place."),
            )
            .with_state_component(&location));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(state::io(error)),
    }
    if path.try_exists().map_err(state::io)? {
        return Ok(());
    }
    state::write_before_rename(&path, proof, &|| lock.verify_path(parent))
}

fn check_registry_config(
    receipt: &CacheReceipt,
    selected: ImagePlatform,
    config: &str,
) -> Result<(), CandidateError> {
    if receipt.platform != selected || receipt.image_id != config {
        return Err(refused(
            "Cached image differs from the verified registry configuration.",
        ));
    }
    Ok(())
}

/// Resolve tags on every call, reuse their exact immutable archive when available,
/// Select a tag resolution, reuse its exact immutable archive when available,
/// and validate/import via the owned guest's existing loader. The engine must already
/// be running before acquisition. A cache miss acquires at most the policy's per-image
/// budget and the cache's remaining budget (at most 64 archives); an image whose
/// manifest exceeds that refuses before any layer transfer. At 64 archives, an
/// online miss can retire the oldest archive unreferenced by retained graph state. Runtime ownership is checked again by the loader after
/// network work.
pub fn ensure(
    candidate: &Candidate,
    reference: &str,
    policy: &ImagePolicy,
) -> Result<EnsuredImage, CandidateError> {
    ensure_with(candidate, reference, policy, PlatformPolicy::Native)
}

/// [`ensure`] under an explicit platform policy. `Native` is the default and admits only
/// Linux arm64. An opted-in policy may select Linux amd64, which is cached separately and
/// imported only into a pool booted with x86_64 translation
/// (`image_load::load_cached_reporting_upload`).
pub fn ensure_with(
    candidate: &Candidate,
    reference: &str,
    policy: &ImagePolicy,
    platform: PlatformPolicy,
) -> Result<EnsuredImage, CandidateError> {
    let fence = super::image_build::wait_for_image_fence(candidate, policy)?;
    let cache = ImageCache::default();
    let result = timed_acquire(
        Step::ImageEnsure,
        candidate,
        reference,
        policy,
        platform,
        true,
        (&cache, None, None),
    )?;
    drop(fence);
    if cache
        .imported_any
        .load(std::sync::atomic::Ordering::Acquire)
    {
        let _ = lifecycle::reclaim_after_cold_phase_if_idle(candidate);
    }
    Ok(result)
}

/// [`ensure_with`] for a caller that asked to be told when the image's archive is
/// downloaded (`runtime ensure-image ... --json --report-download`, HACK-3032). Just
/// before the registry download of an archive starts it writes
/// `hack.image-wait:working <pinned reference>` to stderr, and
/// `hack.image-wait:finished <pinned reference>` when that download ends, whatever its
/// result. An image that is loaded in the guest, or whose archive the host already
/// holds, writes nothing, and so does a request that fails before it selects an archive.
pub fn ensure_reporting_download(
    candidate: &Candidate,
    reference: &str,
    policy: &ImagePolicy,
    platform: PlatformPolicy,
) -> Result<EnsuredImage, CandidateError> {
    let fence = super::image_build::wait_for_image_fence(candidate, policy)?;
    let cache = ImageCache {
        download_report: Some(Box::new(|working: bool, reference: &str| {
            let state = if working { "working" } else { "finished" };
            eprintln!("hack.image-wait:{state} {reference}");
        })),
        ..ImageCache::default()
    };
    let result = timed_acquire(
        Step::ImageEnsure,
        candidate,
        reference,
        policy,
        platform,
        true,
        (&cache, None, None),
    )?;
    drop(fence);
    if cache
        .imported_any
        .load(std::sync::atomic::Ordering::Acquire)
    {
        let _ = lifecycle::reclaim_after_cold_phase_if_idle(candidate);
    }
    Ok(result)
}

type ImageBatchEntry = (usize, Result<EnsuredImage, CandidateError>, u64);

/// Shares one read-only engine `Observer` and `/version` preflight across a batch
/// of `ensure_batch` jobs. Every image lookup still re-verifies guest identity
/// before and after the request inside `Observer::image`.
struct BatchObserver<'a> {
    observer: Mutex<Option<std::sync::Arc<engine::Observer<'a>>>>,
}

impl<'a> BatchObserver<'a> {
    fn new() -> Self {
        Self {
            observer: Mutex::new(None),
        }
    }

    fn get_or_connect(
        &self,
        candidate: &'a Candidate,
    ) -> Result<std::sync::Arc<engine::Observer<'a>>, CandidateError> {
        let mut slot = self.observer.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = slot.as_ref() {
            return Ok(std::sync::Arc::clone(existing));
        }
        let connected = std::sync::Arc::new(connect_observer(candidate)?);
        *slot = Some(std::sync::Arc::clone(&connected));
        Ok(connected)
    }
}

fn connect_observer(candidate: &Candidate) -> Result<engine::Observer<'_>, CandidateError> {
    measure(
        Step::ImageEnginePreflight,
        None,
        |_| -> Result<_, CandidateError> {
            let observer = engine::Observer::connect(candidate)?;
            observer.info()?;
            Ok(observer)
        },
    )
}

/// Distinct references can prepare archives together. Only the existing loader imports.
pub fn ensure_batch(
    candidate: &Candidate,
    jobs: &[(String, PlatformPolicy)],
    policy: &ImagePolicy,
) -> Result<Vec<ImageBatchEntry>, CandidateError> {
    let fence = super::image_build::wait_for_image_fence(candidate, policy)?;
    let cache = ImageCache::default();
    let observer = BatchObserver::new();
    let queue = std::sync::atomic::AtomicUsize::new(0);
    let finished = Mutex::new(Vec::with_capacity(jobs.len()));
    std::thread::scope(|scope| {
        for _ in 0..IMAGE_WORKERS.min(jobs.len()) {
            scope.spawn(|| {
                loop {
                    let index = queue.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((reference, platform)) = jobs.get(index) else {
                        break;
                    };
                    let report =
                        std::env::var("HACK_INTERNAL_REPORT_IMAGE_WAIT").as_deref() == Ok("batch");
                    if report {
                        eprintln!("hack.image-wait:working {index}");
                    }
                    let started = std::time::Instant::now();
                    let result = timed_acquire(
                        Step::ImageEnsure,
                        candidate,
                        reference,
                        policy,
                        *platform,
                        true,
                        (&cache, Some(&observer), Some(index)),
                    );
                    if report {
                        eprintln!("hack.image-wait:finished {index}");
                    }
                    finished.lock().unwrap().push((
                        index,
                        result,
                        started.elapsed().as_millis() as u64,
                    ));
                }
            });
        }
    });
    drop(observer);
    drop(fence);
    if cache
        .imported_any
        .load(std::sync::atomic::Ordering::Acquire)
    {
        let _ = lifecycle::reclaim_after_cold_phase_if_idle(candidate);
    }
    Ok(finished.into_inner().unwrap())
}

/// Outcome of the warm-only `image.ensure_warm` service fast path.
pub enum WarmEnsureOutcome<T> {
    Verified(T),
    NeedsFullEnsure,
}

/// Verify a batch of already-loaded images in-process via the cached engine observer
/// without touching registries, archive downloads, or image imports. Returns
/// [`WarmEnsureOutcome::NeedsFullEnsure`] if any image is uncached, missing in the
/// guest engine, expired, or requires refresh/archive work.
pub fn ensure_batch_warm(
    candidate: &Candidate,
    jobs: &[(String, PlatformPolicy)],
    policy: &ImagePolicy,
) -> Result<WarmEnsureOutcome<Vec<ImageBatchEntry>>, CandidateError> {
    if policy.tag_mode == ImageTagMode::Refresh {
        return Ok(WarmEnsureOutcome::NeedsFullEnsure);
    }
    if jobs.is_empty() {
        return Ok(WarmEnsureOutcome::Verified(Vec::new()));
    }
    if !candidate
        .state_root
        .join("run/smolvm/owner.json")
        .try_exists()
        .unwrap_or(false)
    {
        return Ok(WarmEnsureOutcome::NeedsFullEnsure);
    }
    let Ok(Some(_fence)) = super::image_build::try_image_fence(candidate) else {
        return Ok(WarmEnsureOutcome::NeedsFullEnsure);
    };
    let Ok(observer) = connect_observer(candidate) else {
        return Ok(WarmEnsureOutcome::NeedsFullEnsure);
    };
    let mut results = Vec::with_capacity(jobs.len());
    for (index, (reference, platform)) in jobs.iter().enumerate() {
        let started = std::time::Instant::now();
        match ensure_one_warm(candidate, reference, policy, *platform, &observer) {
            Ok(WarmEnsureOutcome::Verified(image)) => {
                results.push((index, Ok(image), started.elapsed().as_millis() as u64));
            }
            Ok(WarmEnsureOutcome::NeedsFullEnsure) | Err(_) => {
                return Ok(WarmEnsureOutcome::NeedsFullEnsure);
            }
        }
    }
    Ok(WarmEnsureOutcome::Verified(results))
}

/// Single-image variant of [`ensure_batch_warm`] for `runtime ensure-image`.
pub fn ensure_warm(
    candidate: &Candidate,
    reference: &str,
    policy: &ImagePolicy,
    platform: PlatformPolicy,
) -> Result<WarmEnsureOutcome<EnsuredImage>, CandidateError> {
    match ensure_batch_warm(candidate, &[(reference.to_owned(), platform)], policy)? {
        WarmEnsureOutcome::NeedsFullEnsure => Ok(WarmEnsureOutcome::NeedsFullEnsure),
        WarmEnsureOutcome::Verified(mut entries) => {
            if let Some((_, Ok(image), _)) = entries.pop() {
                Ok(WarmEnsureOutcome::Verified(image))
            } else {
                Ok(WarmEnsureOutcome::NeedsFullEnsure)
            }
        }
    }
}

fn ensure_one_warm(
    candidate: &Candidate,
    reference: &str,
    policy: &ImagePolicy,
    requested_platform: PlatformPolicy,
    observer: &engine::Observer<'_>,
) -> Result<WarmEnsureOutcome<EnsuredImage>, CandidateError> {
    let content_id = reference.strip_prefix("sha256:").is_some_and(hex);
    if reference.contains('@') {
        registry_image::pinned(reference, policy)?;
    } else if !content_id {
        registry_image::tagged(reference, policy)?;
    }
    if content_id {
        let Ok(actual) = observer.image(reference) else {
            return Ok(WarmEnsureOutcome::NeedsFullEnsure);
        };
        let Some(selected) = requested_platform.candidates().iter().find(|selected| {
            actual["Id"] == reference
                && actual["Os"] == "linux"
                && actual["Architecture"] == selected.architecture()
                && (!selected.emulated() || observer.guest().amd64_emulation())
        }) else {
            return Ok(WarmEnsureOutcome::NeedsFullEnsure);
        };
        if policy.build_deadline.is_none()
            && !image_tag_store::is_service_image_protected(candidate, reference)?
        {
            return Ok(WarmEnsureOutcome::NeedsFullEnsure);
        }
        return Ok(WarmEnsureOutcome::Verified(EnsuredImage {
            pinned_reference: reference.to_owned(),
            image_id: reference.to_owned(),
            archive_sha256: None,
            archive_reused: false,
            tag_resolution: None,
            phase: "content-id-verified",
            platform: *selected,
        }));
    }
    let Some(WarmIdentity {
        tag,
        pinned,
        selected,
        config,
    }) = warm_identity(candidate, reference, policy, requested_platform)?
    else {
        return Ok(WarmEnsureOutcome::NeedsFullEnsure);
    };
    if !image_load::observe_image(observer, &config, selected)? {
        return Ok(WarmEnsureOutcome::NeedsFullEnsure);
    }
    let receipt_path = candidate
        .state_root
        .join("artifacts/images")
        .join(entry_key(&pinned, selected))
        .join("receipt.json");
    let archive_sha256 = read_receipt(&receipt_path)
        .ok()
        .filter(|receipt| {
            receipt.validate(candidate, &pinned).is_ok()
                && receipt.platform == selected
                && receipt.image_id == config
        })
        .map(|receipt| receipt.archive_sha256);
    if policy.build_deadline.is_none()
        && reference.contains('@')
        && !image_tag_store::is_service_image_protected(candidate, &config)?
    {
        return Ok(WarmEnsureOutcome::NeedsFullEnsure);
    }
    Ok(WarmEnsureOutcome::Verified(EnsuredImage {
        pinned_reference: pinned,
        image_id: config,
        archive_sha256,
        archive_reused: false,
        tag_resolution: tag.map(|tag| EnsuredTag {
            reference: tag.record.reference,
            registry: tag.record.registry,
            source_digest: tag.source_digest,
            resolved_at_unix_seconds: tag.resolved_at_unix_seconds,
            source: tag.source,
            fallback_reason: tag.fallback_reason,
        }),
        phase: "content-id-verified",
        platform: selected,
    }))
}

pub use super::image_tag_store::{present as present_tags, status as tag_status};

struct WarmIdentity {
    tag: Option<image_tag_store::TagResolution>,
    pinned: String,
    selected: ImagePlatform,
    config: String,
}

// A tag is only a selector. Both backends require the config proved by the
// recorded registry manifest and the current tag TTL, platform and pull mode.
fn warm_identity(
    candidate: &Candidate,
    reference: &str,
    policy: &ImagePolicy,
    requested_platform: PlatformPolicy,
) -> Result<Option<WarmIdentity>, CandidateError> {
    let tag = if reference.contains('@') {
        None
    } else {
        match image_tag_store::resolve_warm(candidate, reference, policy, requested_platform)? {
            Some(tag) => Some(tag),
            None => return Ok(None),
        }
    };
    let pinned = match &tag {
        Some(tag) => tag.pinned_reference.clone(),
        None => registry_image::pinned(reference, policy)?.canonical(),
    };
    let proof_policy = tag
        .as_ref()
        .map_or(requested_platform, |tag| tag.proof_policy);
    let Some(proof) = recorded_proof(candidate, &pinned, proof_policy)? else {
        return Ok(None);
    };
    let (selected, config) = proof.verified_config(&pinned, requested_platform)?;
    if let Some(tag) = &tag
        && (selected != tag.platform || config != tag.image_id)
    {
        return Ok(None);
    }
    Ok(Some(WarmIdentity {
        tag,
        pinned,
        selected,
        config,
    }))
}

/// Reuse a direct projection only for the exact config proved by the registry.
/// On a miss, resolve, download and validate through the same cache as `pull`.
pub(super) fn direct_image(
    candidate: &Candidate,
    reference: &str,
    policy: &ImagePolicy,
    platform: ImagePlatform,
    present: impl FnOnce(&str) -> Result<bool, CandidateError>,
    import: ArchiveConsumer,
) -> Result<String, CandidateError> {
    // A direct guest runs its own CPU's images without translation. Admit
    // exactly that platform, and never substitute another published one.
    let selected = PlatformPolicy::exact(platform);
    if let Some(identity) = warm_identity(candidate, reference, policy, selected)?
        && present(&identity.config)?
    {
        return Ok(identity.config);
    }
    let cache = ImageCache {
        direct_import: Some(import),
        ..ImageCache::default()
    };
    Ok(timed_acquire(
        Step::ImageCache,
        candidate,
        reference,
        policy,
        selected,
        false,
        (&cache, None, None),
    )?
    .image_id)
}

/// Resolve and verify an archive for `hack pull` without requiring a running guest.
pub fn cache(
    candidate: &Candidate,
    reference: &str,
    policy: &ImagePolicy,
    platform: PlatformPolicy,
) -> Result<EnsuredImage, CandidateError> {
    timed_acquire(
        Step::ImageCache,
        candidate,
        reference,
        policy,
        platform,
        false,
        (&ImageCache::default(), None, None),
    )
}

fn timed_acquire<'a>(
    step: Step,
    candidate: &'a Candidate,
    reference: &str,
    policy: &ImagePolicy,
    platform: PlatformPolicy,
    import: bool,
    (cache, shared_observer, index): (&ImageCache, Option<&BatchObserver<'a>>, Option<usize>),
) -> Result<EnsuredImage, CandidateError> {
    measure_attributed(step, None, |_, attrs| {
        let (result, count) = registry_image::count_requests(|| {
            acquire_for_use(
                candidate,
                reference,
                policy,
                platform,
                import,
                cache,
                shared_observer,
            )
        });
        attrs.registry_requests = Some(count);
        attrs.image_index = index.map(|index| index as u64);
        let image = result?;
        if import
            && policy.build_deadline.is_none()
            && (reference.contains('@') || reference.starts_with("sha256:"))
        {
            image_tag_store::protect_service_image(candidate, &image.image_id)?;
        }
        Ok(image)
    })
}

fn acquire_for_use<'a>(
    candidate: &'a Candidate,
    reference: &str,
    policy: &ImagePolicy,
    platform: PlatformPolicy,
    import: bool,
    cache: &ImageCache,
    shared_observer: Option<&BatchObserver<'a>>,
) -> Result<EnsuredImage, CandidateError> {
    let content_id = reference.strip_prefix("sha256:").is_some_and(hex);
    if content_id && !import {
        return Err(refused("A local image ID requires live guest observation."));
    }
    // Validate input, including registry admission, before touching runtime state; tags
    // are resolved after the engine preflight, and pinned references never make a
    // mutable resolution call.
    if reference.contains('@') {
        registry_image::pinned(reference, policy)?;
    } else if !content_id {
        registry_image::tagged(reference, policy)?;
    }
    let observer = if import {
        Some(match shared_observer {
            Some(shared) => shared.get_or_connect(candidate)?,
            None => std::sync::Arc::new(connect_observer(candidate)?),
        })
    } else {
        None
    };
    if let Some(observer) = observer.as_deref().filter(|_| content_id) {
        let actual = observer.image(reference)?;
        let selected = platform
            .candidates()
            .iter()
            .find(|selected| {
                actual["Id"] == reference
                    && actual["Os"] == "linux"
                    && actual["Architecture"] == selected.architecture()
                    && (!selected.emulated() || observer.guest().amd64_emulation())
            })
            .ok_or_else(|| refused("Loaded image identity or architecture differs."))?;
        return Ok(EnsuredImage {
            pinned_reference: reference.to_owned(),
            image_id: reference.to_owned(),
            archive_sha256: None,
            archive_reused: false,
            tag_resolution: None,
            phase: "content-id-verified",
            platform: *selected,
        });
    }
    let mut tag = if reference.contains('@') {
        None
    } else {
        Some(image_tag_store::resolve(
            candidate,
            reference,
            policy,
            platform,
            observer.as_deref(),
        )?)
    };
    let previous = tag.as_mut().and_then(|tag| tag.previous_loaded.take());
    let result = acquire_selection(
        candidate,
        reference,
        policy,
        platform,
        observer.as_deref(),
        cache,
        tag,
    );
    match (result, previous) {
        (Err(error), Some(mut previous)) if error.code.starts_with("registry_") => {
            previous.fallback_reason = Some(image_tag_store::fallback_reason(&error));
            acquire_selection(
                candidate,
                reference,
                policy,
                platform,
                observer.as_deref(),
                cache,
                Some(*previous),
            )
        }
        (result, _) => result,
    }
}

fn acquire_selection(
    candidate: &Candidate,
    reference: &str,
    policy: &ImagePolicy,
    platform: PlatformPolicy,
    observer: Option<&engine::Observer<'_>>,
    cache: &ImageCache,
    mut tag: Option<image_tag_store::TagResolution>,
) -> Result<EnsuredImage, CandidateError> {
    let verify = |selection: Option<&image_tag_store::TagResolution>| {
        confirm_selection(
            candidate,
            reference,
            policy,
            platform,
            observer,
            (cache, None),
            selection,
        )
    };
    // A host-only pull also needs the tag for the first offline start.
    // Publish it under the tag lock only after the archive (and, when
    // requested, the guest load or Direct import) has been verified.
    let mut ensured = match tag.as_mut() {
        Some(tag) => tag.confirm(|current| verify(Some(current)))?,
        None => verify(None)?,
    };
    if observer.is_none() {
        ensured.phase = "archive-verified";
    }
    ensured.tag_resolution = tag.map(|tag| EnsuredTag {
        reference: tag.record.reference,
        registry: tag.record.registry,
        source_digest: tag.source_digest,
        resolved_at_unix_seconds: tag.resolved_at_unix_seconds,
        source: tag.source,
        fallback_reason: tag.fallback_reason,
    });
    Ok(ensured)
}

/// Retain an immutable build input under an already-held idle provider lease.
pub(super) fn retain_build_image(
    candidate: &Candidate,
    pin: &str,
    policy: &ImagePolicy,
    engine: &engine::Engine<'_>,
) -> Result<EnsuredImage, CandidateError> {
    let observer = engine::Observer::connect(candidate)?;
    confirm_selection(
        candidate,
        pin,
        policy,
        PlatformPolicy::Native,
        Some(&observer),
        (&ImageCache::default(), Some(engine)),
        None,
    )
}

fn prevalidated_matches_cached_file(
    path: &Path,
    receipt: &CacheReceipt,
    policy: &ImagePolicy,
    prevalidated: Option<&image_load::Validated>,
) -> bool {
    prevalidated.is_some_and(|validated| {
        fs::symlink_metadata(path).is_ok_and(|metadata| {
            metadata.is_file()
                && validated.matches(
                    &receipt.archive_sha256,
                    &receipt.image_id,
                    receipt.platform,
                    policy.archive_limit,
                    policy.expanded_limit,
                    metadata.len(),
                )
        })
    })
}

fn confirm_selection(
    candidate: &Candidate,
    reference: &str,
    policy: &ImagePolicy,
    platform: PlatformPolicy,
    observer: Option<&engine::Observer<'_>>,
    (cache, existing_engine): (&ImageCache, Option<&engine::Engine<'_>>),
    tag: Option<&image_tag_store::TagResolution>,
) -> Result<EnsuredImage, CandidateError> {
    let requested_platform = platform;
    let (pinned, platform) = match &tag {
        Some(tag) => (
            tag.pinned_reference.clone(),
            PlatformPolicy::exact(tag.platform),
        ),
        None => (
            registry_image::pinned(reference, policy)?.canonical(),
            platform,
        ),
    };
    let offline = policy.tag_mode == ImageTagMode::Offline
        || tag
            .as_ref()
            .is_some_and(|tag| tag.source == TagSource::Offline);
    let no_archive = || {
        CandidateError::new(
            "image_archive_offline_missing",
            "Registry unavailable and the selected immutable image archive is unavailable locally.",
        )
    };
    let proof_policy = tag
        .as_ref()
        .map_or(requested_platform, |tag| tag.proof_policy);
    let recorded = recorded_proof(candidate, &pinned, proof_policy)?;
    let selection = recorded
        .as_ref()
        .map(|proof| {
            measure(Step::ImagePinVerify, None, |_| {
                proof.verified_config(&pinned, requested_platform)
            })
        })
        .transpose()?;
    if let Some(tag) = &tag
        && !selection
            .as_ref()
            .is_some_and(|(selected, config)| *selected == tag.platform && *config == tag.image_id)
    {
        return Err(refused(
            "The recorded tag differs from its digest-bound registry metadata.",
        ));
    }
    let platform = selection
        .as_ref()
        .map_or(platform, |(selected, _)| PlatformPolicy::exact(*selected));
    let guest_hit = match (observer, &selection) {
        (Some(observer), Some((selected, config))) => {
            image_load::observe_image(observer, config, *selected)?
        }
        _ => false,
    };
    let acquired_proof = std::cell::RefCell::new(None);
    let acquired_validated = std::cell::RefCell::new(None);
    let ensured = if let Some((selected, config)) = selection.as_ref().filter(|_| guest_hit) {
        let receipt_path = candidate
            .state_root
            .join("artifacts/images")
            .join(entry_key(&pinned, *selected))
            .join("receipt.json");
        let archive_sha256 = read_receipt(&receipt_path)
            .ok()
            .filter(|receipt| {
                receipt.validate(candidate, &pinned).is_ok()
                    && receipt.platform == *selected
                    && receipt.image_id == *config
            })
            .map(|receipt| receipt.archive_sha256);
        EnsuredImage {
            pinned_reference: pinned.clone(),
            image_id: config.clone(),
            archive_sha256,
            archive_reused: false,
            tag_resolution: None,
            phase: "content-id-verified",
            platform: *selected,
        }
    } else {
        if offline && observer.is_some() {
            return Err(no_archive());
        }
        ensure_pinned_coordinated(
            (candidate, cache),
            &pinned,
            policy,
            platform,
            |reference, platform| {
                if offline || existing_engine.is_some() {
                    return Err(no_archive());
                }
                registry_image::pinned_platform(reference, policy, platform)
            },
            |reference, path, platform, limit| {
                if offline || existing_engine.is_some() {
                    return Err(no_archive());
                }
                let mut acquired = registry_image::acquire_with_disk_admission(
                    reference,
                    path,
                    policy,
                    limit,
                    platform,
                    |needed| cache.reserve_disk(needed, || disk_available(path.parent().unwrap())),
                )?;
                *acquired_proof.borrow_mut() = acquired.proof.take();
                *acquired_validated.borrow_mut() = acquired.validated.take();
                Ok(acquired)
            },
            |candidate, path, receipt, reused| {
                let prevalidated = (!reused)
                    .then(|| acquired_validated.borrow_mut().take())
                    .flatten();
                let config = || {
                    if let Some((selected, config)) = &selection {
                        check_registry_config(receipt, *selected, config)?;
                        return Ok(config.clone());
                    }
                    if offline || existing_engine.is_some() {
                        return Err(no_archive());
                    }
                    let proof = match acquired_proof.borrow_mut().take() {
                        Some(proof) => proof,
                        None => measure(Step::ImagePinVerify, None, |_| {
                            registry_image::resolve_pinned(
                                &receipt.reference,
                                policy,
                                requested_platform,
                            )
                            .map(|resolved| resolved.proof)
                        })?,
                    };
                    let (selected, config) =
                        proof.verified_config(&receipt.reference, requested_platform)?;
                    check_registry_config(receipt, selected, &config)?;
                    publish_proof(candidate, &receipt.reference, requested_platform, &proof)?;
                    Ok(config)
                };
                let Some(observer) = observer else {
                    config()?;
                    #[cfg(test)]
                    run_before_cache_confirm_fault(path);
                    if prevalidated_matches_cached_file(
                        path,
                        receipt,
                        policy,
                        prevalidated.as_ref(),
                    ) {
                        image_load::verify_owned_file_digest(
                            path,
                            &receipt.archive_sha256,
                            receipt.archive_bytes,
                            None,
                            policy,
                        )?;
                    } else {
                        image_load::validate_file_for(
                            path,
                            &receipt.archive_sha256,
                            &receipt.image_id,
                            policy,
                            receipt.platform,
                        )?;
                    }
                    if let Some(import) = &cache.direct_import {
                        import(path, &receipt.image_id)?;
                    }
                    return Ok(());
                };
                let archive = image_load::CachedArchive {
                    path,
                    sha: &receipt.archive_sha256,
                    image: &receipt.image_id,
                    bytes: receipt.archive_bytes,
                    pin: &receipt.reference,
                    platform: receipt.platform,
                    recorded_config: selection.as_ref().map(|(_, config)| config.as_str()),
                    require_present: offline,
                    prevalidated,
                };
                let outcome = image_load::load_cached_reporting_upload(
                    candidate,
                    &archive,
                    policy,
                    (observer, existing_engine),
                    config,
                )?;
                if outcome.uploaded {
                    cache
                        .imported_any
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                Ok(())
            },
        )?
    };
    Ok(ensured)
}
/// [`ensure_pinned_coordinated`] for a cache that must never need to resolve the published
/// platform: every case it covers has its preferred entry cached, or none.
#[cfg(test)]
fn ensure_pinned(
    candidate: &Candidate,
    reference: &str,
    policy: &ImagePolicy,
    platform: PlatformPolicy,
    acquire: impl FnOnce(
        &str,
        &Path,
        PlatformPolicy,
        u64,
    ) -> Result<registry_image::AcquiredImage, CandidateError>,
    load: impl FnOnce(&Candidate, &Path, &str, &str, ImagePlatform) -> Result<(), CandidateError>,
) -> Result<EnsuredImage, CandidateError> {
    ensure_pinned_coordinated(
        (candidate, &ImageCache::default()),
        reference,
        policy,
        platform,
        |_, _| panic!("must not resolve the published platform"),
        acquire,
        |candidate, path, receipt, _| {
            load(
                candidate,
                path,
                &receipt.archive_sha256,
                &receipt.image_id,
                receipt.platform,
            )
        },
    )
}
/// Ensure one pinned reference under `platform`. `resolve` names the platform the pinned
/// image itself selects under a policy; it is consulted only when the cache holds a later
/// preference but not an earlier one.
fn ensure_pinned_coordinated(
    (candidate, coordinator): (&Candidate, &ImageCache),
    reference: &str,
    policy: &ImagePolicy,
    platform: PlatformPolicy,
    mut resolve: impl FnMut(&str, PlatformPolicy) -> Result<ImagePlatform, CandidateError>,
    acquire: impl FnOnce(
        &str,
        &Path,
        PlatformPolicy,
        u64,
    ) -> Result<registry_image::AcquiredImage, CandidateError>,
    load: impl FnOnce(&Candidate, &Path, &CacheReceipt, bool) -> Result<(), CandidateError>,
) -> Result<EnsuredImage, CandidateError> {
    let reference = canonical(reference)?;
    let root = candidate.state_root.join("artifacts/images");
    let pin = coordinator
        .pins
        .lock()
        .unwrap()
        .entry(reference.clone())
        .or_default()
        .clone();
    let _pin = pin.lock().unwrap();
    let lease = coordinator.enter(&root, policy)?;
    let mut state = lease.lock(&root)?;
    measure(Step::ImageCacheInventory, None, |_| usage(candidate, &root))?;
    // A cached entry is reused only for the platform the pinned image itself selects under
    // the policy. The first preference is published whenever its entry exists. A later
    // preference's entry (amd64 under `PreferNative`, perhaps left by an explicit `Amd64`
    // acquisition) does not show the earlier one is absent, so the published platform is
    // resolved first; a published arm64 image is then acquired natively instead.
    let mut platform = platform;
    let mut existing = None;
    for (preference, candidate_platform) in platform.candidates().iter().enumerate() {
        let dir = root.join(entry_key(&reference, *candidate_platform));
        if !dir.try_exists().map_err(state::io)? {
            continue;
        }
        if preference > 0 {
            let published = resolve(&reference, platform)?;
            if !platform.candidates().contains(&published) {
                return Err(refused(
                    "Resolved image platform is outside the requested platform policy.",
                ));
            }
            if published != *candidate_platform {
                platform = PlatformPolicy::exact(published);
                break;
            }
        }
        existing = Some((dir, *candidate_platform));
        break;
    }
    let reused = existing.is_some();
    let (dir, receipt, reader) = if let Some((dir, entry_platform)) = existing {
        let receipt = inspect_entry(candidate, &dir, &reference, entry_platform)?;
        let reader = lock_archive_for_load(&dir)?;
        drop(state);
        (dir, receipt, reader)
    } else {
        // Bound concurrently staged downloads independently of committed
        // inventory. Their final sizes are known only after verification.
        let limit = policy.archive_limit.min(policy.cache_limit);
        while policy.cache_limit.saturating_sub(state.staging_reserved) < limit {
            state = coordinator.changed.wait(state).unwrap();
        }
        let staging = create_staging(&root, &reference)?;
        state.staging_reserved += limit;
        let reservation = Reservation {
            cache: coordinator,
            bytes: limit,
            path: staging,
        };
        drop(state);
        let dir = &reservation.path;
        // A cache that reports is an `ensure-image` request's: its acquisition is a
        // registry download (an offline request returned before this call).
        let acquired = {
            let _download = DownloadReport::begin(coordinator, &reference);
            acquire(&reference, &dir.join("image.tar"), platform, limit)
        }?;
        if !platform.candidates().contains(&acquired.platform) {
            return Err(refused(
                "Acquired image platform is outside the requested platform policy.",
            ));
        }
        let (_, pin) = registry_image::pinned_syntax(&reference)?;
        if acquired.source_digest != pin.as_str() || acquired.archive_bytes > limit {
            return Err(refused(
                "Acquired image does not match the requested immutable reference.",
            ));
        }
        let receipt = CacheReceipt {
            version: 1,
            checkout: candidate.checkout.clone(),
            reference: reference.clone(),
            archive_sha256: acquired.archive_sha256,
            image_id: acquired.image_id,
            archive_bytes: acquired.archive_bytes,
            platform: acquired.platform,
        };
        receipt.validate(candidate, &reference)?;
        if archive_size(&dir.join("image.tar"))? != receipt.archive_bytes {
            return Err(refused("New archive differs from its acquisition receipt."));
        }
        state::write(&dir.join("receipt.json"), &receipt)?;
        inspect_entry(candidate, dir, &reference, acquired.platform)?;
        let state = lease.lock(&root)?;
        let target = root.join(entry_key(&reference, acquired.platform));
        if target.try_exists().map_err(state::io)? {
            return Err(refused(
                "Conflicting image cache entry; no entry was adopted or removed.",
            ));
        }
        make_archive_room(
            candidate,
            &root,
            receipt.archive_bytes,
            policy.cache_limit,
            || {
                super::direct_vmm::DirectVmmRuntime::resolve(candidate)
                    .ok()
                    .map(|runtime| runtime.image_store().maintenance())
            },
        )?;
        fs::rename(dir, &target).map_err(state::io)?;
        fs::File::open(&root)
            .and_then(|dir| dir.sync_all())
            .map_err(state::io)?;
        let reader = lock_archive_for_load(&target)?;
        drop(state);
        drop(reservation);
        (target, receipt, reader)
    };
    drop(lease);
    let _import = coordinator.importer.lock().unwrap();
    load(candidate, &dir.join("image.tar"), &receipt, reused)?;
    // Make a successful cache hit recent before releasing its shared lock.
    if reused {
        let _ = reader.set_modified(std::time::SystemTime::now());
    }
    Ok(EnsuredImage {
        pinned_reference: reference,
        image_id: receipt.image_id,
        archive_sha256: Some(receipt.archive_sha256),
        archive_reused: reused,
        tag_resolution: None,
        phase: "content-id-verified",
        platform: receipt.platform,
    })
}

#[cfg(test)]
type PathFault = Box<dyn FnMut(&Path)>;

#[cfg(test)]
std::thread_local! {
    static BEFORE_CACHE_CONFIRM_FAULT: std::cell::RefCell<Option<PathFault>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn with_before_cache_confirm_fault<T>(
    fault: impl FnMut(&Path) + 'static,
    run: impl FnOnce() -> T,
) -> T {
    struct Reset(Option<PathFault>);
    impl Drop for Reset {
        fn drop(&mut self) {
            BEFORE_CACHE_CONFIRM_FAULT.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let previous =
        BEFORE_CACHE_CONFIRM_FAULT.with(|slot| slot.borrow_mut().replace(Box::new(fault)));
    let _reset = Reset(previous);
    run()
}

#[cfg(test)]
fn run_before_cache_confirm_fault(path: &Path) {
    BEFORE_CACHE_CONFIRM_FAULT.with(|slot| {
        if let Some(fault) = slot.borrow_mut().as_mut() {
            fault(path);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        os::unix::fs::PermissionsExt,
        sync::atomic::{AtomicU64, Ordering},
    };
    struct Fixture(PathBuf, Candidate);
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "hkg-image-ensure-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            let candidate = Candidate::discover(&root).unwrap();
            Self(root, candidate)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    fn pin(n: usize) -> String {
        format!("docker.io/fixture/image@sha256:{n:064x}")
    }
    fn acquire(
        reference: &str,
        path: &Path,
        platform: PlatformPolicy,
        _limit: u64,
    ) -> Result<registry_image::AcquiredImage, CandidateError> {
        fs::write(path, b"fixture").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        Ok(registry_image::AcquiredImage {
            proof: None,
            validated: None,
            source_digest: registry_image::pinned_syntax(reference)?.1,
            manifest_digest: format!("sha256:{}", "b".repeat(64)),
            image_id: format!("sha256:{}", "c".repeat(64)),
            archive_sha256: key("fixture"),
            archive_bytes: 7,
            platform: platform.candidates()[0],
        })
    }
    #[test]
    fn ensure_waits_out_reclaim_without_taking_the_provider_lease() {
        let f = Fixture::new();
        let candidate = &f.1;
        let exclusive = super::super::image_build::image_fence(candidate, libc::LOCK_EX).unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let result = ensure(candidate, "invalid reference", &ImagePolicy::default());
                send.send(result.unwrap_err().code).unwrap();
            });
            assert!(matches!(
                receive.recv_timeout(std::time::Duration::from_millis(150)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ));
            let provider = state::Lock::acquire(&candidate.state_root.join("run/smolvm")).unwrap();
            drop(exclusive);
            assert_eq!(
                receive
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap(),
                "registry_image"
            );
            drop(provider);
        });
    }

    #[test]
    fn disk_budget_waits_for_the_current_fetch_and_refuses_an_oversized_archive() {
        let cache = ImageCache::default();
        let first = cache.reserve_disk(7, || Ok(10)).unwrap();
        std::thread::scope(|scope| {
            let (started, waiting) = std::sync::mpsc::channel();
            let cache = &cache;
            let second = scope.spawn(move || {
                cache
                    .reserve_disk(7, || {
                        let _ = started.send(());
                        Ok(10)
                    })
                    .unwrap()
            });
            waiting
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap();
            assert!(!second.is_finished());
            drop(first);
            drop(second.join().unwrap());
        });
        let error = cache.reserve_disk(11, || Ok(10)).err().unwrap();
        assert_eq!(error.code, "image_disk_space");
    }

    #[test]
    #[ignore = "subprocess fixture"]
    fn stopped_proof_writer() {
        let file = PathBuf::from(std::env::var_os("HACK_TEST_PENDING_IMAGE_PROOF").unwrap());
        let _lock = state::Lock::acquire(file.parent().unwrap()).unwrap();
        let proof = registry_image::test_manifest_resolution().proof;
        state::write_before_rename(&file, &proof, &|| {
            fs::write(file.with_extension("synced"), b"ready").unwrap();
            loop {
                std::thread::park();
            }
        })
        .unwrap();
    }

    #[test]
    fn killed_proof_writer_can_be_replaced_after_pending_sync() {
        let f = Fixture::new();
        let path = manifest_path(&f.1, &pin(1), PlatformPolicy::Native);
        let mut child = super::super::process::spawn_child(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "provider::image_ensure::tests::stopped_proof_writer",
                ])
                .env("HACK_TEST_PENDING_IMAGE_PROOF", &path)
                .stdout(std::process::Stdio::null()),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !path.with_extension("synced").exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(path.with_extension("synced").exists());
        assert!(path.with_extension("pending").exists());
        assert!(!path.exists());
        publish_proof(
            &f.1,
            &pin(1),
            PlatformPolicy::Native,
            &registry_image::test_manifest_resolution().proof,
        )
        .unwrap();
        assert!(
            recorded_proof(&f.1, &pin(1), PlatformPolicy::Native)
                .unwrap()
                .is_some()
        );
        assert!(!path.with_extension("pending").exists());
    }

    #[test]
    fn a_batch_reuses_staging_without_moving_or_deleting_stray_entries() {
        let f = Fixture::new();
        let root = f.1.state_root.join("artifacts/images");
        let staging = root.with_file_name("image-staging");
        let key_dir = staging.join(key(&pin(1)));
        let foreign = key_dir.join("foreign");
        state::private_directory(&foreign).unwrap();
        for path in [
            staging.join(".DS_Store"),
            key_dir.join(".DS_Store"),
            foreign.join(".hack-image-1-0.tmp"),
        ] {
            fs::write(path, b"stray").unwrap();
        }
        let leftover = key_dir.join(".hack-image-1-0.tmp");
        fs::write(&leftover, b"partial").unwrap();
        let attempt = key_dir.join("attempt-1-0");
        state::private_directory(&attempt).unwrap();
        fs::write(attempt.join(".hack-layer-1-0.tmp"), b"partial").unwrap();

        let cache = ImageCache::default();
        for id in [1, 2] {
            ensure_pinned_coordinated(
                (&f.1, &cache),
                &pin(id),
                &ImagePolicy::default(),
                PlatformPolicy::Native,
                |_, _| panic!("no platform lookup"),
                acquire,
                |_, _, _, _| Ok(()),
            )
            .unwrap();
        }
        assert_eq!(usage(&f.1, &root).unwrap(), (2, 14));
        for path in [
            staging.join(".DS_Store"),
            key_dir.join(".DS_Store"),
            foreign.join(".hack-image-1-0.tmp"),
        ] {
            assert_eq!(fs::read(path).unwrap(), b"stray");
        }
        assert!(!leftover.exists());
        assert!(!attempt.exists());
    }

    #[test]
    fn an_unsafe_pending_proof_names_the_preserved_entry() {
        let f = Fixture::new();
        let pending =
            manifest_path(&f.1, &pin(1), PlatformPolicy::Native).with_extension("pending");
        state::private_directory(&pending).unwrap();
        let failure = publish_proof(
            &f.1,
            &pin(1),
            PlatformPolicy::Native,
            &registry_image::test_manifest_resolution().proof,
        )
        .unwrap_err();
        assert_eq!(failure.code, "image_proof_pending");
        assert!(
            failure
                .message
                .contains(pending.file_name().unwrap().to_str().unwrap())
        );
        assert!(pending.is_dir());
    }

    #[test]
    fn next_cache_writer_recovers_staging_left_by_interrupt() {
        let f = Fixture::new();
        let root = f.1.state_root.join("artifacts/images");
        let staged = root.with_file_name("image-staging").join(key(&pin(1)));
        state::private_directory(&staged).unwrap();
        fs::write(staged.join(".hack-image-1-0.tmp"), b"fixture").unwrap();
        let coordinator = ImageCache::default();
        let _cache = coordinator.enter(&root, &ImagePolicy::default()).unwrap();
        assert!(!staged.exists());
        assert_eq!(usage(&f.1, &root).unwrap(), (0, 0));
    }

    #[test]
    fn batch_releases_the_cache_lease_when_its_last_cache_worker_finishes() {
        let f = Fixture::new();
        let root = f.1.state_root.join("artifacts/images");
        let cache = ImageCache::default();
        let policy = ImagePolicy::default();
        let first = cache.enter(&root, &policy).unwrap();
        let second = cache.enter(&root, &policy).unwrap();
        drop(first);
        assert_eq!(
            state::Lock::acquire(&root).err().unwrap().code,
            "provider_busy"
        );
        drop(second);
        // The batch can still be waiting on another tag at this point. That
        // tag's owner is now free to enter the cache from another command.
        assert!(state::Lock::acquire(&root).is_ok());
    }

    #[test]
    fn a_failed_fetch_can_settle_while_another_verified_archive_imports() {
        let f = Fixture::new();
        let cache = ImageCache::default();
        let policy = ImagePolicy::default();
        let (fetching, started) = std::sync::mpsc::channel();
        let (importing, import_started) = std::sync::mpsc::channel();
        let timeout = std::time::Duration::from_secs(5);
        std::thread::scope(|scope| {
            let candidate = &f.1;
            let cache = &cache;
            let policy = &policy;
            let first = scope.spawn(move || {
                ensure_pinned_coordinated(
                    (candidate, cache),
                    &pin(1),
                    policy,
                    PlatformPolicy::Native,
                    |_, _| panic!("no platform lookup"),
                    |reference, path, platform, limit| {
                        started.recv_timeout(timeout).unwrap();
                        acquire(reference, path, platform, limit)
                    },
                    |_, _, _, _| {
                        importing.send(()).unwrap();
                        Ok(())
                    },
                )
            });
            let second = scope.spawn(move || {
                ensure_pinned_coordinated(
                    (candidate, cache),
                    &pin(2),
                    policy,
                    PlatformPolicy::Native,
                    |_, _| panic!("no platform lookup"),
                    |_, path, _, _| {
                        fetching.send(()).unwrap();
                        import_started.recv_timeout(timeout).unwrap();
                        fs::write(path, "partial").unwrap();
                        Err(refused("fixture acquisition failed"))
                    },
                    |_, _, _, _| panic!("a failed acquisition cannot import"),
                )
            });
            assert!(first.join().unwrap().is_ok());
            assert_eq!(
                second.join().unwrap().unwrap_err().message,
                "fixture acquisition failed"
            );
        });
        let root = f.1.state_root.join("artifacts");
        assert_eq!(fs::read_dir(root.join("image-staging")).unwrap().count(), 0);
        assert_eq!(usage(&f.1, &root.join("images")).unwrap(), (1, 7));
    }

    /// HACK-3032: a request that asked for it is told when an archive download starts and
    /// ends, also when the download fails; a reused archive and a request that did not
    /// ask report nothing.
    #[test]
    fn a_download_is_reported_only_to_a_cache_that_asked_and_only_when_it_happens() {
        let f = Fixture::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let reporting = || {
            let seen = Arc::clone(&seen);
            ImageCache {
                download_report: Some(Box::new(move |working: bool, reference: &str| {
                    seen.lock().unwrap().push((working, reference.to_owned()));
                })),
                ..ImageCache::default()
            }
        };
        let ensure = |cache: &ImageCache, id: usize, fails: bool| {
            ensure_pinned_coordinated(
                (&f.1, cache),
                &pin(id),
                &ImagePolicy::default(),
                PlatformPolicy::Native,
                |_, _| panic!("no platform lookup"),
                |reference, path, platform, limit| {
                    // The start is reported before the download, the end not before it ends.
                    assert_eq!(*seen.lock().unwrap().last().unwrap(), (true, pin(id)));
                    if fails {
                        return Err(refused("fixture acquisition failed"));
                    }
                    acquire(reference, path, platform, limit)
                },
                |_, _, _, _| Ok(()),
            )
        };
        assert!(!ensure(&reporting(), 1, false).unwrap().archive_reused);
        assert_eq!(
            std::mem::take(&mut *seen.lock().unwrap()),
            [(true, pin(1)), (false, pin(1))]
        );
        // The archive is on the host now: it is loaded without a download.
        let reused = ensure_pinned_coordinated(
            (&f.1, &reporting()),
            &pin(1),
            &ImagePolicy::default(),
            PlatformPolicy::Native,
            |_, _| panic!("no platform lookup"),
            |_, _, _, _| panic!("a cached archive is not downloaded"),
            |_, _, _, _| Ok(()),
        )
        .unwrap();
        assert!(reused.archive_reused);
        assert!(seen.lock().unwrap().is_empty());
        // A download that fails is reported as started and ended.
        assert_eq!(
            ensure(&reporting(), 2, true).unwrap_err().message,
            "fixture acquisition failed"
        );
        assert_eq!(
            std::mem::take(&mut *seen.lock().unwrap()),
            [(true, pin(2)), (false, pin(2))]
        );
        // A request that did not ask is told nothing.
        ensure_pinned_coordinated(
            (&f.1, &ImageCache::default()),
            &pin(3),
            &ImagePolicy::default(),
            PlatformPolicy::Native,
            |_, _| panic!("no platform lookup"),
            acquire,
            |_, _, _, _| Ok(()),
        )
        .unwrap();
        assert!(seen.lock().unwrap().is_empty());
    }

    #[test]
    fn warm_pin_reuses_archive_but_always_invokes_existing_loader() {
        let f = Fixture::new();
        let acquired = Cell::new(0);
        let loaded = Cell::new(0);
        for warm in [false, true] {
            let result = ensure_pinned(
                &f.1,
                &pin(1),
                &ImagePolicy::default(),
                PlatformPolicy::Native,
                |reference, path, platform, limit| {
                    acquired.set(acquired.get() + 1);
                    acquire(reference, path, platform, limit)
                },
                |_, path, sha, image, _| {
                    loaded.set(loaded.get() + 1);
                    assert_eq!(fs::read(path).unwrap(), b"fixture");
                    assert_eq!(sha, key("fixture"));
                    assert_eq!(image, format!("sha256:{}", "c".repeat(64)));
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(result.archive_reused, warm);
        }
        assert_eq!(acquired.get(), 1);
        assert_eq!(loaded.get(), 2);
    }
    #[test]
    fn fresh_tag_config_must_match_the_acquisition_receipt() {
        let f = Fixture::new();
        let resolved = registry_image::test_manifest_resolution();
        let receipt = CacheReceipt {
            version: 1,
            checkout: f.1.checkout.clone(),
            reference: resolved.pinned_reference.clone(),
            archive_sha256: "a".repeat(64),
            image_id: format!("sha256:{}", "e".repeat(64)),
            archive_bytes: 7,
            platform: ImagePlatform::LinuxArm64,
        };
        let refusal =
            check_registry_config(&receipt, ImagePlatform::LinuxArm64, &resolved.image_id)
                .err()
                .unwrap();
        assert_eq!(
            refusal.message,
            "Cached image differs from the verified registry configuration."
        );
        let matching = CacheReceipt {
            image_id: resolved.image_id.clone(),
            ..receipt
        };
        check_registry_config(&matching, ImagePlatform::LinuxArm64, &resolved.image_id).unwrap();
    }

    #[test]
    fn cache_receipt_at_the_wrong_platform_address_is_rejected() {
        let f = Fixture::new();
        let reference = pin(1);
        ensure_pinned(
            &f.1,
            &reference,
            &ImagePolicy::default(),
            PlatformPolicy::Amd64,
            acquire,
            |_, _, _, _, _| Ok(()),
        )
        .unwrap();
        let root = f.1.state_root.join("artifacts/images");
        let correct = root.join(entry_key(&reference, ImagePlatform::LinuxAmd64));
        let wrong = root.join(entry_key(&reference, ImagePlatform::LinuxArm64));
        fs::rename(correct, &wrong).unwrap();
        let failure = inspect_entry(&f.1, &wrong, &reference, ImagePlatform::LinuxArm64)
            .err()
            .unwrap();
        assert_eq!(
            failure.message,
            "Image cache entry platform differs from its address."
        );
    }

    #[test]
    fn cache_count_retires_least_recently_used_unreferenced_archive_at_64() {
        let f = Fixture::new();
        let root = f.1.state_root.join("artifacts/images");
        let slot = |n| root.join(entry_key(&pin(n), ImagePlatform::LinuxArm64));
        let coordinator = ImageCache::default();
        let cache = |reference| {
            ensure_pinned_coordinated(
                (&f.1, &coordinator),
                &pin(reference),
                &ImagePolicy::default(),
                PlatformPolicy::Native,
                |_, _| unreachable!(),
                acquire,
                |_, _, _, _| Ok(()),
            )
        };
        for n in 0..MAX_ARCHIVES {
            cache(n).unwrap();
            fs::File::open(slot(n).join("receipt.json"))
                .unwrap()
                .set_modified(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000 + n as u64),
                )
                .unwrap();
        }

        let archived = f.1.state_root.join("run/native-graph-archive/fixture");
        state::private_directory(&archived).unwrap();
        let receipt = archived.join("state.json");
        fs::write(&receipt, pin(0)).unwrap();
        assert!(cache(2).unwrap().archive_reused);
        let active_import = lock_archive_for_load(&slot(1)).unwrap();
        cache(99).unwrap();
        assert!(slot(0).exists());
        assert!(slot(1).exists());
        assert!(slot(2).exists());
        assert!(!slot(3).exists());
        drop(active_import);
        assert!(slot(99).exists());
        assert_eq!(usage(&f.1, &root).unwrap(), (64, 448));

        // All fixture archives use the same content ID, so this protects every slot.
        let id = read_receipt(&slot(0).join("receipt.json"))
            .unwrap()
            .image_id;
        fs::write(&receipt, id).unwrap();
        let error = cache(100).unwrap_err();
        assert_eq!(error.code, "image_archive_cache_budget");
        assert!(error.message.contains("448 bytes are referenced"));
        assert!(!slot(100).exists());
        assert_eq!(usage(&f.1, &root).unwrap(), (64, 448));
    }
    fn sized_image(
        candidate: &Candidate,
        n: usize,
        size: u64,
        budget: u64,
    ) -> Result<EnsuredImage, CandidateError> {
        ensure_pinned(
            candidate,
            &pin(n),
            &ImagePolicy {
                archive_limit: budget,
                cache_limit: budget,
                ..ImagePolicy::default()
            },
            PlatformPolicy::Native,
            |reference, path, platform, limit| {
                assert_eq!(limit, budget);
                let mut image = acquire(reference, path, platform, limit)?;
                let bytes = vec![n as u8; size as usize];
                fs::write(path, &bytes).unwrap();
                image.archive_bytes = size;
                image.archive_sha256 = format!("{:x}", crate::Hex(Sha256::digest(&bytes)));
                Ok(image)
            },
            |_, _, _, _, _| Ok(()),
        )
    }

    #[test]
    fn exact_byte_admission_evicts_only_the_needed_lru_prefix_and_keeps_run_references() {
        let f = Fixture::new();
        let root = f.1.state_root.join("artifacts/images");
        let dir = |n| root.join(key(&pin(n)));
        for n in 0..6 {
            sized_image(&f.1, n, 7, 42).unwrap();
            open_receipt(&dir(n).join("receipt.json"))
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(n as u64))
                .unwrap();
        }
        for (tree, n) in [("run/native-graphs", 0), ("run/native-graph-archive", 1)] {
            let run = f.1.state_root.join(tree).join("fixture");
            state::private_directory(&run).unwrap();
            fs::write(run.join("state.json"), pin(n)).unwrap();
        }
        assert!(sized_image(&f.1, 2, 7, 42).unwrap().archive_reused);

        // A failed acquisition at capacity must not displace a usable archive.
        assert_eq!(
            sized_image(&f.1, 99, 43, 42).unwrap_err().code,
            "image_cache"
        );
        assert_eq!(usage(&f.1, &root).unwrap(), (6, 42));
        sized_image(&f.1, 99, 14, 42).unwrap();
        for n in [0, 1, 2, 5, 99] {
            assert!(dir(n).is_dir(), "{n}");
        }
        assert!(!dir(3).exists() && !dir(4).exists());
        assert_eq!(usage(&f.1, &root).unwrap(), (5, 42));
        // Budget changes apply at publication. Existing entries remain readable.
        assert!(sized_image(&f.1, 1, 7, 7).unwrap().archive_reused);
    }

    #[test]
    fn eviction_prefers_a_newer_verified_direct_copy_but_not_a_stale_proof_or_busy_archive() {
        let f = Fixture::new();
        let root = f.1.state_root.join("artifacts/images");
        let dir = |n| root.join(key(&pin(n)));
        let proofs = f.1.state_root.join("artifacts/direct-images");
        state::private_directory(&proofs).unwrap();
        state::private_directory(&f.1.state_root.join("cache/erofs-store")).unwrap();
        let script = f.0.join("inspect");
        fs::write(
            &script,
            r#"#!/bin/sh
[ "$1" = inspect ] || exit 1
case "$5" in
    *1) echo '{"present":false}' ;;
    *4) exit 1 ;;
    *) echo '{"present":true}' ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        for n in 0..8 {
            sized_image(&f.1, n, 7, 56).unwrap();
            let file = dir(n).join("receipt.json");
            let mut receipt = read_receipt(&file).unwrap();
            receipt.image_id = format!("sha256:{n:064x}");
            state::write(&file, &receipt).unwrap();
            open_receipt(&file)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(n as u64))
                .unwrap();
            if n > 0 {
                let proof = proofs.join(format!("{n:064x}.json"));
                state::write(&proof, &serde_json::json!({
                    "image":receipt.image_id, "bytes":4096, "sha256":"a".repeat(64), "defaults_sha256":"b".repeat(64)
                })).unwrap();
                if n == 5 {
                    fs::write(proof, b"{").unwrap();
                }
            }
        }
        let graph = f.1.state_root.join("run/native-graphs/fixture");
        state::private_directory(&graph).unwrap();
        fs::write(graph.join("state.json"), pin(3)).unwrap();
        let _reader = lock_archive_for_load(&dir(2)).unwrap();
        let _lease = state::Lock::acquire(&root).unwrap();
        // 0 has no proof, 1 is missing, 2 is busy, 3 referenced, 4 fails
        // inspection and 5 has a corrupt proof. Only 6 and 7 get priority.
        for (incoming, victim) in [(7, 6), (14, 7), (21, 0)] {
            make_archive_room(&f.1, &root, incoming, 56, || {
                Some(super::super::direct_vmm::ImageStoreCli::from_binary(
                    script.clone(),
                ))
            })
            .unwrap();
            assert!(!dir(victim).exists());
            assert!((1..6).all(|n| dir(n).exists()));
        }
    }

    #[test]
    fn byte_refusal_reports_incoming_and_protected_bytes_and_preserves_eligible_entries() {
        let f = Fixture::new();
        let root = f.1.state_root.join("artifacts/images");
        sized_image(&f.1, 1, 9, 16).unwrap();
        sized_image(&f.1, 2, 7, 16).unwrap();
        let graph = f.1.state_root.join("run/graphs/fixture");
        state::private_directory(&graph).unwrap();
        for (references, protected) in [(pin(1), 9), (format!("{} {}", pin(1), pin(2)), 16)] {
            fs::write(graph.join("state.json"), references).unwrap();
            let err = sized_image(&f.1, 3, 8, 16).unwrap_err();
            assert_eq!(err.code, "image_archive_cache_budget");
            assert!(err.message.contains("needs 8 bytes"));
            assert!(
                err.message
                    .contains(&format!("{protected} bytes are referenced"))
            );
            assert_eq!(usage(&f.1, &root).unwrap(), (2, 16));
            assert!(root.join(key(&pin(2))).exists());
            assert!(!root.join(key(&pin(3))).exists());
        }
    }

    fn archive_child(f: &Fixture, mode: &str) -> std::process::ExitStatus {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "provider::image_ensure::tests::archive_process_fixture",
            ])
            .env("HACK_TEST_ARCHIVE_ROOT", &f.0)
            .env("HACK_TEST_ARCHIVE_MODE", mode)
            .status()
            .unwrap()
    }

    #[test]
    #[ignore = "subprocess fixture"]
    fn archive_process_fixture() {
        let base = PathBuf::from(std::env::var_os("HACK_TEST_ARCHIVE_ROOT").unwrap());
        let candidate = Candidate::discover(&base).unwrap();
        let root = candidate.state_root.join("artifacts/images");
        match std::env::var("HACK_TEST_ARCHIVE_MODE").unwrap().as_str() {
            "load" => {
                // Fail immediately if the importing parent kept the coarse cache lease.
                drop(state::Lock::acquire(&root).unwrap());
                sized_image(&candidate, 2, 7, 14).unwrap();
            }
            "crash" => {
                let _lease = state::Lock::acquire(&root).unwrap();
                let retired = root.with_file_name(".image-archive-retired");
                fs::rename(root.join(key(&pin(0))), &retired).unwrap();
                fs::remove_file(retired.join("image.tar")).unwrap();
                // Exit after unlink and before the retired receipt or directory is cleared.
                std::process::exit(74);
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn concurrent_process_load_keeps_readers_archive_and_evicts_an_idle_one() {
        let f = Fixture::new();
        sized_image(&f.1, 0, 7, 14).unwrap();
        sized_image(&f.1, 1, 7, 14).unwrap();
        let root = f.1.state_root.join("artifacts/images");
        open_receipt(&root.join(key(&pin(0))).join("receipt.json"))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        ensure_pinned(
            &f.1,
            &pin(0),
            &ImagePolicy::default(),
            PlatformPolicy::Native,
            |_, _, _, _| panic!("warm load"),
            |_, archive, _, _, _| {
                assert!(archive_child(&f, "load").success());
                assert_eq!(fs::read(archive).unwrap(), vec![0; 7]);
                assert!(!root.join(key(&pin(1))).exists());
                assert!(root.join(key(&pin(2))).exists());
                Ok(())
            },
        )
        .unwrap();
    }

    #[test]
    fn unknown_retired_files_block_only_eviction_and_preserve_the_victims() {
        let f = Fixture::new();
        sized_image(&f.1, 1, 7, 14).unwrap();
        let root = f.1.state_root.join("artifacts/images");
        let retired = root.with_file_name(".image-archive-retired");
        state::private_directory(&retired).unwrap();
        fs::write(retired.join("unknown"), b"preserve").unwrap();
        assert!(sized_image(&f.1, 1, 7, 14).unwrap().archive_reused);
        sized_image(&f.1, 2, 7, 14).unwrap();
        let error = sized_image(&f.1, 3, 7, 14).unwrap_err();
        assert!(
            error
                .message
                .contains("Unknown retired archive cache files")
        );
        assert_eq!(fs::read(retired.join("unknown")).unwrap(), b"preserve");
        assert_eq!(usage(&f.1, &root).unwrap(), (2, 14));
        assert!(root.join(key(&pin(1))).exists());
        assert!(root.join(key(&pin(2))).exists());
    }

    #[test]
    fn next_load_finishes_a_partly_unlinked_retirement_before_admission() {
        let f = Fixture::new();
        sized_image(&f.1, 0, 7, 14).unwrap();
        sized_image(&f.1, 1, 7, 14).unwrap();
        let root = f.1.state_root.join("artifacts/images");
        let retired = root.with_file_name(".image-archive-retired");
        assert_eq!(archive_child(&f, "crash").code(), Some(74));
        assert!(retired.join("receipt.json").exists());
        assert!(!retired.join("image.tar").exists());
        sized_image(&f.1, 2, 7, 14).unwrap();
        assert!(!retired.exists());
        assert_eq!(usage(&f.1, &root).unwrap(), (2, 14));
        assert!(root.join(key(&pin(1))).exists());
        assert!(root.join(key(&pin(2))).exists());
    }

    #[test]
    fn conflicting_and_unreceipted_cache_entries_refuse_before_load() {
        let f = Fixture::new();
        let reference = pin(1);
        ensure_pinned(
            &f.1,
            &reference,
            &ImagePolicy::default(),
            PlatformPolicy::Native,
            acquire,
            |_, _, _, _, _| Ok(()),
        )
        .unwrap();
        let dir =
            f.1.state_root
                .join("artifacts/images")
                .join(key(&reference));
        fs::write(dir.join("image.tar"), b"changed length").unwrap();
        assert!(
            ensure_pinned(
                &f.1,
                &reference,
                &ImagePolicy::default(),
                PlatformPolicy::Native,
                |_, _, _, _| panic!("no acquire"),
                |_, _, _, _, _| panic!("no load")
            )
            .is_err()
        );
        fs::remove_file(dir.join("receipt.json")).unwrap();
        assert!(
            ensure_pinned(
                &f.1,
                &reference,
                &ImagePolicy::default(),
                PlatformPolicy::Native,
                |_, _, _, _| panic!("no acquire"),
                |_, _, _, _, _| panic!("no load")
            )
            .is_err()
        );
        assert_eq!(fs::read(dir.join("image.tar")).unwrap(), b"changed length");
    }
    #[test]
    fn acquisition_failure_removes_only_its_empty_new_slot_and_preserves_import_failure() {
        let f = Fixture::new();
        let reference = pin(1);
        assert!(
            ensure_pinned(
                &f.1,
                &reference,
                &ImagePolicy::default(),
                PlatformPolicy::Native,
                |_, _, _, _| Err(refused("synthetic fetch failure")),
                |_, _, _, _, _| panic!("no load")
            )
            .is_err()
        );
        assert!(
            !f.1.state_root
                .join("artifacts/images")
                .join(key(&reference))
                .exists()
        );
        assert!(
            ensure_pinned(
                &f.1,
                &reference,
                &ImagePolicy::default(),
                PlatformPolicy::Native,
                acquire,
                |_, _, _, _, _| Err(refused("synthetic import failure"))
            )
            .is_err()
        );
        let receipt = ensure_pinned(
            &f.1,
            &reference,
            &ImagePolicy::default(),
            PlatformPolicy::Native,
            |_, _, _, _| panic!("reuse complete archive"),
            |_, _, _, _, _| Ok(()),
        )
        .unwrap();
        assert!(receipt.archive_reused);
    }
    #[test]
    fn emulated_platform_entries_are_separate_and_prefer_native_reuses_arm64_first() {
        let f = Fixture::new();
        let root = f.1.state_root.join("artifacts/images");
        let amd64_only = |reference: &str, path: &Path, policy: PlatformPolicy, limit: u64| {
            let mut acquired = acquire(reference, path, policy, limit)?;
            acquired.platform = ImagePlatform::LinuxAmd64;
            Ok(acquired)
        };
        // An amd64-only index acquired under PreferNative moves to its own amd64 address
        // and loads as amd64.
        let loaded = Cell::new(None);
        let result = ensure_pinned(
            &f.1,
            &pin(1),
            &ImagePolicy::default(),
            PlatformPolicy::PreferNative,
            amd64_only,
            |_, _, _, _, platform| {
                loaded.set(Some(platform));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(result.platform, ImagePlatform::LinuxAmd64);
        assert_eq!(loaded.get(), Some(ImagePlatform::LinuxAmd64));
        assert!(!root.join(key(&pin(1))).exists());
        assert!(
            root.join(entry_key(&pin(1), ImagePlatform::LinuxAmd64))
                .exists()
        );
        // The native default never reuses or loads the emulated entry.
        let native = ensure_pinned(
            &f.1,
            &pin(1),
            &ImagePolicy::default(),
            PlatformPolicy::Native,
            acquire,
            |_, _, _, _, platform| {
                assert_eq!(platform, ImagePlatform::LinuxArm64);
                Ok(())
            },
        )
        .unwrap();
        assert!(!native.archive_reused);
        // With both entries present, PreferNative reuses arm64.
        let preferred = ensure_pinned(
            &f.1,
            &pin(1),
            &ImagePolicy::default(),
            PlatformPolicy::PreferNative,
            |_, _, _, _| panic!("reuse complete archive"),
            |_, _, _, _, _| Ok(()),
        )
        .unwrap();
        assert!(preferred.archive_reused);
        assert_eq!(preferred.platform, ImagePlatform::LinuxArm64);
        assert_eq!(usage(&f.1, &root).unwrap().0, 2);
        // An acquisition outside the policy is refused.
        assert!(
            ensure_pinned(
                &f.1,
                &pin(2),
                &ImagePolicy::default(),
                PlatformPolicy::Native,
                amd64_only,
                |_, _, _, _, _| panic!("no load")
            )
            .is_err()
        );
    }
    #[test]
    fn prefer_native_resolves_the_published_platform_before_reusing_a_cached_amd64_entry() {
        let f = Fixture::new();
        let root = f.1.state_root.join("artifacts/images");
        // An explicit amd64 acquisition of a multi-platform index caches only amd64.
        let amd64 = ensure_pinned(
            &f.1,
            &pin(1),
            &ImagePolicy::default(),
            PlatformPolicy::Amd64,
            acquire,
            |_, _, _, _, platform| {
                assert_eq!(platform, ImagePlatform::LinuxAmd64);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(amd64.platform, ImagePlatform::LinuxAmd64);
        assert!(!root.join(key(&pin(1))).exists());
        // PreferNative resolves the index first: it publishes arm64, which is acquired
        // natively instead of reusing the emulated entry.
        let resolved = Cell::new(0);
        let asked = Cell::new(None);
        let preferred = ensure_pinned_coordinated(
            (&f.1, &ImageCache::default()),
            &pin(1),
            &ImagePolicy::default(),
            PlatformPolicy::PreferNative,
            |reference, policy| {
                resolved.set(resolved.get() + 1);
                assert_eq!(reference, pin(1));
                assert_eq!(policy, PlatformPolicy::PreferNative);
                Ok(ImagePlatform::LinuxArm64)
            },
            |reference, path, policy, limit| {
                asked.set(Some(policy));
                acquire(reference, path, policy, limit)
            },
            |_, _, receipt, _| {
                assert_eq!(receipt.platform, ImagePlatform::LinuxArm64);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(resolved.get(), 1);
        assert_eq!(asked.get(), Some(PlatformPolicy::Native));
        assert!(!preferred.archive_reused);
        assert_eq!(preferred.platform, ImagePlatform::LinuxArm64);
        assert_eq!(usage(&f.1, &root).unwrap().0, 2);
        // With arm64 cached, nothing needs resolving.
        let warm = ensure_pinned(
            &f.1,
            &pin(1),
            &ImagePolicy::default(),
            PlatformPolicy::PreferNative,
            |_, _, _, _| panic!("reuse complete archive"),
            |_, _, _, _, _| Ok(()),
        )
        .unwrap();
        assert!(warm.archive_reused);
        assert_eq!(warm.platform, ImagePlatform::LinuxArm64);

        // An amd64-only image resolves to amd64, so its cached entry is reused.
        ensure_pinned(
            &f.1,
            &pin(2),
            &ImagePolicy::default(),
            PlatformPolicy::Amd64,
            acquire,
            |_, _, _, _, _| Ok(()),
        )
        .unwrap();
        let reused = ensure_pinned_coordinated(
            (&f.1, &ImageCache::default()),
            &pin(2),
            &ImagePolicy::default(),
            PlatformPolicy::PreferNative,
            |_, _| Ok(ImagePlatform::LinuxAmd64),
            |_, _, _, _| panic!("reuse complete archive"),
            |_, _, receipt, _| {
                assert_eq!(receipt.platform, ImagePlatform::LinuxAmd64);
                Ok(())
            },
        )
        .unwrap();
        assert!(reused.archive_reused);
        assert_eq!(reused.platform, ImagePlatform::LinuxAmd64);
        // A failed resolution refuses before any acquisition or load.
        assert!(
            ensure_pinned_coordinated(
                (&f.1, &ImageCache::default()),
                &pin(2),
                &ImagePolicy::default(),
                PlatformPolicy::PreferNative,
                |_, _| Err(refused("synthetic resolution failure")),
                |_, _, _, _| panic!("no acquire"),
                |_, _, _, _| panic!("no load"),
            )
            .is_err()
        );
        assert_eq!(usage(&f.1, &root).unwrap().0, 3);
    }
    #[test]
    fn invalid_input_or_absent_runtime_never_allocates_archive_cache() {
        let f = Fixture::new();
        let policy = ImagePolicy::default();
        assert!(ensure(&f.1, "untrusted/thing:bad tag", &policy).is_err());
        assert!(ensure(&f.1, &pin(1), &policy).is_err());
        assert!(ensure(&f.1, "fixture/image:latest", &policy).is_err());
        // Docker Hub shorthand and other registries pass reference admission and stop at
        // the absent runtime; a local registry that is not allowed refuses before any
        // runtime check.
        for admitted in [
            "alpine:3.21",
            "ghcr.io/fixture/image:1",
            "registry.test:5000/a/b/c:1",
        ] {
            assert_ne!(
                ensure(&f.1, admitted, &policy).unwrap_err().code,
                "registry_image",
                "{admitted}"
            );
        }
        for local in [
            "localhost:5000/fixture:1",
            "127.0.0.1:5000/fixture:1",
            "registry:5000/fixture:1",
        ] {
            assert_eq!(
                ensure(&f.1, local, &policy).unwrap_err().code,
                "registry_image",
                "{local}"
            );
        }
        assert!(!f.1.state_root.join("artifacts/images").exists());
    }
    #[test]
    fn symlink_receipt_is_not_followed() {
        let f = Fixture::new();
        let root = f.0.join("entry");
        fs::create_dir(&root).unwrap();
        std::os::unix::fs::symlink("/dev/zero", root.join("receipt.json")).unwrap();
        assert!(read_receipt(&root.join("receipt.json")).is_err());
    }
    #[test]
    fn cold_acquire_threads_prevalidated_but_reused_cache_entry_always_revalidates() {
        let f = Fixture::new();
        let policy = ImagePolicy::default();
        let (bytes, image_id) = image_load::tests::fixture("arm64", false, false);
        let archive_sha = format!("{:x}", crate::Hex(Sha256::digest(&bytes)));

        let acquired_validated = std::cell::RefCell::new(None);
        let cache = ImageCache::default();
        let run = |expect_reused: bool| {
            let bytes = bytes.clone();
            let image_id = image_id.clone();
            let archive_sha = archive_sha.clone();
            image_load::tests::archive_passes_and_decodes(|| {
                ensure_pinned_coordinated(
                    (&f.1, &cache),
                    &pin(99),
                    &policy,
                    PlatformPolicy::Native,
                    |_, _| panic!("no platform lookup"),
                    |reference, path, platform, _limit| {
                        fs::write(path, &bytes).unwrap();
                        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
                        let validated = image_load::validate_file_for(
                            path,
                            &archive_sha,
                            &image_id,
                            &policy,
                            platform.candidates()[0],
                        )?;
                        let acquired = registry_image::AcquiredImage {
                            proof: None,
                            validated: Some(validated),
                            source_digest: registry_image::pinned_syntax(reference)?.1,
                            manifest_digest: format!("sha256:{}", "b".repeat(64)),
                            image_id: image_id.clone(),
                            archive_sha256: archive_sha.clone(),
                            archive_bytes: bytes.len() as u64,
                            platform: platform.candidates()[0],
                        };
                        *acquired_validated.borrow_mut() = acquired.validated.clone();
                        Ok(acquired)
                    },
                    |_candidate, path, receipt, reused| {
                        assert_eq!(reused, expect_reused);
                        let prevalidated = (!reused)
                            .then(|| acquired_validated.borrow_mut().take())
                            .flatten();
                        if prevalidated_matches_cached_file(
                            path,
                            receipt,
                            &policy,
                            prevalidated.as_ref(),
                        ) {
                            return image_load::verify_owned_file_digest(
                                path,
                                &receipt.archive_sha256,
                                receipt.archive_bytes,
                                None,
                                &policy,
                            )
                            .map(|_| ());
                        }
                        image_load::validate_file_for(
                            path,
                            &receipt.archive_sha256,
                            &receipt.image_id,
                            &policy,
                            receipt.platform,
                        )
                        .map(|_| ())
                    },
                )
            })
        };

        // Cold miss: acquire validates once and the cache-only confirmation verifies the
        // on-disk SHA-256 without repeating layer decompression.
        let (cold, cold_passes, cold_decodes) = run(false);
        assert!(!cold.unwrap().archive_reused);
        assert_eq!(cold_passes, 2);

        // Warm hit: acquire does not run, `reused == true`, and `load` revalidates the
        // on-disk cached archive (1 full validation pass).
        let (warm, warm_passes, warm_decodes) = run(true);
        assert!(warm.unwrap().archive_reused);
        assert_eq!(warm_passes, 1);
        assert_eq!(cold_decodes, warm_decodes);
    }
    #[test]
    fn warm_service_pin_check_is_read_only() {
        let f = Fixture::new();
        let id = format!("sha256:{}", "a".repeat(64));
        let pins_root = f.1.state_root.join("artifacts/service-image-pins");
        assert!(!pins_root.exists());
        assert!(!image_tag_store::is_service_image_protected(&f.1, &id).unwrap());
        // Read-only warm probe must not create the pins directory or any pin entry.
        assert!(!pins_root.exists());
        image_tag_store::protect_service_image(&f.1, &id).unwrap();
        assert!(image_tag_store::is_service_image_protected(&f.1, &id).unwrap());
    }
    #[test]
    fn warm_ensure_creates_no_image_build_lock_files() {
        let f = Fixture::new();
        let owner_dir = f.1.state_root.join("run/smolvm");
        state::private_directory(&owner_dir).unwrap();
        fs::write(owner_dir.join("owner.json"), b"{}").unwrap();
        let builds_dir = f.1.state_root.join("run/image-builds");
        assert!(!builds_dir.exists());
        let outcome = ensure_batch_warm(
            &f.1,
            &[("alpine:3.21".into(), PlatformPolicy::Native)],
            &ImagePolicy::default(),
        )
        .unwrap();
        assert!(matches!(outcome, WarmEnsureOutcome::NeedsFullEnsure));
        assert!(
            !builds_dir.exists(),
            "warm image probe must not create run/image-builds or active.lock"
        );
    }
    #[test]
    fn warm_ensure_promptly_declines_fifo_image_build_lock() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let f = Fixture::new();
        let owner_dir = f.1.state_root.join("run/smolvm");
        state::private_directory(&owner_dir).unwrap();
        fs::write(owner_dir.join("owner.json"), b"{}").unwrap();
        let builds_dir = f.1.state_root.join("run/image-builds");
        state::private_directory(&builds_dir).unwrap();
        let fifo = builds_dir.join("active.lock");
        let c_path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c_path` is a valid NUL-terminated path in our private test directory.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);

        let started = std::time::Instant::now();
        let outcome = ensure_batch_warm(
            &f.1,
            &[("alpine:3.21".into(), PlatformPolicy::Native)],
            &ImagePolicy::default(),
        )
        .unwrap();
        assert!(matches!(outcome, WarmEnsureOutcome::NeedsFullEnsure));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "warm image probe must not block on a FIFO active.lock"
        );
    }
}
