//! Pinned-safe, crash-safe garbage collection for [`ErofsLayerStore`].
//!
//! ## Safety & Crash-Recovery Invariants
//! 1. **Pin preservation**: Images matching [`GcOptions::pinned_refs`] (either exact
//!    `image_ref` match or canonical `"<image_ref>@<4k|16k>"` match) and layers pinned by
//!    any `pinned_refs` entry or active `txn:` transaction are never deleted.
//! 2. **Shared-layer safety**: A layer blob is never deleted while **any** surviving image
//!    still references its `(diff_id, block_size)` key.
//! 3. **Deterministic eviction**: When `max_bytes` is set and total indexed EROFS bytes
//!    exceed the budget, unpinned images are evicted oldest-first (`created_unix_s`
//!    ascending, tie-broken deterministically by canonical image index key).
//! 4. **Index-before-unlink commit point**: When `dry_run` is `false`, the updated
//!    `index.json` is persisted atomically (`write temp -> sync_all -> rename -> fsync dir`)
//!    **before** any `.erofs` blob file is unlinked. An interrupted GC therefore never
//!    leaves a dangling index entry pointing to a missing blob; any leftover unlinked blob
//!    becomes an unindexed orphan swept by the next GC run.
//! 5. **Dry-run purity**: When `dry_run` is `true`, no index, blob, lockfile, or temp file
//!    is mutated or removed.

use crate::error::StoreError;
use crate::index::{
    LayerIndex, LayerRecord, OciImageRecord, TXN_OWNER_PREFIX, layer_index_key,
    parse_blob_filename, validate_owner_ref,
};
use crate::store::{ErofsLayerStore, remove_file_counting_bytes};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

/// Configuration options for [`ErofsLayerStore::gc`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GcOptions {
    /// Optional target ceiling (in bytes) for total referenced EROFS blob bytes.
    ///
    /// - When `None`, no recorded images are evicted for space; GC removes abandoned
    ///   transaction refs, zero-ref unreferenced layers, unindexed orphan `.erofs` blobs,
    ///   and abandoned staging temp files.
    /// - When `Some(limit)`, unpinned images are evicted oldest-first until total
    ///   referenced EROFS blob bytes `<= limit` (or no evictable images remain), followed
    ///   by orphan blob and abandoned temp cleanup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
    /// Image or owner references protected from eviction.
    ///
    /// Matches either exact `image_ref` (e.g. `"postgres:17-alpine"`, protecting both 4k
    /// and 16k variants) or canonical key with block size (e.g. `"postgres:17-alpine@16k"`,
    /// protecting only that block size), as well as matching layer `refs`.
    #[serde(default)]
    pub pinned_refs: BTreeSet<String>,
    /// When `true`, compute and return the exact [`GcReport`] without modifying
    /// `index.json`, unlinking blobs, or removing temp/lock files.
    #[serde(default)]
    pub dry_run: bool,
}

impl GcOptions {
    /// Create default GC options (no byte cap, no pins, live execution).
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the target byte budget (`max_bytes`).
    pub fn max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = Some(max_bytes);
        self
    }

    /// Pin an image or owner reference against GC eviction.
    pub fn pin_ref(mut self, reference: impl Into<String>) -> Self {
        self.pinned_refs.insert(reference.into());
        self
    }

    /// Enable or disable dry-run mode.
    pub fn dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }
}

/// Summary of resources evaluated or reclaimed by [`ErofsLayerStore::gc`] and
/// [`ErofsLayerStore::gc_unreferenced`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GcReport {
    /// `true` when executed in dry-run mode (zero filesystem mutations performed).
    pub dry_run: bool,
    /// Total EROFS blob bytes (indexed layers + unindexed orphan blobs) before GC.
    pub before_bytes: u64,
    /// Total EROFS blob bytes remaining after GC (projected when `dry_run = true`).
    pub after_bytes: u64,
    /// Total EROFS blob bytes freed (`before_bytes - after_bytes`).
    pub freed_bytes: u64,
    /// Canonical image index keys (`"<image_ref>@<4k|16k>"`) evicted in eviction order.
    pub removed_images: Vec<String>,
    /// `.erofs` blob filenames removed (both evicted/unreferenced indexed blobs and orphans).
    pub removed_blobs: Vec<String>,
    /// Canonical image index keys surviving after GC in deterministic sorted order.
    pub retained_images: Vec<String>,
    /// Canonical image index keys explicitly protected by [`GcOptions::pinned_refs`].
    pub pinned_images_protected: Vec<String>,
    /// `diff_id`s of indexed layers removed.
    pub removed_layers: Vec<String>,
    /// Canonical `(diff_id, block_size)` index keys (`"<diff_id>@<4k|16k>"`) removed.
    pub removed_layer_keys: Vec<String>,
    /// Total bytes reclaimed across removed blobs, orphan blobs, and abandoned temp files.
    pub reclaimed_bytes: u64,
    /// Count of unindexed orphan `.erofs` blobs swept from `blobs/sha256/`.
    pub removed_orphan_blobs: usize,
    /// Count of leftover staging temp files swept from `tmp/`.
    pub removed_orphan_temps: usize,
}

fn is_image_pinned(
    image_key: &str,
    image: &OciImageRecord,
    pinned_refs: &BTreeSet<String>,
) -> bool {
    pinned_refs.contains(&image.image_ref) || pinned_refs.contains(image_key)
}

fn is_layer_directly_pinned(record: &LayerRecord, pinned_refs: &BTreeSet<String>) -> bool {
    let block_label = record.block_size.label();
    record.refs.iter().any(|owner| {
        pinned_refs.contains(owner) || pinned_refs.contains(&format!("{owner}@{block_label}"))
    })
}

fn has_live_txn_ref(record: &LayerRecord) -> bool {
    record
        .refs
        .iter()
        .any(|owner| owner.starts_with(TXN_OWNER_PREFIX))
}

fn collect_referenced_layer_keys(images: &BTreeMap<String, OciImageRecord>) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for img in images.values() {
        for diff_id in &img.layer_diff_ids {
            keys.insert(layer_index_key(diff_id, img.block_size));
        }
    }
    keys
}

struct OrphanBlobCandidate {
    file_name: String,
    path: PathBuf,
    bytes: u64,
}

struct OrphanTempCandidate {
    path: PathBuf,
    bytes: u64,
}

impl ErofsLayerStore {
    /// Run pinned-safe, crash-safe garbage collection with optional byte budget and dry-run mode.
    ///
    /// See module documentation in [`crate::gc`] for pinning, shared-layer preservation,
    /// deterministic oldest-first eviction, and index-before-unlink crash-safety invariants.
    pub fn gc(&mut self, options: GcOptions) -> Result<GcReport, StoreError> {
        self.run_gc_internal(options)
    }

    pub(crate) fn run_gc_internal(&self, options: GcOptions) -> Result<GcReport, StoreError> {
        for pinned in &options.pinned_refs {
            validate_owner_ref(pinned)?;
        }

        // In dry-run mode, take a shared lock so we observe a consistent snapshot without
        // blocking concurrent readers and without performing any filesystem mutations.
        let _exclusive_guard;
        let _shared_lock;
        if options.dry_run {
            _shared_lock = Some(self.acquire_store_lock_shared()?);
            _exclusive_guard = None;
        } else {
            _exclusive_guard = Some(self.acquire_store_lock()?);
            _shared_lock = None;
        }

        let mut index = LayerIndex::load(&self.index_path())?;
        let mut index_dirty = false;

        // Snapshot initial indexed active blob filenames so we can accurately measure
        // pre-existing unindexed orphan `.erofs` blobs in `before_bytes`.
        let mut initial_active_filenames = BTreeSet::new();
        let mut initial_indexed_bytes = 0u64;
        for rec in index.layers.values() {
            initial_active_filenames.insert(rec.blob_filename()?);
            initial_indexed_bytes = initial_indexed_bytes.saturating_add(rec.erofs_bytes);
        }

        let orphan_blobs = self.scan_orphan_blobs(&initial_active_filenames)?;
        let initial_orphan_blob_bytes: u64 = orphan_blobs
            .iter()
            .fold(0u64, |acc, item| acc.saturating_add(item.bytes));
        let before_bytes = initial_indexed_bytes.saturating_add(initial_orphan_blob_bytes);

        // Step 1: Identify (and in live mode clean up) abandoned `txn:...` owner refs.
        let abandoned_txn_refs = if options.dry_run {
            self.find_abandoned_transactions_readonly(&index)?
        } else {
            let removed = self.recover_abandoned_transactions(&mut index)?;
            if removed > 0 {
                index_dirty = true;
            }
            BTreeSet::new()
        };
        if options.dry_run && !abandoned_txn_refs.is_empty() {
            for rec in index.layers.values_mut() {
                for txn_ref in &abandoned_txn_refs {
                    rec.refs.remove(txn_ref);
                }
            }
        }

        // Step 2: Classify pinned images (never evicted, nor their layers).
        let mut pinned_image_keys = BTreeSet::new();
        for (key, img) in &index.images {
            if is_image_pinned(key, img, &options.pinned_refs) {
                pinned_image_keys.insert(key.clone());
            }
        }
        let mut pinned_layer_keys = BTreeSet::new();
        for key in &pinned_image_keys {
            if let Some(img) = index.images.get(key) {
                for diff_id in &img.layer_diff_ids {
                    pinned_layer_keys.insert(layer_index_key(diff_id, img.block_size));
                }
            }
        }

        // Step 3: Remove already-unreferenced (zero-ref) layers not protected by any pinned image.
        let mut removed_layer_records: Vec<(String, LayerRecord)> = Vec::new();
        let zero_ref_keys: Vec<String> = index
            .layers
            .iter()
            .filter(|(key, rec)| rec.refs.is_empty() && !pinned_layer_keys.contains(*key))
            .map(|(key, _)| key.clone())
            .collect();

        let mut removed_images: Vec<String> = Vec::new();
        if !zero_ref_keys.is_empty() {
            index_dirty = true;
            for key in zero_ref_keys {
                if let Some(rec) = index.layers.remove(&key) {
                    removed_layer_records.push((key, rec));
                }
            }
            // Prune any unpinned images whose layers were just removed.
            let broken_images: Vec<String> = index
                .images
                .iter()
                .filter(|(img_key, img)| {
                    !pinned_image_keys.contains(*img_key)
                        && !img.layer_diff_ids.iter().all(|diff_id| {
                            index
                                .layers
                                .contains_key(&layer_index_key(diff_id, img.block_size))
                        })
                })
                .map(|(img_key, _)| img_key.clone())
                .collect();
            for img_key in broken_images {
                index.images.remove(&img_key);
                removed_images.push(img_key);
            }
        }

        // Step 4: Budget-driven oldest-first eviction of unpinned images when `max_bytes` is set.
        if let Some(max_bytes) = options.max_bytes {
            let mut current_indexed_bytes: u64 = index
                .layers
                .values()
                .fold(0u64, |acc, rec| acc.saturating_add(rec.erofs_bytes));

            if current_indexed_bytes > max_bytes {
                // Sort evictable images oldest-first (`created_unix_s` ascending, tie-broken by key).
                let mut candidates: Vec<(u64, String)> = index
                    .images
                    .iter()
                    .filter(|(key, _)| !pinned_image_keys.contains(*key))
                    .map(|(key, img)| (img.created_unix_s, key.clone()))
                    .collect();
                candidates.sort();

                for (_, image_key) in candidates {
                    if current_indexed_bytes <= max_bytes {
                        break;
                    }
                    let Some(evicted) = index.images.remove(&image_key) else {
                        continue;
                    };
                    index_dirty = true;
                    removed_images.push(image_key);

                    // Compute all layer keys still needed by ANY surviving image (shared layer safety).
                    let surviving_image_layers = collect_referenced_layer_keys(&index.images);

                    // Strip evicted image's ref from its layers and free layers no longer
                    // needed by any surviving image, pin, or live transaction.
                    let mut candidate_layer_keys = BTreeSet::new();
                    for diff_id in &evicted.layer_diff_ids {
                        let lk = layer_index_key(diff_id, evicted.block_size);
                        if let Some(rec) = index.layers.get_mut(&lk) {
                            rec.refs.remove(&evicted.image_ref);
                        }
                        candidate_layer_keys.insert(lk);
                    }

                    for lk in candidate_layer_keys {
                        if surviving_image_layers.contains(&lk) || pinned_layer_keys.contains(&lk) {
                            continue;
                        }
                        let can_remove = index.layers.get(&lk).is_some_and(|rec| {
                            rec.refs.is_empty()
                                && !is_layer_directly_pinned(rec, &options.pinned_refs)
                                && !has_live_txn_ref(rec)
                        });
                        if can_remove && let Some(rec) = index.layers.remove(&lk) {
                            current_indexed_bytes =
                                current_indexed_bytes.saturating_sub(rec.erofs_bytes);
                            removed_layer_records.push((lk, rec));
                        }
                    }
                }
            }
        }

        // Step 5: Compute remaining bytes & surviving images before committing.
        let after_bytes: u64 = index
            .layers
            .values()
            .fold(0u64, |acc, rec| acc.saturating_add(rec.erofs_bytes));
        let freed_bytes = before_bytes.saturating_sub(after_bytes);
        let retained_images: Vec<String> = index.images.keys().cloned().collect();
        let pinned_images_protected: Vec<String> = pinned_image_keys.into_iter().collect();

        // Collect removed blob filenames deterministically (indexed layers + orphan blobs).
        let mut removed_blobs: Vec<String> = Vec::new();
        let mut removed_layers: Vec<String> = Vec::with_capacity(removed_layer_records.len());
        let mut removed_layer_keys: Vec<String> = Vec::with_capacity(removed_layer_records.len());

        // Step 6: Commit updated `index.json` atomically BEFORE unlinking ANY `.erofs` blob!
        if !options.dry_run && index_dirty {
            index.save_atomic(&self.index_path())?;
        }

        let mut reclaimed_bytes = 0u64;
        for (layer_key, rec) in removed_layer_records {
            let filename = rec.blob_filename()?;
            if options.dry_run {
                reclaimed_bytes = reclaimed_bytes.saturating_add(rec.erofs_bytes);
            } else {
                let path = rec.blob_path(self.root())?;
                reclaimed_bytes =
                    reclaimed_bytes.saturating_add(remove_file_counting_bytes(&path)?);
            }
            removed_blobs.push(filename);
            removed_layers.push(rec.diff_id);
            removed_layer_keys.push(layer_key);
        }

        // Step 7: Sweep unindexed orphan `.erofs` blobs from `blobs/sha256/`.
        let mut removed_orphan_blobs = 0usize;
        for orphan in orphan_blobs {
            if options.dry_run {
                reclaimed_bytes = reclaimed_bytes.saturating_add(orphan.bytes);
            } else {
                let bytes = remove_file_counting_bytes(&orphan.path)?;
                reclaimed_bytes = reclaimed_bytes.saturating_add(bytes);
            }
            removed_blobs.push(orphan.file_name);
            removed_orphan_blobs += 1;
        }

        // Step 8: Sweep abandoned (unlocked, non-active) staging temp files from `tmp/`.
        let orphan_temps = self.scan_abandoned_temps()?;
        let mut removed_orphan_temps = 0usize;
        for temp in orphan_temps {
            if options.dry_run {
                reclaimed_bytes = reclaimed_bytes.saturating_add(temp.bytes);
                removed_orphan_temps += 1;
            } else if let Some(bytes) = self.remove_abandoned_temp_if_unlocked(&temp.path)? {
                reclaimed_bytes = reclaimed_bytes.saturating_add(bytes);
                removed_orphan_temps += 1;
            }
        }

        Ok(GcReport {
            dry_run: options.dry_run,
            before_bytes,
            after_bytes,
            freed_bytes,
            removed_images,
            removed_blobs,
            retained_images,
            pinned_images_protected,
            removed_layers,
            removed_layer_keys,
            reclaimed_bytes,
            removed_orphan_blobs,
            removed_orphan_temps,
        })
    }

    fn scan_orphan_blobs(
        &self,
        active_filenames: &BTreeSet<String>,
    ) -> Result<Vec<OrphanBlobCandidate>, StoreError> {
        let blobs_dir = self.root().join("blobs").join("sha256");
        if !blobs_dir.exists() {
            return Ok(Vec::new());
        }
        let entries = fs::read_dir(&blobs_dir).map_err(|e| {
            StoreError::io(
                "failed to list EROFS blobs directory",
                Some(blobs_dir.clone()),
                e,
            )
        })?;
        let mut orphans = Vec::new();
        for entry_res in entries {
            let entry = entry_res.map_err(|e| {
                StoreError::io(
                    "failed reading EROFS blobs dir entry",
                    Some(blobs_dir.clone()),
                    e,
                )
            })?;
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if parse_blob_filename(file_name).is_none() || active_filenames.contains(file_name) {
                continue;
            }
            let bytes = match fs::metadata(&path) {
                Ok(meta) if meta.is_file() => meta.len(),
                Ok(_) => continue,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(StoreError::io(
                        "failed to stat orphan EROFS blob",
                        Some(path),
                        err,
                    ));
                }
            };
            orphans.push(OrphanBlobCandidate {
                file_name: file_name.to_owned(),
                path,
                bytes,
            });
        }
        orphans.sort_by(|a, b| a.file_name.cmp(&b.file_name));
        Ok(orphans)
    }

    fn scan_abandoned_temps(&self) -> Result<Vec<OrphanTempCandidate>, StoreError> {
        let tmp_dir = self.root().join("tmp");
        if !tmp_dir.exists() {
            return Ok(Vec::new());
        }
        let entries = fs::read_dir(&tmp_dir).map_err(|e| {
            StoreError::io(
                "failed to list EROFS tmp directory",
                Some(tmp_dir.clone()),
                e,
            )
        })?;
        let mut temps = Vec::new();
        for entry_res in entries {
            let entry = entry_res.map_err(|e| {
                StoreError::io(
                    "failed reading EROFS tmp dir entry",
                    Some(tmp_dir.clone()),
                    e,
                )
            })?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if self.is_staging_active(&path)? || self.is_afsc_parent_locked(&path)? {
                continue;
            }
            let file = match File::open(&path) {
                Ok(f) => f,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(StoreError::io(
                        "failed opening staging temp file during GC",
                        Some(path),
                        err,
                    ));
                }
            };
            match file.try_lock() {
                Ok(()) => {
                    let bytes = file.metadata().map_or(0, |m| m.len());
                    // Explicitly unlock before closing so a concurrent `posix_spawn` on macOS
                    // cannot transiently extend the OFD `flock(2)` across the probe-to-unlink gap.
                    let _ = file.unlock();
                    drop(file);
                    temps.push(OrphanTempCandidate { path, bytes });
                }
                Err(TryLockError::WouldBlock) => {
                    // Actively held by another handle or process; preserve it.
                }
                Err(TryLockError::Error(err)) => {
                    return Err(StoreError::io(
                        "failed probing lock on staging temp file during GC",
                        Some(path),
                        err,
                    ));
                }
            }
        }
        temps.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(temps)
    }

    /// Protect in-flight macOS APFS compression sibling files (`<staging>.afsc`) across
    /// independent store handles and processes while their parent staging blob holds `flock(2)`.
    fn is_afsc_parent_locked(&self, path: &Path) -> Result<bool, StoreError> {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            return Ok(false);
        };
        let Some(parent_name) = file_name.strip_suffix(".afsc") else {
            return Ok(false);
        };
        let parent_path = path.with_file_name(parent_name);
        if self.is_staging_active(&parent_path)? {
            return Ok(true);
        }
        let parent_file = match File::open(&parent_path) {
            Ok(f) => f,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(err) => {
                return Err(StoreError::io(
                    "failed opening parent staging file for .afsc GC lock probe",
                    Some(parent_path),
                    err,
                ));
            }
        };
        match parent_file.try_lock() {
            Ok(()) => {
                let _ = parent_file.unlock();
                drop(parent_file);
                Ok(false)
            }
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(err)) => Err(StoreError::io(
                "failed probing parent staging lock for .afsc during GC",
                Some(parent_path),
                err,
            )),
        }
    }

    fn remove_abandoned_temp_if_unlocked(&self, path: &Path) -> Result<Option<u64>, StoreError> {
        if self.is_staging_active(path)? || self.is_afsc_parent_locked(path)? {
            return Ok(None);
        }
        let file = match File::open(path) {
            Ok(f) => f,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(StoreError::io(
                    "failed opening staging temp file during GC",
                    Some(path.to_path_buf()),
                    err,
                ));
            }
        };
        match file.try_lock() {
            Ok(()) => {
                let bytes = remove_file_counting_bytes(path)?;
                let _ = file.unlock();
                drop(file);
                Ok(Some(bytes))
            }
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(StoreError::io(
                "failed probing lock on staging temp file during GC",
                Some(path.to_path_buf()),
                err,
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::erofs::ErofsBlockSize;
    use crate::index::image_index_key;
    use crate::store::IngestLayerRequest;
    use std::sync::atomic::{AtomicU64, Ordering};

    static GC_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(name: &str) -> PathBuf {
        let seq = GC_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "hack-image-store-gc-{name}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn build_tar(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_uid(0);
            header.set_gid(0);
            header.set_mtime(0);
            header.set_cksum();
            builder.append_data(&mut header, path, *data).unwrap();
        }
        builder.into_inner().unwrap()
    }

    #[test]
    fn gc_preserves_pinned_images_and_shared_layers_while_evicting_oldest_first() {
        let root = temp_dir("pinned-and-shared");
        let mut store = ErofsLayerStore::open(&root).expect("open store");

        // Shared base layer + 3 distinct top layers.
        let base_tar = build_tar(&[("etc/os-release", b"alpine\n")]);
        let old_top_tar = build_tar(&[("app/old.bin", &[0x11u8; 6_000])]);
        let mid_top_tar = build_tar(&[("app/mid.bin", &[0x22u8; 6_000])]);
        let new_top_tar = build_tar(&[("app/new.bin", &[0x33u8; 6_000])]);

        let base = store
            .ingest_layer_stream(
                &base_tar[..],
                &IngestLayerRequest::with_block_size("img:old", ErofsBlockSize::Kib4),
            )
            .unwrap();
        let old_top = store
            .ingest_layer_stream(
                &old_top_tar[..],
                &IngestLayerRequest::with_block_size("img:old", ErofsBlockSize::Kib4),
            )
            .unwrap();
        store
            .add_ref_with_block_size(&base.record.diff_id, ErofsBlockSize::Kib4, "img:mid")
            .unwrap();
        let mid_top = store
            .ingest_layer_stream(
                &mid_top_tar[..],
                &IngestLayerRequest::with_block_size("img:mid", ErofsBlockSize::Kib4),
            )
            .unwrap();
        store
            .add_ref_with_block_size(&base.record.diff_id, ErofsBlockSize::Kib4, "img:new")
            .unwrap();
        let new_top = store
            .ingest_layer_stream(
                &new_top_tar[..],
                &IngestLayerRequest::with_block_size("img:new", ErofsBlockSize::Kib4),
            )
            .unwrap();

        store
            .record_image(OciImageRecord {
                image_ref: "img:old".to_owned(),
                block_size: ErofsBlockSize::Kib4,
                layer_diff_ids: vec![base.record.diff_id.clone(), old_top.record.diff_id.clone()],
                manifest_digest: None,
                config_digest: None,
                platform: None,
                defaults: None,
                created_unix_s: 100,
            })
            .unwrap();
        store
            .record_image(OciImageRecord {
                image_ref: "img:mid".to_owned(),
                block_size: ErofsBlockSize::Kib4,
                layer_diff_ids: vec![base.record.diff_id.clone(), mid_top.record.diff_id.clone()],
                manifest_digest: None,
                config_digest: None,
                platform: None,
                defaults: None,
                created_unix_s: 200,
            })
            .unwrap();
        store
            .record_image(OciImageRecord {
                image_ref: "img:new".to_owned(),
                block_size: ErofsBlockSize::Kib4,
                layer_diff_ids: vec![base.record.diff_id.clone(), new_top.record.diff_id.clone()],
                manifest_digest: None,
                config_digest: None,
                platform: None,
                defaults: None,
                created_unix_s: 300,
            })
            .unwrap();

        let total_bytes = base.record.erofs_bytes
            + old_top.record.erofs_bytes
            + mid_top.record.erofs_bytes
            + new_top.record.erofs_bytes;
        // Target budget allows base + 2 top layers (so exactly 1 unpinned image should be evicted).
        let target_budget =
            base.record.erofs_bytes + old_top.record.erofs_bytes + new_top.record.erofs_bytes;

        // Pin `img:old` (the oldest!), so `img:mid` (oldest unpinned) must be evicted instead.
        let opts = GcOptions::new().max_bytes(target_budget).pin_ref("img:old");

        // Dry run first: projects exact eviction with ZERO mutations.
        let dry = store.gc(opts.clone().dry_run(true)).expect("dry-run gc");
        assert!(dry.dry_run);
        assert_eq!(dry.before_bytes, total_bytes);
        assert_eq!(dry.after_bytes, target_budget);
        assert_eq!(dry.freed_bytes, mid_top.record.erofs_bytes);
        assert_eq!(dry.removed_images, vec!["img:mid@4k"]);
        assert_eq!(dry.pinned_images_protected, vec!["img:old@4k"]);
        assert_eq!(dry.retained_images, vec!["img:new@4k", "img:old@4k"]);
        assert!(mid_top.blob_path.exists(), "dry-run must not unlink blobs");
        assert!(
            store
                .get_image("img:mid", ErofsBlockSize::Kib4)
                .unwrap()
                .is_some(),
            "dry-run must not mutate index.json"
        );

        // Live GC run: evicts `img:mid`, preserves shared `base`, `img:old`, and `img:new`.
        let live = store.gc(opts).expect("live gc");
        assert!(!live.dry_run);
        assert_eq!(live.before_bytes, total_bytes);
        assert_eq!(live.after_bytes, target_budget);
        assert_eq!(live.freed_bytes, mid_top.record.erofs_bytes);
        assert_eq!(live.removed_images, vec!["img:mid@4k"]);
        assert_eq!(live.pinned_images_protected, vec!["img:old@4k"]);
        assert_eq!(live.retained_images, vec!["img:new@4k", "img:old@4k"]);
        assert!(!mid_top.blob_path.exists(), "evicted unique layer deleted");
        assert!(base.blob_path.exists(), "shared base layer preserved");
        assert!(old_top.blob_path.exists(), "pinned image layer preserved");
        assert!(
            new_top.blob_path.exists(),
            "newer surviving image preserved"
        );
        assert!(
            store
                .get_image("img:mid", ErofsBlockSize::Kib4)
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .get_image("img:old", ErofsBlockSize::Kib4)
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .get_image("img:new", ErofsBlockSize::Kib4)
                .unwrap()
                .is_some()
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn gc_supports_block_size_specific_pins_deterministic_tie_break_and_orphans() {
        let root = temp_dir("block-pin-tie-break");
        let mut store = ErofsLayerStore::open(&root).expect("open store");

        let tar_a = build_tar(&[("a.txt", b"alpha")]);
        let tar_b = build_tar(&[("b.txt", b"beta")]);
        let a_4k = store
            .ingest_layer_stream(
                &tar_a[..],
                &IngestLayerRequest::with_block_size("svc:db", ErofsBlockSize::Kib4),
            )
            .unwrap();
        let a_16k = store
            .ingest_layer_stream(
                &tar_a[..],
                &IngestLayerRequest::with_block_size("svc:db", ErofsBlockSize::Kib16),
            )
            .unwrap();
        let b_4k = store
            .ingest_layer_stream(
                &tar_b[..],
                &IngestLayerRequest::with_block_size("svc:api", ErofsBlockSize::Kib4),
            )
            .unwrap();

        // Identical timestamps to verify deterministic lexicographical key tie-breaking.
        store
            .record_image(OciImageRecord {
                image_ref: "svc:db".to_owned(),
                block_size: ErofsBlockSize::Kib4,
                layer_diff_ids: vec![a_4k.record.diff_id.clone()],
                manifest_digest: None,
                config_digest: None,
                platform: None,
                defaults: None,
                created_unix_s: 500,
            })
            .unwrap();
        store
            .record_image(OciImageRecord {
                image_ref: "svc:db".to_owned(),
                block_size: ErofsBlockSize::Kib16,
                layer_diff_ids: vec![a_16k.record.diff_id.clone()],
                manifest_digest: None,
                config_digest: None,
                platform: None,
                defaults: None,
                created_unix_s: 500,
            })
            .unwrap();
        store
            .record_image(OciImageRecord {
                image_ref: "svc:api".to_owned(),
                block_size: ErofsBlockSize::Kib4,
                layer_diff_ids: vec![b_4k.record.diff_id.clone()],
                manifest_digest: None,
                config_digest: None,
                platform: None,
                defaults: None,
                created_unix_s: 500,
            })
            .unwrap();

        // Plant an unindexed orphan blob.
        let orphan_name = format!("{}.4k.erofs", "e".repeat(64));
        let orphan_path = root.join("blobs").join("sha256").join(&orphan_name);
        fs::write(&orphan_path, vec![0u8; 4096]).unwrap();

        // Pin ONLY `svc:db@16k`. With max_bytes = 0, both `svc:api@4k` and `svc:db@4k` must
        // be evicted in deterministic key order ("svc:api@4k" before "svc:db@4k"), while
        // `svc:db@16k` is protected and the orphan blob is swept.
        let report = store
            .gc(GcOptions::new()
                .max_bytes(0)
                .pin_ref(image_index_key("svc:db", ErofsBlockSize::Kib16)))
            .expect("gc");

        assert_eq!(report.pinned_images_protected, vec!["svc:db@16k"]);
        assert_eq!(report.retained_images, vec!["svc:db@16k"]);
        assert_eq!(report.removed_images, vec!["svc:api@4k", "svc:db@4k"]);
        assert_eq!(report.removed_orphan_blobs, 1);
        assert!(report.removed_blobs.contains(&orphan_name));
        assert!(!orphan_path.exists());
        assert!(!a_4k.blob_path.exists());
        assert!(!b_4k.blob_path.exists());
        assert!(a_16k.blob_path.exists());
        assert_eq!(report.after_bytes, a_16k.record.erofs_bytes);
        assert_eq!(report.before_bytes - report.after_bytes, report.freed_bytes);

        // Also verify an external non-image owner ref (e.g. an active container runtime ref)
        // protects its layer even when an image referencing it is evicted under max_bytes = 0.
        let tar_c = build_tar(&[("c.txt", b"gamma")]);
        let c_4k = store
            .ingest_layer_stream(
                &tar_c[..],
                &IngestLayerRequest::with_block_size("svc:worker", ErofsBlockSize::Kib4),
            )
            .unwrap();
        store
            .add_ref_with_block_size(
                &c_4k.record.diff_id,
                ErofsBlockSize::Kib4,
                "runtime:active-vm-1",
            )
            .unwrap();
        store
            .record_image(OciImageRecord {
                image_ref: "svc:worker".to_owned(),
                block_size: ErofsBlockSize::Kib4,
                layer_diff_ids: vec![c_4k.record.diff_id.clone()],
                manifest_digest: None,
                config_digest: None,
                platform: None,
                defaults: None,
                created_unix_s: 600,
            })
            .unwrap();
        let report_active = store
            .gc(GcOptions {
                max_bytes: Some(0),
                pinned_refs: BTreeSet::from(["svc:db@16k".to_owned()]),
                dry_run: false,
            })
            .unwrap();
        assert_eq!(report_active.removed_images, vec!["svc:worker@4k"]);
        assert!(
            store
                .get_layer_with_block_size(&c_4k.record.diff_id, ErofsBlockSize::Kib4)
                .unwrap()
                .is_some(),
            "layer with active non-image owner ref must not be deleted"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn gc_persists_index_atomically_before_unlinking_blobs() {
        let root = temp_dir("crash-safe-order");
        let mut store = ErofsLayerStore::open(&root).expect("open store");

        let tar_bytes = build_tar(&[("etc/crash.txt", b"hello\n")]);
        let ingested = store
            .ingest_layer_stream(
                &tar_bytes[..],
                &IngestLayerRequest::with_block_size("img:crash", ErofsBlockSize::Kib4),
            )
            .unwrap();
        store
            .record_image(OciImageRecord {
                image_ref: "img:crash".to_owned(),
                block_size: ErofsBlockSize::Kib4,
                layer_diff_ids: vec![ingested.record.diff_id.clone()],
                manifest_digest: None,
                config_digest: None,
                platform: None,
                defaults: None,
                created_unix_s: 10,
            })
            .unwrap();

        // Make store root read-only so `index.save_atomic` fails before any blob unlink can happen.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let orig_perms = fs::metadata(&root).unwrap().permissions();
            fs::set_permissions(&root, fs::Permissions::from_mode(0o555)).unwrap();

            let res = store.gc(GcOptions::new().max_bytes(0));
            // Restore permissions immediately before asserting so cleanup always succeeds.
            fs::set_permissions(&root, orig_perms).unwrap();

            assert!(
                res.is_err(),
                "GC must fail when atomic index.json commit cannot be written"
            );
            assert!(
                ingested.blob_path.exists(),
                "blob MUST NOT be unlinked if index.json atomic persistence failed"
            );
            assert!(
                store
                    .get_image("img:crash", ErofsBlockSize::Kib4)
                    .unwrap()
                    .is_some(),
                "index.json must remain intact after failed atomic save"
            );
        }

        let _ = fs::remove_dir_all(&root);
    }
}
