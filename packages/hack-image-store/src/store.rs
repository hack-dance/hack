//! Shared host content-addressed OCI + 16 KiB-aligned EROFS layer store.
//!
//! Directory layout under `$HACK_STATE_ROOT/shared/erofs/` (or any custom root):
//!
//! ```text
//! <root>/
//! ├── blobs/
//! │   └── sha256/
//! │       └── <diff_id_hex>.erofs   # immutable 16 KiB-aligned EROFS image (mode 0o444)
//! ├── tmp/                          # staging area for in-flight single-pass builds
//! └── index.json                    # crash-safe atomic JSON manifest + refcounts
//! ```
//!
//! ## Single-pass streaming ingestion
//! [`ErofsLayerStore::ingest_layer_stream`] reads the compressed OCI layer stream **once**,
//! hashing compressed bytes on the fly, decompressing (gzip / zstd / plain tar), hashing the
//! uncompressed tar stream (`diff_id`) on the fly, and streaming file payloads directly into
//! 16 KiB-aligned EROFS blocks on disk—zero temporary tar files and zero double decompression.
//!
//! ## Commit & recovery points
//! - Blob publication: write to `tmp/<unique>.erofs.tmp` → `sync_all` → chmod `0o444` →
//!   atomic `rename` into `blobs/sha256/<diff_id_hex>.erofs` → `fsync` parent dir.
//! - Index publication: write to `.index.json.tmp.<pid>.<seq>` → `sync_all` → atomic `rename`
//!   over `index.json` → `fsync` parent dir.
//! - GC commit point: unreferenced records are removed from `index.json` and persisted
//!   **before** unlinking their `.erofs` blobs; orphan blobs and orphan temp files left by
//!   an earlier crash are swept during [`ErofsLayerStore::gc_unreferenced`].

use crate::erofs::{
    ErofsBuildOptions, ErofsStreamWriter, ErofsSummary, verify_erofs_header, verify_erofs_image,
};
use crate::error::StoreError;
use crate::index::{
    LayerIndex, LayerRecord, blob_path_for_hex, format_sha256_digest, is_valid_sha256_hex,
    sync_dir, validate_owner_ref, validate_sha256_digest,
};
use flate2::read::MultiGzDecoder;
use ruzstd::decoding::{
    StreamingDecoder,
    errors::{FrameDecoderError, ReadFrameHeaderError},
};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static INGEST_SEQ: AtomicU64 = AtomicU64::new(1);

const GZIP_MAGIC: [u8; 2] = [0x1F, 0x8B];
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
const ZSTD_SKIP_MAGIC_TAIL: [u8; 3] = [0x2A, 0x4D, 0x18];
const HASH_READ_BUF_SIZE: usize = 64 * 1024;
const MAX_TRAILING_DRAIN_BYTES: u64 = 16 * 1024 * 1024;

/// Compression format of an incoming OCI layer stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LayerCompression {
    /// Automatically detect gzip, zstd, or plain uncompressed tar by peeking the stream prefix.
    #[default]
    Auto,
    /// Gzip-compressed tar stream (supports concatenated multi-member gzip streams).
    Gzip,
    /// Zstandard-compressed tar stream (supports multi-frame and skippable zstd streams).
    Zstd,
    /// Uncompressed raw tar stream.
    Plain,
}

/// Parameters for [`ErofsLayerStore::ingest_layer_stream`].
#[derive(Debug, Clone)]
pub struct IngestLayerRequest {
    /// Optional expected uncompressed tar `diff_id` (`"sha256:..."`).
    ///
    /// When supplied and already present with a valid on-disk EROFS blob, ingestion
    /// short-circuits before reading the stream, increments refcount, and returns
    /// `deduplicated = true`.
    pub expected_diff_id: Option<String>,
    /// Optional expected compressed stream digest (`"sha256:..."`), verified during
    /// single-pass streaming if the layer is not already cached.
    pub expected_compressed_digest: Option<String>,
    /// Stream compression codec (defaults to [`LayerCompression::Auto`]).
    pub compression: LayerCompression,
    /// Owner reference ID (e.g. image digest or VM lease ID) pinning this layer against GC.
    pub owner_ref: String,
    /// EROFS image builder options and safety bounds.
    pub build_options: ErofsBuildOptions,
}

impl IngestLayerRequest {
    /// Create a default auto-detected ingestion request pinned to `owner_ref`.
    pub fn new(owner_ref: impl Into<String>) -> Self {
        Self {
            expected_diff_id: None,
            expected_compressed_digest: None,
            compression: LayerCompression::Auto,
            owner_ref: owner_ref.into(),
            build_options: ErofsBuildOptions::default(),
        }
    }
}

/// Result returned by [`ErofsLayerStore::ingest_layer_stream`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestLayerResult {
    /// Indexed layer metadata (including updated `refs`).
    pub record: LayerRecord,
    /// Path to the immutable 16 KiB-aligned `.erofs` blob on disk.
    pub blob_path: PathBuf,
    /// `true` if an existing verified EROFS blob was reused without rebuilding.
    pub deduplicated: bool,
}

/// Summary of resources reclaimed by [`ErofsLayerStore::gc_unreferenced`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GcReport {
    /// `diff_id`s of indexed layers whose refcount was zero and were removed.
    pub removed_layers: Vec<String>,
    /// Total bytes reclaimed across removed blobs and orphan files.
    pub reclaimed_bytes: u64,
    /// Count of unindexed orphan `.erofs` blobs swept from `blobs/sha256/`.
    pub removed_orphan_blobs: usize,
    /// Count of leftover staging temp files swept from `tmp/`.
    pub removed_orphan_temps: usize,
}

/// Shared host content-addressed OCI + 16 KiB-aligned EROFS layer store.
///
/// In-process mutations are serialized via an internal mutex; on-disk updates use
/// atomic temp-file + `sync_all` + rename publication for crash safety.
#[derive(Debug)]
pub struct ErofsLayerStore {
    root: PathBuf,
    mutation_lock: Mutex<()>,
}

impl ErofsLayerStore {
    /// Open or initialize the store at `root`, ensuring `blobs/sha256/` and `tmp/` exist.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let root = root.into();
        let blobs_dir = root.join("blobs").join("sha256");
        let tmp_dir = root.join("tmp");
        fs::create_dir_all(&blobs_dir).map_err(|e| {
            StoreError::io("failed to create EROFS blobs directory", Some(blobs_dir), e)
        })?;
        fs::create_dir_all(&tmp_dir).map_err(|e| {
            StoreError::io("failed to create EROFS tmp directory", Some(tmp_dir), e)
        })?;

        let store = Self {
            root,
            mutation_lock: Mutex::new(()),
        };
        // Validate existing index.json upfront so corruption surfaces immediately.
        let _ = LayerIndex::load(&store.index_path())?;
        Ok(store)
    }

    /// Open the default shared host store at `$HACK_STATE_ROOT/shared/erofs/`
    /// (falling back to `$HOME/.hack/shared/erofs/`).
    pub fn open_default() -> Result<Self, StoreError> {
        let root = default_store_root()?;
        Self::open(root)
    }

    /// Root directory of this layer store.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Path to `index.json`.
    pub fn index_path(&self) -> PathBuf {
        self.root.join("index.json")
    }

    /// Compute the canonical blob path for a validated `diff_id` (`"sha256:..."`).
    pub fn blob_path(&self, diff_id: &str) -> Result<PathBuf, StoreError> {
        let hex = validate_sha256_digest(diff_id)?;
        Ok(blob_path_for_hex(&self.root, hex))
    }

    /// Read-only lookup of a layer record and its on-disk blob path.
    pub fn get_layer(&self, diff_id: &str) -> Result<Option<(LayerRecord, PathBuf)>, StoreError> {
        let hex = validate_sha256_digest(diff_id)?;
        let index = LayerIndex::load(&self.index_path())?;
        Ok(index
            .layers
            .get(diff_id)
            .cloned()
            .map(|rec| (rec, blob_path_for_hex(&self.root, hex))))
    }

    /// Read-only snapshot of all indexed layers in deterministic `diff_id` order.
    pub fn list_layers(&self) -> Result<Vec<LayerRecord>, StoreError> {
        let index = LayerIndex::load(&self.index_path())?;
        Ok(index.layers.into_values().collect())
    }

    /// Run full EROFS structural verification on a stored layer blob.
    pub fn verify_layer(&self, diff_id: &str) -> Result<ErofsSummary, StoreError> {
        let Some((_, path)) = self.get_layer(diff_id)? else {
            return Err(StoreError::LayerNotFound {
                diff_id: diff_id.to_owned(),
            });
        };
        verify_erofs_image(&path)
    }

    /// Ingest an OCI layer stream in a single streaming pass, deduplicating by `diff_id`.
    ///
    /// - If `request.expected_diff_id` already exists in the store and its `.erofs` blob
    ///   passes [`verify_erofs_header`], increments the reference count immediately and
    ///   returns `deduplicated: true` without reading `reader`.
    /// - Otherwise, streams `reader` once: hashing compressed bytes, decompressing, hashing
    ///   uncompressed tar bytes (`diff_id`), and writing 16 KiB-aligned EROFS blocks directly
    ///   to a staging file before atomically publishing the immutable `0o444` blob and
    ///   updating `index.json`.
    pub fn ingest_layer_stream<R: Read>(
        &self,
        reader: R,
        request: &IngestLayerRequest,
    ) -> Result<IngestLayerResult, StoreError> {
        validate_owner_ref(&request.owner_ref)?;
        if let Some(expected) = &request.expected_diff_id {
            validate_sha256_digest(expected)?;
        }
        if let Some(expected_comp) = &request.expected_compressed_digest {
            validate_sha256_digest(expected_comp)?;
        }

        // Fast-path deduplication before touching the network/stream reader.
        if let Some(expected_diff_id) = &request.expected_diff_id
            && let Some(hit) = self.try_dedup_hit(expected_diff_id, &request.owner_ref)?
        {
            return Ok(hit);
        }

        // Stage build into a unique temporary file under `<root>/tmp/`.
        let seq = INGEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let staging_path = self
            .root
            .join("tmp")
            .join(format!("ingest-{}-{seq}.erofs.tmp", std::process::id()));
        let mut temp_guard = TempFileGuard::new(staging_path.clone());

        let staging_file = File::options()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&staging_path)
            .map_err(|e| {
                StoreError::io(
                    "failed to create EROFS staging file",
                    Some(staging_path.clone()),
                    e,
                )
            })?;

        let mut writer = ErofsStreamWriter::new(staging_file, request.build_options.clone())?;

        // Single-pass pipeline:
        //   reader -> HashingReader (compressed_digest) -> BufReader -> Decompressor
        //          -> HashingReader (diff_id) -> tar::Archive -> ErofsStreamWriter
        let mut compressed_buf =
            BufReader::with_capacity(HASH_READ_BUF_SIZE, HashingReader::new(reader));
        let codec = resolve_compression(&mut compressed_buf, request.compression)?;

        let diff_id_bytes = match codec {
            ResolvedCompression::Plain => {
                let mut uncompressed = HashingReader::new(&mut compressed_buf);
                writer.ingest_tar_archive(&mut uncompressed)?;
                drain_bounded(&mut uncompressed, MAX_TRAILING_DRAIN_BYTES)?;
                uncompressed.finalize_bytes()
            }
            ResolvedCompression::Gzip => {
                let gz = MultiGzDecoder::new(&mut compressed_buf);
                let mut uncompressed = HashingReader::new(gz);
                writer.ingest_tar_archive(&mut uncompressed)?;
                drain_bounded(&mut uncompressed, MAX_TRAILING_DRAIN_BYTES)?;
                uncompressed.finalize_bytes()
            }
            ResolvedCompression::Zstd => {
                let zstd = MultiZstdDecoder::new(&mut compressed_buf);
                let mut uncompressed = HashingReader::new(zstd);
                writer.ingest_tar_archive(&mut uncompressed)?;
                drain_bounded(&mut uncompressed, MAX_TRAILING_DRAIN_BYTES)?;
                uncompressed.finalize_bytes()
            }
        };

        // Drain any remaining trailing bytes in the compressed stream so compressed_digest
        // hashes 100% of the caller's stream.
        drain_bounded(&mut compressed_buf, MAX_TRAILING_DRAIN_BYTES)?;
        let compressed_bytes = compressed_buf.into_inner().finalize_bytes();

        let diff_id = format_sha256_digest(&diff_id_bytes);
        let compressed_digest = format_sha256_digest(&compressed_bytes);

        if let Some(expected_comp) = &request.expected_compressed_digest
            && expected_comp != &compressed_digest
        {
            return Err(StoreError::DigestMismatch {
                kind: "compressed_digest",
                expected: expected_comp.clone(),
                actual: compressed_digest,
            });
        }
        if let Some(expected_diff) = &request.expected_diff_id
            && expected_diff != &diff_id
        {
            return Err(StoreError::DigestMismatch {
                kind: "diff_id",
                expected: expected_diff.clone(),
                actual: diff_id,
            });
        }

        // Second dedup check (handles `expected_diff_id == None` and concurrent races).
        if let Some(hit) = self.try_dedup_hit(&diff_id, &request.owner_ref)? {
            return Ok(hit);
        }

        // Finalize EROFS superblock with deterministic UUID derived from `diff_id`.
        let (mut finalized_file, report) = writer.finish(diff_id.as_bytes())?;

        // Compute SHA-256 of the finalized EROFS image sequentially from hot page cache.
        let erofs_sha256 = hash_file_sha256(&mut finalized_file, &staging_path)?;

        finalized_file.sync_all().map_err(|e| {
            StoreError::io(
                "failed to fsync finalized EROFS blob",
                Some(staging_path.clone()),
                e,
            )
        })?;
        drop(finalized_file);

        // Sanity-check finalized header before publishing.
        let header = verify_erofs_header(&staging_path)?;
        if header.image_bytes != report.image_bytes {
            return Err(StoreError::invalid_erofs(
                Some(staging_path),
                "finalized EROFS image size diverged from build report",
            ));
        }

        // Mark immutable read-only (0o444) before atomic publication.
        set_readonly_mode(&staging_path)?;

        let diff_id_hex = validate_sha256_digest(&diff_id)?;
        let target_blob_path = blob_path_for_hex(&self.root, diff_id_hex);
        let blobs_dir = self.root.join("blobs").join("sha256");

        let _guard = self
            .mutation_lock
            .lock()
            .map_err(|_| StoreError::LockPoisoned)?;
        let mut index = LayerIndex::load(&self.index_path())?;

        // Final recheck under lock in case another writer published while we were building.
        if let Some(existing) = index.layers.get_mut(&diff_id)
            && verify_erofs_header(&target_blob_path).is_ok()
        {
            existing.refs.insert(request.owner_ref.clone());
            let record = existing.clone();
            index.save_atomic(&self.index_path())?;
            return Ok(IngestLayerResult {
                record,
                blob_path: target_blob_path,
                deduplicated: true,
            });
        }

        // Atomic blob publication into blobs/sha256/<diff_id>.erofs.
        fs::rename(&staging_path, &target_blob_path).map_err(|e| {
            StoreError::io(
                "failed to atomically publish EROFS blob",
                Some(target_blob_path.clone()),
                e,
            )
        })?;
        temp_guard.disarm();
        sync_dir(&blobs_dir)?;

        let mut refs = BTreeSet::new();
        refs.insert(request.owner_ref.clone());
        let record = LayerRecord {
            diff_id: diff_id.clone(),
            compressed_digest,
            erofs_sha256,
            erofs_bytes: report.image_bytes,
            unpacked_bytes: report.unpacked_bytes,
            entry_count: report.inos,
            refs,
            created_unix_s: unix_now_s(),
        };
        index.layers.insert(diff_id, record.clone());
        index.save_atomic(&self.index_path())?;

        Ok(IngestLayerResult {
            record,
            blob_path: target_blob_path,
            deduplicated: false,
        })
    }

    /// Add an owner reference to an existing indexed layer, verifying its blob header first.
    pub fn add_ref(&self, diff_id: &str, owner_ref: &str) -> Result<LayerRecord, StoreError> {
        let hex = validate_sha256_digest(diff_id)?;
        validate_owner_ref(owner_ref)?;

        let _guard = self
            .mutation_lock
            .lock()
            .map_err(|_| StoreError::LockPoisoned)?;
        let mut index = LayerIndex::load(&self.index_path())?;
        let Some(record) = index.layers.get_mut(diff_id) else {
            return Err(StoreError::LayerNotFound {
                diff_id: diff_id.to_owned(),
            });
        };

        let blob_path = blob_path_for_hex(&self.root, hex);
        verify_erofs_header(&blob_path)?;

        record.refs.insert(owner_ref.to_owned());
        let updated = record.clone();
        index.save_atomic(&self.index_path())?;
        Ok(updated)
    }

    /// Release an owner reference from a stored layer.
    ///
    /// Returns the updated [`LayerRecord`] (or `Ok(None)` if the layer does not exist).
    /// Blobs whose refcount reaches zero are reclaimed on the next [`Self::gc_unreferenced`].
    pub fn release_ref(
        &self,
        diff_id: &str,
        owner_ref: &str,
    ) -> Result<Option<LayerRecord>, StoreError> {
        validate_sha256_digest(diff_id)?;
        validate_owner_ref(owner_ref)?;

        let _guard = self
            .mutation_lock
            .lock()
            .map_err(|_| StoreError::LockPoisoned)?;
        let mut index = LayerIndex::load(&self.index_path())?;
        let Some(record) = index.layers.get_mut(diff_id) else {
            return Ok(None);
        };
        record.refs.remove(owner_ref);
        let updated = record.clone();
        index.save_atomic(&self.index_path())?;
        Ok(Some(updated))
    }

    /// Release `owner_ref` from every layer in the store. Returns the number of layers updated.
    pub fn release_owner_refs(&self, owner_ref: &str) -> Result<usize, StoreError> {
        validate_owner_ref(owner_ref)?;

        let _guard = self
            .mutation_lock
            .lock()
            .map_err(|_| StoreError::LockPoisoned)?;
        let mut index = LayerIndex::load(&self.index_path())?;
        let mut touched = 0usize;
        for record in index.layers.values_mut() {
            if record.refs.remove(owner_ref) {
                touched += 1;
            }
        }
        if touched > 0 {
            index.save_atomic(&self.index_path())?;
        }
        Ok(touched)
    }

    /// Garbage-collect unreferenced layers, orphan blobs, and orphan staging temp files.
    ///
    /// Crash-safety order:
    /// 1. Under lock, reload `index.json` and identify all records with `refs.is_empty()`.
    /// 2. Remove those records from `index.json` and atomically persist `index.json` first
    ///    (commit point—no future reader can observe a dangling index entry).
    /// 3. Unlink the removed blobs.
    /// 4. Sweep any unindexed `.erofs` blobs in `blobs/sha256/` (left behind if a prior
    ///    crash occurred between blob rename and index persistence).
    /// 5. Sweep leftover staging temp files in `tmp/`.
    pub fn gc_unreferenced(&self) -> Result<GcReport, StoreError> {
        let _guard = self
            .mutation_lock
            .lock()
            .map_err(|_| StoreError::LockPoisoned)?;
        let mut index = LayerIndex::load(&self.index_path())?;
        let mut report = GcReport::default();

        let to_remove: Vec<String> = index
            .layers
            .iter()
            .filter(|(_, rec)| rec.refs.is_empty())
            .map(|(k, _)| k.clone())
            .collect();

        if !to_remove.is_empty() {
            for diff_id in &to_remove {
                index.layers.remove(diff_id);
            }
            // Commit index update BEFORE unlinking blobs.
            index.save_atomic(&self.index_path())?;

            for diff_id in to_remove {
                if let Ok(hex) = validate_sha256_digest(&diff_id) {
                    let path = blob_path_for_hex(&self.root, hex);
                    report.reclaimed_bytes = report
                        .reclaimed_bytes
                        .saturating_add(remove_file_counting_bytes(&path)?);
                }
                report.removed_layers.push(diff_id);
            }
        }

        // Sweep unindexed orphan `.erofs` files from `blobs/sha256/`.
        let blobs_dir = self.root.join("blobs").join("sha256");
        if blobs_dir.exists() {
            let entries = fs::read_dir(&blobs_dir).map_err(|e| {
                StoreError::io(
                    "failed to list EROFS blobs directory",
                    Some(blobs_dir.clone()),
                    e,
                )
            })?;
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
                let Some(stem) = file_name.strip_suffix(".erofs") else {
                    continue;
                };
                if !is_valid_sha256_hex(stem) {
                    continue;
                }
                let diff_id = format!("sha256:{stem}");
                if !index.layers.contains_key(&diff_id) {
                    let bytes = remove_file_counting_bytes(&path)?;
                    report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(bytes);
                    report.removed_orphan_blobs += 1;
                }
            }
        }

        // Sweep orphan staging temp files from `tmp/`.
        let tmp_dir = self.root.join("tmp");
        if tmp_dir.exists() {
            let entries = fs::read_dir(&tmp_dir).map_err(|e| {
                StoreError::io(
                    "failed to list EROFS tmp directory",
                    Some(tmp_dir.clone()),
                    e,
                )
            })?;
            for entry_res in entries {
                let entry = entry_res.map_err(|e| {
                    StoreError::io(
                        "failed reading EROFS tmp dir entry",
                        Some(tmp_dir.clone()),
                        e,
                    )
                })?;
                let path = entry.path();
                if path.is_file() {
                    let bytes = remove_file_counting_bytes(&path)?;
                    report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(bytes);
                    report.removed_orphan_temps += 1;
                }
            }
        }

        Ok(report)
    }

    fn try_dedup_hit(
        &self,
        diff_id: &str,
        owner_ref: &str,
    ) -> Result<Option<IngestLayerResult>, StoreError> {
        let hex = validate_sha256_digest(diff_id)?;
        let blob_path = blob_path_for_hex(&self.root, hex);

        let _guard = self
            .mutation_lock
            .lock()
            .map_err(|_| StoreError::LockPoisoned)?;
        let mut index = LayerIndex::load(&self.index_path())?;
        let Some(existing) = index.layers.get_mut(diff_id) else {
            return Ok(None);
        };

        // Recheck on-disk blob integrity before trusting the cache hit.
        if verify_erofs_header(&blob_path).is_err() {
            return Ok(None);
        }

        let changed = existing.refs.insert(owner_ref.to_owned());
        let record = existing.clone();
        if changed {
            index.save_atomic(&self.index_path())?;
        }

        Ok(Some(IngestLayerResult {
            record,
            blob_path,
            deduplicated: true,
        }))
    }
}

fn default_store_root() -> Result<PathBuf, StoreError> {
    if let Ok(state_root) = std::env::var("HACK_STATE_ROOT")
        && !state_root.trim().is_empty()
    {
        return Ok(PathBuf::from(state_root).join("shared").join("erofs"));
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return Ok(PathBuf::from(home)
            .join(".hack")
            .join("shared")
            .join("erofs"));
    }
    Err(StoreError::io(
        "neither HACK_STATE_ROOT nor HOME is set to locate shared EROFS store",
        None,
        io::Error::new(io::ErrorKind::NotFound, "missing state root env var"),
    ))
}

#[derive(Debug, Clone, Copy)]
enum ResolvedCompression {
    Plain,
    Gzip,
    Zstd,
}

fn resolve_compression<R: BufRead>(
    reader: &mut R,
    requested: LayerCompression,
) -> Result<ResolvedCompression, StoreError> {
    match requested {
        LayerCompression::Plain => Ok(ResolvedCompression::Plain),
        LayerCompression::Gzip => Ok(ResolvedCompression::Gzip),
        LayerCompression::Zstd => Ok(ResolvedCompression::Zstd),
        LayerCompression::Auto => {
            let prefix = reader
                .fill_buf()
                .map_err(|e| StoreError::io("failed peeking layer stream header", None, e))?;
            if prefix.len() >= 2 && prefix[0..2] == GZIP_MAGIC {
                Ok(ResolvedCompression::Gzip)
            } else if prefix.len() >= 4
                && (prefix[0..4] == ZSTD_MAGIC
                    || ((prefix[0] & 0xF0) == 0x50 && prefix[1..4] == ZSTD_SKIP_MAGIC_TAIL))
            {
                Ok(ResolvedCompression::Zstd)
            } else {
                Ok(ResolvedCompression::Plain)
            }
        }
    }
}

/// Transparent SHA-256 hashing pass-through reader.
struct HashingReader<R> {
    inner: R,
    hasher: Sha256,
}

impl<R: Read> HashingReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
        }
    }

    fn finalize_bytes(self) -> [u8; 32] {
        let digest = self.hasher.finalize();
        let mut out = [0u8; 32];
        out.copy_from_slice(&digest);
        out
    }
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.hasher.update(&buf[..n]);
        }
        Ok(n)
    }
}

/// Multi-frame Zstandard streaming decoder supporting concatenated frames and skip frames.
struct MultiZstdDecoder<R: BufRead> {
    state: ZstdState<R>,
}

enum ZstdState<R: BufRead> {
    Idle(R),
    Active(Box<StreamingDecoder<R, ruzstd::decoding::FrameDecoder>>),
    Done,
}

impl<R: BufRead> MultiZstdDecoder<R> {
    fn new(reader: R) -> Self {
        Self {
            state: ZstdState::Idle(reader),
        }
    }
}

impl<R: BufRead> Read for MultiZstdDecoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match std::mem::replace(&mut self.state, ZstdState::Done) {
                ZstdState::Done => return Ok(0),
                ZstdState::Active(mut decoder) => {
                    let n = decoder.read(buf)?;
                    if n > 0 {
                        self.state = ZstdState::Active(decoder);
                        return Ok(n);
                    }
                    // Frame finished; recover underlying reader and check for another frame.
                    let reader = decoder.into_inner();
                    self.state = ZstdState::Idle(reader);
                }
                ZstdState::Idle(mut reader) => {
                    let available = reader.fill_buf()?;
                    if available.is_empty() {
                        self.state = ZstdState::Done;
                        return Ok(0);
                    }
                    // Handle RFC 8878 skippable frames (magic 0x184D2A50..=0x184D2A5F) directly
                    // so we retain ownership of `reader` for subsequent frames.
                    if available.len() >= 4
                        && (available[0] & 0xF0) == 0x50
                        && available[1..4] == ZSTD_SKIP_MAGIC_TAIL
                    {
                        let mut skip_hdr = [0u8; 8];
                        reader.read_exact(&mut skip_hdr)?;
                        let skip_len = u32::from_le_bytes([
                            skip_hdr[4],
                            skip_hdr[5],
                            skip_hdr[6],
                            skip_hdr[7],
                        ]);
                        let copied = io::copy(
                            &mut (&mut reader).take(u64::from(skip_len)),
                            &mut io::sink(),
                        )?;
                        if copied != u64::from(skip_len) {
                            return Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "truncated zstd skippable frame",
                            ));
                        }
                        self.state = ZstdState::Idle(reader);
                        continue;
                    }
                    match StreamingDecoder::new(reader) {
                        Ok(decoder) => {
                            self.state = ZstdState::Active(Box::new(decoder));
                        }
                        Err(FrameDecoderError::ReadFrameHeaderError(
                            ReadFrameHeaderError::SkipFrame { length, .. },
                        )) => {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("unexpected zstd skip frame ({length} bytes)"),
                            ));
                        }
                        Err(err) => {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("zstd frame header decode failed: {err}"),
                            ));
                        }
                    }
                }
            }
        }
    }
}

fn drain_bounded<R: Read>(reader: &mut R, max_bytes: u64) -> Result<(), StoreError> {
    let mut buf = [0u8; 8192];
    let mut total = 0u64;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| StoreError::io("failed draining trailing layer stream bytes", None, e))?;
        if n == 0 {
            return Ok(());
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(StoreError::LimitExceeded {
                limit: "max_trailing_drain_bytes",
                max: max_bytes,
                actual: total,
            });
        }
    }
}

fn hash_file_sha256(file: &mut File, path: &Path) -> Result<String, StoreError> {
    file.seek(SeekFrom::Start(0)).map_err(|e| {
        StoreError::io(
            "failed to rewind EROFS file for hashing",
            Some(path.to_path_buf()),
            e,
        )
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; HASH_READ_BUF_SIZE];
    loop {
        let n = file.read(&mut buf).map_err(|e| {
            StoreError::io(
                "failed reading EROFS file for hashing",
                Some(path.to_path_buf()),
                e,
            )
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Ok(format_sha256_digest(&digest))
}

fn set_readonly_mode(path: &Path) -> Result<(), StoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o444)).map_err(|e| {
            StoreError::io(
                "failed to set immutable 0o444 permissions on EROFS blob",
                Some(path.to_path_buf()),
                e,
            )
        })?;
    }
    #[cfg(not(unix))]
    {
        let mut perms = fs::metadata(path)
            .map_err(|e| StoreError::io("failed to stat EROFS blob", Some(path.to_path_buf()), e))?
            .permissions();
        perms.set_readonly(true);
        fs::set_permissions(path, perms).map_err(|e| {
            StoreError::io(
                "failed to mark EROFS blob read-only",
                Some(path.to_path_buf()),
                e,
            )
        })?;
    }
    Ok(())
}

fn remove_file_counting_bytes(path: &Path) -> Result<u64, StoreError> {
    let size = match fs::metadata(path) {
        Ok(meta) => meta.len(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => {
            return Err(StoreError::io(
                "failed to stat file before removal",
                Some(path.to_path_buf()),
                err,
            ));
        }
    };
    match fs::remove_file(path) {
        Ok(()) => Ok(size),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(err) => Err(StoreError::io(
            "failed to remove unreferenced EROFS file",
            Some(path.to_path_buf()),
            err,
        )),
    }
}

fn unix_now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// RAII guard that removes a staging temp file if ingestion exits early on error.
struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}
