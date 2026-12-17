//! Shared host content-addressed OCI + 4 KiB / 16 KiB-aligned EROFS layer store.
//!
//! Directory layout under `$HACK_STATE_ROOT/shared/erofs/` (or any custom root):
//!
//! ```text
//! <root>/
//! ├── blobs/
//! │   └── sha256/
//! │       ├── <diff_id_hex>.4k.erofs   # immutable 4 KiB-aligned EROFS image (mode 0o444)
//! │       └── <diff_id_hex>.16k.erofs  # immutable 16 KiB-aligned EROFS image (mode 0o444)
//! ├── tmp/                             # staging area for in-flight single-pass builds
//! └── index.json                       # crash-safe atomic JSON manifest + refcounts (v2)
//! ```
//!
//! A single host store can simultaneously hold and deduplicate 4 KiB (`blkszbits = 12`)
//! and 16 KiB (`blkszbits = 14`) EROFS images for the same OCI layer `diff_id`, keyed by
//! `(diff_id, block_size)` (`"<diff_id>@4k"` and `"<diff_id>@16k"`), serving both 4 KiB
//! guest kernels and 16 KiB Apple Silicon guest kernels without collisions.
//!
//! ## Single-pass streaming ingestion
//! [`ErofsLayerStore::ingest_layer_stream`] reads the compressed OCI layer stream **once**,
//! hashing compressed bytes on the fly, decompressing (gzip / zstd / plain tar), hashing the
//! uncompressed tar stream (`diff_id`) on the fly, and streaming file payloads directly into
//! block-aligned EROFS blocks on disk—zero temporary tar files and zero double decompression.
//!
//! ## Commit & recovery points
//! - Blob publication: write to `tmp/<unique>.erofs.tmp` → `sync_all` → chmod `0o444` →
//!   atomic `rename` into `blobs/sha256/<diff_id_hex>.<4k|16k>.erofs` → `fsync` parent dir.
//! - Index publication: write to `.index.json.tmp.<pid>.<seq>` → `sync_all` → atomic `rename`
//!   over `index.json` → `fsync` parent dir.
//! - GC commit point: unreferenced records are removed from `index.json` and persisted
//!   **before** unlinking their `.erofs` blobs; orphan blobs and orphan temp files left by
//!   an earlier crash are swept during [`ErofsLayerStore::gc_unreferenced`].

use crate::erofs::{
    BoundedStreamReader, EROFS_BLOCK_SIZE_16K, ErofsBlockSize, ErofsBuildOptions,
    ErofsStreamWriter, ErofsSummary, verify_erofs_header_from_block0,
    verify_erofs_header_with_block_size, verify_erofs_image,
};
use crate::error::StoreError;
pub use crate::gc::{GcOptions, GcReport};
use crate::index::{
    LayerIndex, LayerRecord, OciImageRecord, TXN_OWNER_PREFIX, blob_path_for_hex_and_block_size,
    format_sha256_digest, image_index_key, layer_index_key, sync_dir, validate_any_owner_ref,
    validate_owner_ref, validate_sha256_digest,
};
use flate2::read::MultiGzDecoder;
use ruzstd::decoding::{
    StreamingDecoder,
    errors::{FrameDecoderError, ReadFrameHeaderError},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

static INGEST_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) const GZIP_MAGIC: [u8; 2] = [0x1F, 0x8B];
pub(crate) const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
pub(crate) const ZSTD_SKIP_MAGIC_TAIL: [u8; 3] = [0x2A, 0x4D, 0x18];
const HASH_READ_BUF_SIZE: usize = 256 * 1024;
const MAX_TRAILING_DRAIN_BYTES: u64 = 16 * 1024 * 1024;
const STORE_LOCK_FILENAME: &str = "store.lock";
const TXNS_DIR_NAME: &str = "txns";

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
    /// When supplied without `expected_compressed_digest` or `expected_compressed_bytes`,
    /// and already present for `build_options.block_size` with a valid on-disk EROFS blob,
    /// ingestion short-circuits before reading the stream, increments refcount, and returns
    /// `deduplicated = true`.
    ///
    /// When `expected_compressed_digest` or `expected_compressed_bytes` is also provided,
    /// the supplied stream is ALWAYS streamed and cryptographically verified before attaching
    /// any reference or reusing a cached EROFS blob.
    pub expected_diff_id: Option<String>,
    /// Optional expected compressed stream digest (`"sha256:..."`), always verified against
    /// the supplied stream before reusing a cached layer or publishing a new blob.
    pub expected_compressed_digest: Option<String>,
    /// Optional expected exact compressed byte length of the supplied stream, always verified
    /// before reusing a cached layer or publishing a new blob.
    pub expected_compressed_bytes: Option<u64>,
    /// Stream compression codec (defaults to [`LayerCompression::Auto`]).
    pub compression: LayerCompression,
    /// Owner reference ID (e.g. image digest or VM lease ID) pinning this layer against GC.
    pub owner_ref: String,
    /// EROFS image builder options (including `block_size`) and safety bounds.
    pub build_options: ErofsBuildOptions,
}

impl IngestLayerRequest {
    /// Create a default auto-detected ingestion request pinned to `owner_ref`
    /// using the default [`ErofsBlockSize::Kib16`].
    pub fn new(owner_ref: impl Into<String>) -> Self {
        Self {
            expected_diff_id: None,
            expected_compressed_digest: None,
            expected_compressed_bytes: None,
            compression: LayerCompression::Auto,
            owner_ref: owner_ref.into(),
            build_options: ErofsBuildOptions::default(),
        }
    }

    /// Create an auto-detected ingestion request pinned to `owner_ref` targeting `block_size`.
    pub fn with_block_size(owner_ref: impl Into<String>, block_size: ErofsBlockSize) -> Self {
        Self {
            build_options: ErofsBuildOptions {
                block_size,
                ..ErofsBuildOptions::default()
            },
            ..Self::new(owner_ref)
        }
    }
}

/// Result returned by [`ErofsLayerStore::ingest_layer_stream`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IngestLayerResult {
    /// Indexed layer metadata (including `block_size` and updated `refs`).
    pub record: LayerRecord,
    /// Path to the immutable block-aligned `.erofs` blob on disk.
    pub blob_path: PathBuf,
    /// `true` if an existing verified EROFS blob was reused without rebuilding.
    pub deduplicated: bool,
}

/// Read-only inspection entry for a single indexed EROFS layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectedLayer {
    /// Canonical v2 index key (`"<diff_id>@<4k|16k>"`).
    pub key: String,
    /// Layer metadata record.
    pub record: LayerRecord,
    /// Resolved on-disk blob path.
    pub blob_path: PathBuf,
    /// `true` if the immutable `.erofs` blob file exists on disk.
    pub blob_exists: bool,
}

/// Read-only snapshot of store state returned by [`ErofsLayerStore::inspect_root`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StoreInspection {
    /// Store root directory.
    pub store_root: PathBuf,
    /// Validated index schema version.
    pub schema_version: u32,
    /// Total indexed layers across all block sizes.
    pub layer_count: usize,
    /// Count of indexed 4 KiB layers.
    pub layers_4k: usize,
    /// Count of indexed 16 KiB layers.
    pub layers_16k: usize,
    /// Sum of `erofs_bytes` across all indexed layers.
    pub total_erofs_bytes: u64,
    /// Ordered list of indexed layers.
    pub layers: Vec<InspectedLayer>,
}

/// Exclusive store lock guard combining an in-process mutex with a cross-process
/// advisory file lock (`flock`) on `<root>/store.lock`.
pub(crate) struct StoreLockGuard<'a> {
    _in_process: MutexGuard<'a, ()>,
    _lock_file: File,
}

/// Scoped multi-layer ingestion transaction backed by a live exclusive lockfile in
/// `<root>/txns/<id>.lock` and a unique temporary `txn:<id>` owner reference.
///
/// Layers ingested under [`Self::owner_ref`] remain pinned against GC while the transaction
/// is alive. Calling [`Self::commit`] atomically promotes all layer refs to the final owner,
/// removes the temporary transaction token, and publishes all image alias records in a single
/// locked `index.json` commit. Dropping without committing rolls back only the temporary
/// transaction token without releasing any pre-existing references held by the final owner.
#[derive(Debug)]
pub struct StoreTransaction<'a> {
    store: &'a ErofsLayerStore,
    txn_owner_ref: String,
    lock_path: PathBuf,
    lock_file: Option<File>,
    committed: bool,
}

/// Input descriptor for one OCI layer fed into squashed single-disk EROFS ingestion.
pub(crate) struct SquashedLayerSource<'a> {
    pub blob_path: &'a Path,
    pub expected_compressed_digest: &'a str,
    pub expected_compressed_bytes: u64,
    pub expected_diff_id: &'a str,
    pub compression: LayerCompression,
}

impl<'a> StoreTransaction<'a> {
    /// Temporary owner reference token (`"txn:..."`) used while staging layers.
    pub fn owner_ref(&self) -> &str {
        &self.txn_owner_ref
    }

    /// Stage an OCI layer stream under this transaction's live-locked temporary `txn:...`
    /// owner reference.
    ///
    /// Any `request.owner_ref` value supplied by the caller is ignored in favor of this
    /// transaction's own live-locked token so temporary `txn:*` refs are only ever written
    /// through an active [`StoreTransaction`].
    pub fn ingest_layer_stream<R: Read>(
        &self,
        reader: R,
        request: &IngestLayerRequest,
    ) -> Result<IngestLayerResult, StoreError> {
        let mut staged = request.clone();
        staged.owner_ref = self.txn_owner_ref.clone();
        self.store.ingest_layer_stream_internal(reader, &staged)
    }

    /// Stage a squashed single-disk EROFS built by streaming all ordered base-to-top OCI layers
    /// under this transaction's live-locked temporary `txn:...` owner reference.
    pub(crate) fn ingest_squashed_layers(
        &self,
        squashed_diff_id: &str,
        compressed_digest: &str,
        layers: &[SquashedLayerSource<'_>],
        build_options: &ErofsBuildOptions,
    ) -> Result<IngestLayerResult, StoreError> {
        self.store.ingest_squashed_layers_internal(
            squashed_diff_id,
            compressed_digest,
            &self.txn_owner_ref,
            layers,
            build_options,
        )
    }

    /// Atomically promote staged layers from the temporary transaction token to
    /// `final_owner_ref` and record all `images` in a single locked `index.json` commit.
    pub fn commit(
        mut self,
        final_owner_ref: &str,
        layers: &[(String, ErofsBlockSize)],
        images: Vec<OciImageRecord>,
    ) -> Result<(), StoreError> {
        self.store.commit_image_transaction(
            &self.txn_owner_ref,
            final_owner_ref,
            layers,
            images,
        )?;
        self.committed = true;
        let _ = fs::remove_file(&self.lock_path);
        self.lock_file.take();
        Ok(())
    }
}

impl Drop for StoreTransaction<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.store.release_owner_refs_internal(&self.txn_owner_ref);
            let _ = fs::remove_file(&self.lock_path);
        }
        self.lock_file.take();
    }
}

/// Shared host content-addressed OCI + 4 KiB / 16 KiB-aligned EROFS layer store.
///
/// Mutations are serialized both in-process and across independent handles/processes via
/// an exclusive advisory file lock on `<root>/store.lock`. On-disk updates use atomic
/// temp-file + `sync_all` + rename publication for crash safety, and in-flight staging
/// files hold live file locks so concurrent GC only sweeps abandoned crash leftovers.
#[derive(Debug)]
pub struct ErofsLayerStore {
    root: PathBuf,
    mutation_lock: Mutex<()>,
    active_staging: Mutex<BTreeSet<PathBuf>>,
}

impl ErofsLayerStore {
    /// Open or initialize the store at `root`, ensuring `blobs/sha256/`, `tmp/`, and `txns/` exist.
    ///
    /// The store root is canonicalized (symlinks such as macOS `/var` -> `/private/var`
    /// resolved) once the directories exist, so every blob path this store hands out is
    /// canonical and containment checks compare canonical to canonical.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let root = root.into();
        let blobs_dir = root.join("blobs").join("sha256");
        let tmp_dir = root.join("tmp");
        let txns_dir = root.join(TXNS_DIR_NAME);
        fs::create_dir_all(&blobs_dir).map_err(|e| {
            StoreError::io("failed to create EROFS blobs directory", Some(blobs_dir), e)
        })?;
        fs::create_dir_all(&tmp_dir).map_err(|e| {
            StoreError::io("failed to create EROFS tmp directory", Some(tmp_dir), e)
        })?;
        fs::create_dir_all(&txns_dir).map_err(|e| {
            StoreError::io("failed to create EROFS txns directory", Some(txns_dir), e)
        })?;

        let root = fs::canonicalize(&root).map_err(|e| {
            StoreError::io("failed to canonicalize EROFS store root", Some(root), e)
        })?;

        let store = Self {
            root,
            mutation_lock: Mutex::new(()),
            active_staging: Mutex::new(BTreeSet::new()),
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

    /// Read-only inspection of a store root without creating directories or mutating state.
    pub fn inspect_root(root: &Path) -> Result<StoreInspection, StoreError> {
        let meta = fs::metadata(root).map_err(|e| {
            StoreError::io(
                "failed to stat EROFS store root",
                Some(root.to_path_buf()),
                e,
            )
        })?;
        if !meta.is_dir() {
            return Err(StoreError::io(
                "EROFS store root is not a directory",
                Some(root.to_path_buf()),
                io::Error::new(io::ErrorKind::InvalidInput, "not a directory"),
            ));
        }
        let index = LayerIndex::load(&root.join("index.json"))?;
        let mut layers = Vec::with_capacity(index.layers.len());
        let mut layers_4k = 0usize;
        let mut layers_16k = 0usize;
        let mut total_erofs_bytes = 0u64;

        for (key, record) in index.layers {
            match record.block_size {
                ErofsBlockSize::Kib4 => layers_4k += 1,
                ErofsBlockSize::Kib16 => layers_16k += 1,
            }
            total_erofs_bytes = total_erofs_bytes.saturating_add(record.erofs_bytes);
            let blob_path = record.blob_path(root)?;
            let blob_exists = blob_path.is_file();
            layers.push(InspectedLayer {
                key,
                record,
                blob_path,
                blob_exists,
            });
        }

        Ok(StoreInspection {
            store_root: root.to_path_buf(),
            schema_version: index.version,
            layer_count: layers.len(),
            layers_4k,
            layers_16k,
            total_erofs_bytes,
            layers,
        })
    }

    /// Read-only inspection of this store.
    pub fn inspect(&self) -> Result<StoreInspection, StoreError> {
        Self::inspect_root(&self.root)
    }

    /// Root directory of this layer store.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Path to `index.json`.
    pub fn index_path(&self) -> PathBuf {
        self.root.join("index.json")
    }

    fn lock_path(&self) -> PathBuf {
        self.root.join(STORE_LOCK_FILENAME)
    }

    fn txns_dir(&self) -> PathBuf {
        self.root.join(TXNS_DIR_NAME)
    }

    fn open_lock_file(&self) -> Result<File, StoreError> {
        let path = self.lock_path();
        File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| StoreError::io("failed to open EROFS store lock file", Some(path), e))
    }

    pub(crate) fn acquire_store_lock(&self) -> Result<StoreLockGuard<'_>, StoreError> {
        let in_process = self
            .mutation_lock
            .lock()
            .map_err(|_| StoreError::LockPoisoned)?;
        let lock_file = self.open_lock_file()?;
        lock_file.lock().map_err(|e| {
            StoreError::io(
                "failed to acquire exclusive EROFS store lock",
                Some(self.lock_path()),
                e,
            )
        })?;
        Ok(StoreLockGuard {
            _in_process: in_process,
            _lock_file: lock_file,
        })
    }

    pub(crate) fn acquire_store_lock_shared(&self) -> Result<File, StoreError> {
        let lock_file = self.open_lock_file()?;
        lock_file.lock_shared().map_err(|e| {
            StoreError::io(
                "failed to acquire shared EROFS store lock",
                Some(self.lock_path()),
                e,
            )
        })?;
        Ok(lock_file)
    }

    /// Begin a crash-recoverable multi-layer store transaction with a unique live-locked
    /// temporary `txn:...` owner token.
    pub fn begin_transaction(&self, tag: &str) -> Result<StoreTransaction<'_>, StoreError> {
        let clean_tag: String = tag
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(32)
            .collect();
        let prefix = if clean_tag.is_empty() {
            "ingest"
        } else {
            clean_tag.as_str()
        };
        let seq = INGEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let txn_id = format!("{prefix}-{}-{seq}", std::process::id());
        let txn_owner_ref = format!("{TXN_OWNER_PREFIX}{txn_id}");
        validate_any_owner_ref(&txn_owner_ref)?;

        let txns_dir = self.txns_dir();
        fs::create_dir_all(&txns_dir).map_err(|e| {
            StoreError::io(
                "failed to create EROFS txns directory",
                Some(txns_dir.clone()),
                e,
            )
        })?;
        let lock_path = txns_dir.join(format!("{txn_id}.lock"));

        // Hold shared store lock while creating and locking the transaction lockfile so
        // concurrent GC cannot observe an unlocked freshly-created lockfile.
        let _shared = self.acquire_store_lock_shared()?;
        let lock_file = File::options()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| {
                StoreError::io(
                    "failed to create EROFS transaction lockfile",
                    Some(lock_path.clone()),
                    e,
                )
            })?;
        lock_file.lock().map_err(|e| {
            let _ = fs::remove_file(&lock_path);
            StoreError::io(
                "failed to lock EROFS transaction lockfile",
                Some(lock_path.clone()),
                e,
            )
        })?;
        drop(_shared);

        Ok(StoreTransaction {
            store: self,
            txn_owner_ref,
            lock_path,
            lock_file: Some(lock_file),
            committed: false,
        })
    }

    /// Compute the canonical blob path for a validated `diff_id` (`"sha256:..."`)
    /// using the default [`ErofsBlockSize::Kib16`].
    pub fn blob_path(&self, diff_id: &str) -> Result<PathBuf, StoreError> {
        self.blob_path_for(diff_id, ErofsBlockSize::Kib16)
    }

    /// Compute the canonical blob path for a validated `(diff_id, block_size)` pair.
    pub fn blob_path_for(
        &self,
        diff_id: &str,
        block_size: ErofsBlockSize,
    ) -> Result<PathBuf, StoreError> {
        let hex = validate_sha256_digest(diff_id)?;
        Ok(blob_path_for_hex_and_block_size(
            &self.root, hex, block_size,
        ))
    }

    /// Read-only lookup of a 16 KiB layer record and its on-disk blob path.
    pub fn get_layer(&self, diff_id: &str) -> Result<Option<(LayerRecord, PathBuf)>, StoreError> {
        self.get_layer_with_block_size(diff_id, ErofsBlockSize::Kib16)
    }

    /// Read-only lookup of a layer record for `(diff_id, block_size)` and its on-disk blob path.
    pub fn get_layer_with_block_size(
        &self,
        diff_id: &str,
        block_size: ErofsBlockSize,
    ) -> Result<Option<(LayerRecord, PathBuf)>, StoreError> {
        validate_sha256_digest(diff_id)?;
        let index = LayerIndex::load(&self.index_path())?;
        let key = layer_index_key(diff_id, block_size);
        match index.layers.get(&key) {
            Some(rec) => {
                let path = rec.blob_path(&self.root)?;
                Ok(Some((rec.clone(), path)))
            }
            None => Ok(None),
        }
    }

    /// Read-only snapshot of all indexed layers across all block sizes in deterministic key order.
    pub fn list_layers(&self) -> Result<Vec<LayerRecord>, StoreError> {
        let index = LayerIndex::load(&self.index_path())?;
        Ok(index.layers.into_values().collect())
    }

    /// Read-only snapshot of all indexed layers matching `block_size` in deterministic key order.
    pub fn list_layers_for_block_size(
        &self,
        block_size: ErofsBlockSize,
    ) -> Result<Vec<LayerRecord>, StoreError> {
        let index = LayerIndex::load(&self.index_path())?;
        Ok(index
            .layers
            .into_values()
            .filter(|rec| rec.block_size == block_size)
            .collect())
    }

    /// Run full EROFS structural verification on a stored 16 KiB layer blob.
    pub fn verify_layer(&self, diff_id: &str) -> Result<ErofsSummary, StoreError> {
        self.verify_layer_with_block_size(diff_id, ErofsBlockSize::Kib16)
    }

    /// Run full EROFS structural verification on a stored `(diff_id, block_size)` layer blob.
    pub fn verify_layer_with_block_size(
        &self,
        diff_id: &str,
        block_size: ErofsBlockSize,
    ) -> Result<ErofsSummary, StoreError> {
        let Some((_, path)) = self.get_layer_with_block_size(diff_id, block_size)? else {
            return Err(StoreError::LayerNotFound {
                diff_id: diff_id.to_owned(),
            });
        };
        let summary = verify_erofs_image(&path)?;
        if summary.block_size != block_size.bytes_u32() {
            return Err(StoreError::invalid_erofs(
                Some(path),
                format!(
                    "stored layer block size {} does not match expected {} ({})",
                    summary.block_size,
                    block_size.human_label(),
                    block_size.bytes()
                ),
            ));
        }
        Ok(summary)
    }

    /// Ingest an OCI layer stream in a single streaming pass, deduplicating by
    /// `(diff_id, request.build_options.block_size)`.
    ///
    /// - If `(request.expected_diff_id, block_size)` already exists in the store and its
    ///   `.erofs` blob passes [`verify_erofs_header_with_block_size`]:
    ///   - When neither `expected_compressed_digest` nor `expected_compressed_bytes` is set,
    ///     increments the reference count immediately without reading `reader`.
    ///   - When `expected_compressed_digest` is set and matches the cached record's
    ///     `compressed_digest`, ALWAYS streams and verifies the supplied compressed blob's
    ///     SHA-256 digest and optional byte length BEFORE attaching a ref and reusing the
    ///     cached EROFS blob.
    ///   - When `expected_compressed_digest` differs from the cached record (e.g. different
    ///     codec) or only `expected_compressed_bytes` is set, streams and decompresses the
    ///     input to verify compressed bytes, compressed digest, and `diff_id`, then reuses
    ///     the cached EROFS blob without overwriting it.
    /// - Otherwise, streams `reader` once under an enforced decoded-stream byte bound,
    ///   writing block-aligned EROFS blocks directly to a live-locked staging file before
    ///   atomically publishing the immutable `0o444` blob and updating `index.json`.
    pub fn ingest_layer_stream<R: Read>(
        &self,
        reader: R,
        request: &IngestLayerRequest,
    ) -> Result<IngestLayerResult, StoreError> {
        validate_owner_ref(&request.owner_ref)?;
        self.ingest_layer_stream_internal(reader, request)
    }

    pub(crate) fn ingest_layer_stream_internal<R: Read>(
        &self,
        reader: R,
        request: &IngestLayerRequest,
    ) -> Result<IngestLayerResult, StoreError> {
        validate_any_owner_ref(&request.owner_ref)?;
        if let Some(expected) = &request.expected_diff_id {
            validate_sha256_digest(expected)?;
        }
        if let Some(expected_comp) = &request.expected_compressed_digest {
            validate_sha256_digest(expected_comp)?;
        }

        let block_size = request.build_options.block_size;

        // Deduplication fast path:
        // - Only skip reading `reader` when caller did NOT request compressed digest/length
        //   verification.
        // - When `expected_compressed_digest` is provided and matches the cached record,
        //   stream-hash and length-verify the compressed input BEFORE attaching any ref.
        if let Some(expected_diff_id) = &request.expected_diff_id {
            match (
                request.expected_compressed_digest.as_deref(),
                request.expected_compressed_bytes,
            ) {
                (None, None) => {
                    if let Some(hit) =
                        self.try_dedup_hit(expected_diff_id, block_size, &request.owner_ref)?
                    {
                        return Ok(hit);
                    }
                }
                (Some(expected_comp), expected_len) => {
                    if self.has_verified_dedup_candidate(
                        expected_diff_id,
                        block_size,
                        expected_comp,
                    )? {
                        verify_compressed_stream(
                            reader,
                            expected_comp,
                            expected_len,
                            request
                                .build_options
                                .limits
                                .max_output_bytes
                                .max(request.build_options.limits.effective_decoded_tar_bytes()),
                        )?;
                        if let Some(hit) =
                            self.try_dedup_hit(expected_diff_id, block_size, &request.owner_ref)?
                        {
                            return Ok(hit);
                        }
                        return Err(StoreError::LayerNotFound {
                            diff_id: expected_diff_id.clone(),
                        });
                    }
                }
                (None, Some(_)) => {
                    // Must stream and decompress to verify both compressed byte length and diff_id.
                }
            }
        }

        // Stage build into a unique live-locked temporary file under `<root>/tmp/`.
        let (staging_path, staging_file, mut temp_guard) = self.create_staging_file(block_size)?;
        let mut writer = ErofsStreamWriter::new(staging_file, request.build_options.clone())?;

        // Single-pass pipeline:
        //   reader -> HashingReader (compressed_digest + compressed_bytes) -> BufReader (256 KiB)
        //          -> Decompressor -> BoundedStreamReader (max_decoded_tar_bytes)
        //          -> HashingReader (diff_id) -> BufReader (256 KiB)
        //          -> tar::Archive -> ErofsStreamWriter (256 KiB BufWriter)
        let max_decoded_tar = request.build_options.limits.effective_decoded_tar_bytes();
        let mut compressed_buf =
            BufReader::with_capacity(HASH_READ_BUF_SIZE, HashingReader::new(reader));
        let codec = resolve_compression(&mut compressed_buf, request.compression)?;

        let (diff_id_bytes, compressed_bytes, actual_compressed_len) = match codec {
            ResolvedCompression::Plain => {
                // For uncompressed tar streams, compressed_digest == diff_id; hash once.
                let (mut bounded_plain, breached) =
                    BoundedStreamReader::new(&mut compressed_buf, max_decoded_tar);
                if let Err(err) = writer.ingest_tar_archive(&mut bounded_plain) {
                    let actual = breached.load(Ordering::Acquire);
                    if actual > 0 {
                        return Err(StoreError::LimitExceeded {
                            limit: "max_decoded_tar_bytes",
                            max: max_decoded_tar,
                            actual,
                        });
                    }
                    return Err(err);
                }
                if let Err(err) = drain_bounded(&mut bounded_plain, MAX_TRAILING_DRAIN_BYTES) {
                    let actual = breached.load(Ordering::Acquire);
                    if actual > 0 {
                        return Err(StoreError::LimitExceeded {
                            limit: "max_decoded_tar_bytes",
                            max: max_decoded_tar,
                            actual,
                        });
                    }
                    return Err(err);
                }
                drop(bounded_plain);
                let (digest, len) = compressed_buf.into_inner().finalize_with_len();
                (digest, digest, len)
            }
            ResolvedCompression::Gzip => {
                let gz = MultiGzDecoder::new(&mut compressed_buf);
                let (bounded_gz, breached) = BoundedStreamReader::new(gz, max_decoded_tar);
                let mut uncompressed =
                    BufReader::with_capacity(HASH_READ_BUF_SIZE, HashingReader::new(bounded_gz));
                if let Err(err) = writer.ingest_tar_archive(&mut uncompressed) {
                    let actual = breached.load(Ordering::Acquire);
                    if actual > 0 {
                        return Err(StoreError::LimitExceeded {
                            limit: "max_decoded_tar_bytes",
                            max: max_decoded_tar,
                            actual,
                        });
                    }
                    return Err(err);
                }
                if let Err(err) = drain_bounded(&mut uncompressed, MAX_TRAILING_DRAIN_BYTES) {
                    let actual = breached.load(Ordering::Acquire);
                    if actual > 0 {
                        return Err(StoreError::LimitExceeded {
                            limit: "max_decoded_tar_bytes",
                            max: max_decoded_tar,
                            actual,
                        });
                    }
                    return Err(err);
                }
                let diff_bytes = uncompressed.into_inner().finalize_bytes();
                drain_bounded(&mut compressed_buf, MAX_TRAILING_DRAIN_BYTES)?;
                let (comp_bytes, len) = compressed_buf.into_inner().finalize_with_len();
                (diff_bytes, comp_bytes, len)
            }
            ResolvedCompression::Zstd => {
                let zstd = MultiZstdDecoder::new(&mut compressed_buf);
                let (bounded_zstd, breached) = BoundedStreamReader::new(zstd, max_decoded_tar);
                let mut uncompressed =
                    BufReader::with_capacity(HASH_READ_BUF_SIZE, HashingReader::new(bounded_zstd));
                if let Err(err) = writer.ingest_tar_archive(&mut uncompressed) {
                    let actual = breached.load(Ordering::Acquire);
                    if actual > 0 {
                        return Err(StoreError::LimitExceeded {
                            limit: "max_decoded_tar_bytes",
                            max: max_decoded_tar,
                            actual,
                        });
                    }
                    return Err(err);
                }
                if let Err(err) = drain_bounded(&mut uncompressed, MAX_TRAILING_DRAIN_BYTES) {
                    let actual = breached.load(Ordering::Acquire);
                    if actual > 0 {
                        return Err(StoreError::LimitExceeded {
                            limit: "max_decoded_tar_bytes",
                            max: max_decoded_tar,
                            actual,
                        });
                    }
                    return Err(err);
                }
                let diff_bytes = uncompressed.into_inner().finalize_bytes();
                drain_bounded(&mut compressed_buf, MAX_TRAILING_DRAIN_BYTES)?;
                let (comp_bytes, len) = compressed_buf.into_inner().finalize_with_len();
                (diff_bytes, comp_bytes, len)
            }
        };

        let diff_id = format_sha256_digest(&diff_id_bytes);
        let compressed_digest = format_sha256_digest(&compressed_bytes);

        if let Some(expected_len) = request.expected_compressed_bytes
            && actual_compressed_len != expected_len
        {
            return Err(StoreError::invalid_manifest(
                None,
                format!(
                    "compressed layer byte length mismatch: expected {expected_len} bytes, read {actual_compressed_len} bytes"
                ),
            ));
        }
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

        // Second dedup check (handles `expected_diff_id == None`, cross-codec hits, and concurrent races).
        if let Some(hit) = self.try_dedup_hit(&diff_id, block_size, &request.owner_ref)? {
            return Ok(hit);
        }

        // Finalize EROFS superblock with deterministic UUID derived from `diff_id`.
        let (finalized_file, report) = writer.finish(diff_id.as_bytes())?;
        let erofs_sha256 = verify_and_sync_staged_blob(
            finalized_file,
            &staging_path,
            block_size,
            report.image_bytes,
            &mut temp_guard,
        )?;

        // Mark immutable read-only (0o444) before atomic publication.
        set_readonly_mode(&staging_path)?;

        let diff_id_hex = validate_sha256_digest(&diff_id)?;
        let target_blob_path =
            blob_path_for_hex_and_block_size(&self.root, diff_id_hex, block_size);
        let blobs_dir = self.root.join("blobs").join("sha256");
        let key = layer_index_key(&diff_id, block_size);

        let _guard = self.acquire_store_lock()?;
        let mut index = LayerIndex::load(&self.index_path())?;

        // Final recheck under lock in case another writer published while we were building.
        if let Some(existing) = index.layers.get_mut(&key) {
            let existing_blob_path = existing.blob_path(&self.root)?;
            if verify_cached_erofs_blob(&existing_blob_path, existing, block_size) {
                existing.refs.insert(request.owner_ref.clone());
                let record = existing.clone();
                index.save_atomic(&self.index_path())?;
                return Ok(IngestLayerResult {
                    record,
                    blob_path: existing_blob_path,
                    deduplicated: true,
                });
            }
        }

        // Atomic blob publication into blobs/sha256/<diff_id>.<4k|16k>.erofs.
        fs::rename(&staging_path, &target_blob_path).map_err(|e| {
            StoreError::io(
                "failed to atomically publish EROFS blob",
                Some(target_blob_path.clone()),
                e,
            )
        })?;
        temp_guard.disarm();
        sync_dir(&blobs_dir)?;

        let mut refs = index
            .layers
            .get(&key)
            .map(|existing| existing.refs.clone())
            .unwrap_or_default();
        refs.insert(request.owner_ref.clone());
        let record = LayerRecord {
            diff_id,
            block_size,
            compressed_digest,
            erofs_sha256,
            erofs_bytes: report.image_bytes,
            unpacked_bytes: report.unpacked_bytes,
            entry_count: report.inos,
            refs,
            created_unix_s: unix_now_s(),
            blob_file: None,
        };
        index.layers.insert(key, record.clone());
        index.save_atomic(&self.index_path())?;

        Ok(IngestLayerResult {
            record,
            blob_path: target_blob_path,
            deduplicated: false,
        })
    }

    /// Ingest an ordered base-to-top sequence of OCI layer blobs into ONE flattened,
    /// block-compacted, APFS-compressed EROFS image keyed by `(squashed_diff_id, block_size)`.
    ///
    /// Every source layer's compressed digest, compressed byte length, and uncompressed
    /// `diff_id` are cryptographically verified before publication (and compressed digest +
    /// length are verified before reusing any cached squashed blob).
    pub(crate) fn ingest_squashed_layers_internal(
        &self,
        squashed_diff_id: &str,
        squashed_compressed_digest: &str,
        owner_ref: &str,
        layers: &[SquashedLayerSource<'_>],
        build_options: &ErofsBuildOptions,
    ) -> Result<IngestLayerResult, StoreError> {
        validate_any_owner_ref(owner_ref)?;
        validate_sha256_digest(squashed_diff_id)?;
        validate_sha256_digest(squashed_compressed_digest)?;
        if layers.is_empty() {
            return Err(StoreError::invalid_manifest(
                None,
                "cannot squash empty OCI layer list",
            ));
        }
        if build_options.whiteout_mode != crate::erofs::WhiteoutMode::OverlayFs {
            return Err(StoreError::invalid_manifest(
                None,
                "squashed EROFS ingestion requires WhiteoutMode::OverlayFs",
            ));
        }
        let block_size = build_options.block_size;
        let max_verify_bytes = build_options
            .limits
            .max_output_bytes
            .max(build_options.limits.effective_decoded_tar_bytes());

        // Verified dedup fast path: verify every input compressed blob's exact digest + length
        // before attaching a ref to an already-published squashed EROFS blob.
        if self.has_verified_dedup_candidate(
            squashed_diff_id,
            block_size,
            squashed_compressed_digest,
        )? {
            for layer in layers {
                let file = File::open(layer.blob_path).map_err(|e| {
                    StoreError::io(
                        "failed to open OCI layer blob for squashed verification",
                        Some(layer.blob_path.to_path_buf()),
                        e,
                    )
                })?;
                verify_compressed_stream(
                    file,
                    layer.expected_compressed_digest,
                    Some(layer.expected_compressed_bytes),
                    max_verify_bytes,
                )?;
            }
            if let Some(hit) = self.try_dedup_hit(squashed_diff_id, block_size, owner_ref)? {
                return Ok(hit);
            }
        }

        let (staging_path, staging_file, mut temp_guard) = self.create_staging_file(block_size)?;
        let mut writer = ErofsStreamWriter::new(staging_file, build_options.clone())?;
        let max_decoded_tar = build_options.limits.effective_decoded_tar_bytes();

        for layer in layers {
            validate_sha256_digest(layer.expected_compressed_digest)?;
            validate_sha256_digest(layer.expected_diff_id)?;
            let file = File::open(layer.blob_path).map_err(|e| {
                StoreError::io(
                    "failed to open OCI layer blob for squashed ingestion",
                    Some(layer.blob_path.to_path_buf()),
                    e,
                )
            })?;
            let mut compressed_buf =
                BufReader::with_capacity(HASH_READ_BUF_SIZE, HashingReader::new(file));
            let codec = resolve_compression(&mut compressed_buf, layer.compression)?;

            let (diff_id_bytes, compressed_bytes, actual_compressed_len) = match codec {
                ResolvedCompression::Plain => {
                    let (mut bounded_plain, breached) =
                        BoundedStreamReader::new(&mut compressed_buf, max_decoded_tar);
                    if let Err(err) = writer.ingest_oci_layer_squashed(&mut bounded_plain) {
                        let actual = breached.load(Ordering::Acquire);
                        if actual > 0 {
                            return Err(StoreError::LimitExceeded {
                                limit: "max_decoded_tar_bytes",
                                max: max_decoded_tar,
                                actual,
                            });
                        }
                        return Err(err);
                    }
                    if let Err(err) = drain_bounded(&mut bounded_plain, MAX_TRAILING_DRAIN_BYTES) {
                        let actual = breached.load(Ordering::Acquire);
                        if actual > 0 {
                            return Err(StoreError::LimitExceeded {
                                limit: "max_decoded_tar_bytes",
                                max: max_decoded_tar,
                                actual,
                            });
                        }
                        return Err(err);
                    }
                    drop(bounded_plain);
                    let (digest, len) = compressed_buf.into_inner().finalize_with_len();
                    (digest, digest, len)
                }
                ResolvedCompression::Gzip => {
                    let gz = MultiGzDecoder::new(&mut compressed_buf);
                    let (bounded_gz, breached) = BoundedStreamReader::new(gz, max_decoded_tar);
                    let mut uncompressed = BufReader::with_capacity(
                        HASH_READ_BUF_SIZE,
                        HashingReader::new(bounded_gz),
                    );
                    if let Err(err) = writer.ingest_oci_layer_squashed(&mut uncompressed) {
                        let actual = breached.load(Ordering::Acquire);
                        if actual > 0 {
                            return Err(StoreError::LimitExceeded {
                                limit: "max_decoded_tar_bytes",
                                max: max_decoded_tar,
                                actual,
                            });
                        }
                        return Err(err);
                    }
                    if let Err(err) = drain_bounded(&mut uncompressed, MAX_TRAILING_DRAIN_BYTES) {
                        let actual = breached.load(Ordering::Acquire);
                        if actual > 0 {
                            return Err(StoreError::LimitExceeded {
                                limit: "max_decoded_tar_bytes",
                                max: max_decoded_tar,
                                actual,
                            });
                        }
                        return Err(err);
                    }
                    let diff_bytes = uncompressed.into_inner().finalize_bytes();
                    drain_bounded(&mut compressed_buf, MAX_TRAILING_DRAIN_BYTES)?;
                    let (comp_bytes, len) = compressed_buf.into_inner().finalize_with_len();
                    (diff_bytes, comp_bytes, len)
                }
                ResolvedCompression::Zstd => {
                    let zstd = MultiZstdDecoder::new(&mut compressed_buf);
                    let (bounded_zstd, breached) = BoundedStreamReader::new(zstd, max_decoded_tar);
                    let mut uncompressed = BufReader::with_capacity(
                        HASH_READ_BUF_SIZE,
                        HashingReader::new(bounded_zstd),
                    );
                    if let Err(err) = writer.ingest_oci_layer_squashed(&mut uncompressed) {
                        let actual = breached.load(Ordering::Acquire);
                        if actual > 0 {
                            return Err(StoreError::LimitExceeded {
                                limit: "max_decoded_tar_bytes",
                                max: max_decoded_tar,
                                actual,
                            });
                        }
                        return Err(err);
                    }
                    if let Err(err) = drain_bounded(&mut uncompressed, MAX_TRAILING_DRAIN_BYTES) {
                        let actual = breached.load(Ordering::Acquire);
                        if actual > 0 {
                            return Err(StoreError::LimitExceeded {
                                limit: "max_decoded_tar_bytes",
                                max: max_decoded_tar,
                                actual,
                            });
                        }
                        return Err(err);
                    }
                    let diff_bytes = uncompressed.into_inner().finalize_bytes();
                    drain_bounded(&mut compressed_buf, MAX_TRAILING_DRAIN_BYTES)?;
                    let (comp_bytes, len) = compressed_buf.into_inner().finalize_with_len();
                    (diff_bytes, comp_bytes, len)
                }
            };

            let actual_diff = format_sha256_digest(&diff_id_bytes);
            let actual_comp = format_sha256_digest(&compressed_bytes);
            if actual_compressed_len != layer.expected_compressed_bytes {
                return Err(StoreError::invalid_manifest(
                    Some(layer.blob_path.to_path_buf()),
                    format!(
                        "compressed layer byte length mismatch: expected {} bytes, read {} bytes",
                        layer.expected_compressed_bytes, actual_compressed_len
                    ),
                ));
            }
            if actual_comp != layer.expected_compressed_digest {
                return Err(StoreError::DigestMismatch {
                    kind: "compressed_digest",
                    expected: layer.expected_compressed_digest.to_owned(),
                    actual: actual_comp,
                });
            }
            if actual_diff != layer.expected_diff_id {
                return Err(StoreError::DigestMismatch {
                    kind: "diff_id",
                    expected: layer.expected_diff_id.to_owned(),
                    actual: actual_diff,
                });
            }
        }

        if let Some(hit) = self.try_dedup_hit(squashed_diff_id, block_size, owner_ref)? {
            return Ok(hit);
        }

        let (finalized_file, report) = writer.finish(squashed_diff_id.as_bytes())?;
        let erofs_sha256 = verify_and_sync_staged_blob(
            finalized_file,
            &staging_path,
            block_size,
            report.image_bytes,
            &mut temp_guard,
        )?;

        set_readonly_mode(&staging_path)?;

        let diff_id_hex = validate_sha256_digest(squashed_diff_id)?;
        let target_blob_path =
            blob_path_for_hex_and_block_size(&self.root, diff_id_hex, block_size);
        let blobs_dir = self.root.join("blobs").join("sha256");
        let key = layer_index_key(squashed_diff_id, block_size);

        let _guard = self.acquire_store_lock()?;
        let mut index = LayerIndex::load(&self.index_path())?;

        if let Some(existing) = index.layers.get_mut(&key) {
            let existing_blob_path = existing.blob_path(&self.root)?;
            if verify_cached_erofs_blob(&existing_blob_path, existing, block_size) {
                existing.refs.insert(owner_ref.to_owned());
                let record = existing.clone();
                index.save_atomic(&self.index_path())?;
                return Ok(IngestLayerResult {
                    record,
                    blob_path: existing_blob_path,
                    deduplicated: true,
                });
            }
        }

        fs::rename(&staging_path, &target_blob_path).map_err(|e| {
            StoreError::io(
                "failed to atomically publish squashed EROFS blob",
                Some(target_blob_path.clone()),
                e,
            )
        })?;
        temp_guard.disarm();
        sync_dir(&blobs_dir)?;

        let mut refs = index
            .layers
            .get(&key)
            .map(|existing| existing.refs.clone())
            .unwrap_or_default();
        refs.insert(owner_ref.to_owned());
        let record = LayerRecord {
            diff_id: squashed_diff_id.to_owned(),
            block_size,
            compressed_digest: squashed_compressed_digest.to_owned(),
            erofs_sha256,
            erofs_bytes: report.image_bytes,
            unpacked_bytes: report.unpacked_bytes,
            entry_count: report.inos,
            refs,
            created_unix_s: unix_now_s(),
            blob_file: None,
        };
        index.layers.insert(key, record.clone());
        index.save_atomic(&self.index_path())?;

        Ok(IngestLayerResult {
            record,
            blob_path: target_blob_path,
            deduplicated: false,
        })
    }

    /// Add an owner reference to an existing indexed 16 KiB layer, verifying its blob header first.
    pub fn add_ref(&self, diff_id: &str, owner_ref: &str) -> Result<LayerRecord, StoreError> {
        self.add_ref_with_block_size(diff_id, ErofsBlockSize::Kib16, owner_ref)
    }

    /// Add an owner reference to an existing indexed `(diff_id, block_size)` layer,
    /// verifying its blob header and block size first.
    pub fn add_ref_with_block_size(
        &self,
        diff_id: &str,
        block_size: ErofsBlockSize,
        owner_ref: &str,
    ) -> Result<LayerRecord, StoreError> {
        validate_sha256_digest(diff_id)?;
        validate_owner_ref(owner_ref)?;
        let key = layer_index_key(diff_id, block_size);

        let _guard = self.acquire_store_lock()?;
        let mut index = LayerIndex::load(&self.index_path())?;
        let Some(record) = index.layers.get_mut(&key) else {
            return Err(StoreError::LayerNotFound {
                diff_id: diff_id.to_owned(),
            });
        };

        let blob_path = record.blob_path(&self.root)?;
        verify_erofs_header_with_block_size(&blob_path, block_size)?;

        record.refs.insert(owner_ref.to_owned());
        let updated = record.clone();
        index.save_atomic(&self.index_path())?;
        Ok(updated)
    }

    /// Verify a canonical stored `(diff_id, block_size)` blob's exact `erofs_sha256`,
    /// byte length, and on-disk EROFS header under the store lock, then pin it to `owner_ref`
    /// and return its `(LayerRecord, canonical_blob_path)`.
    pub fn pin_verified_layer(
        &self,
        diff_id: &str,
        block_size: ErofsBlockSize,
        expected_erofs_sha256: &str,
        expected_erofs_bytes: u64,
        owner_ref: &str,
    ) -> Result<(LayerRecord, PathBuf), StoreError> {
        validate_sha256_digest(diff_id)?;
        validate_sha256_digest(expected_erofs_sha256)?;
        validate_owner_ref(owner_ref)?;
        let key = layer_index_key(diff_id, block_size);

        let _guard = self.acquire_store_lock()?;
        let mut index = LayerIndex::load(&self.index_path())?;
        let Some(record) = index.layers.get_mut(&key) else {
            return Err(StoreError::LayerNotFound {
                diff_id: diff_id.to_owned(),
            });
        };

        if record.erofs_sha256 != expected_erofs_sha256 {
            return Err(StoreError::DigestMismatch {
                kind: "erofs_sha256",
                expected: expected_erofs_sha256.to_owned(),
                actual: record.erofs_sha256.clone(),
            });
        }
        if record.erofs_bytes != expected_erofs_bytes {
            return Err(StoreError::invalid_erofs(
                None,
                format!(
                    "stored layer '{diff_id}' ({}) erofs_bytes {} does not match expected {expected_erofs_bytes}",
                    block_size.human_label(),
                    record.erofs_bytes
                ),
            ));
        }

        let blob_path = record.blob_path(&self.root)?;
        let mut blob_file = File::open(&blob_path).map_err(|e| {
            StoreError::io(
                "failed to open canonical EROFS blob for verification",
                Some(blob_path.clone()),
                e,
            )
        })?;
        let actual_sha256 = hash_and_verify_erofs_file(
            &mut blob_file,
            &blob_path,
            block_size,
            expected_erofs_bytes,
        )?;
        if actual_sha256 != expected_erofs_sha256 {
            return Err(StoreError::DigestMismatch {
                kind: "erofs_sha256",
                expected: expected_erofs_sha256.to_owned(),
                actual: actual_sha256,
            });
        }

        let changed = record.refs.insert(owner_ref.to_owned());
        let updated = record.clone();
        if changed {
            index.save_atomic(&self.index_path())?;
        }
        Ok((updated, blob_path))
    }

    /// Release an owner reference from a stored 16 KiB layer.
    ///
    /// Returns the updated [`LayerRecord`] (or `Ok(None)` if the layer does not exist).
    /// Blobs whose refcount reaches zero are reclaimed on the next [`Self::gc_unreferenced`].
    pub fn release_ref(
        &self,
        diff_id: &str,
        owner_ref: &str,
    ) -> Result<Option<LayerRecord>, StoreError> {
        self.release_ref_with_block_size(diff_id, ErofsBlockSize::Kib16, owner_ref)
    }

    /// Release an owner reference from a stored `(diff_id, block_size)` layer.
    pub fn release_ref_with_block_size(
        &self,
        diff_id: &str,
        block_size: ErofsBlockSize,
        owner_ref: &str,
    ) -> Result<Option<LayerRecord>, StoreError> {
        validate_sha256_digest(diff_id)?;
        validate_owner_ref(owner_ref)?;
        let key = layer_index_key(diff_id, block_size);

        let _guard = self.acquire_store_lock()?;
        let mut index = LayerIndex::load(&self.index_path())?;
        let Some(record) = index.layers.get_mut(&key) else {
            return Ok(None);
        };
        let changed = record.refs.remove(owner_ref);
        let updated = record.clone();
        if changed {
            index.save_atomic(&self.index_path())?;
        }
        Ok(Some(updated))
    }

    /// Release `owner_ref` from every layer in the store (all block sizes).
    /// Returns the number of layer records updated.
    pub fn release_owner_refs(&self, owner_ref: &str) -> Result<usize, StoreError> {
        validate_owner_ref(owner_ref)?;
        self.release_owner_refs_internal(owner_ref)
    }

    pub(crate) fn release_owner_refs_internal(&self, owner_ref: &str) -> Result<usize, StoreError> {
        validate_any_owner_ref(owner_ref)?;

        let _guard = self.acquire_store_lock()?;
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

    /// Atomically promote a transaction's staged layer refs to `final_owner_ref`,
    /// strip `txn_owner_ref`, and record all `images` in one locked `index.json` commit.
    fn commit_image_transaction(
        &self,
        txn_owner_ref: &str,
        final_owner_ref: &str,
        layers: &[(String, ErofsBlockSize)],
        mut images: Vec<OciImageRecord>,
    ) -> Result<(), StoreError> {
        validate_any_owner_ref(txn_owner_ref)?;
        validate_owner_ref(final_owner_ref)?;
        for (diff_id, _) in layers {
            validate_sha256_digest(diff_id)?;
        }
        let now = unix_now_s();
        for img in &mut images {
            validate_owner_ref(&img.image_ref)?;
            if img.layer_diff_ids.is_empty() {
                return Err(StoreError::invalid_plan(
                    "image record must contain at least 1 layer diff_id",
                ));
            }
            for diff_id in &img.layer_diff_ids {
                validate_sha256_digest(diff_id)?;
            }
            if let Some(digest) = &img.manifest_digest {
                validate_sha256_digest(digest)?;
            }
            if let Some(digest) = &img.config_digest {
                validate_sha256_digest(digest)?;
            }
            if img.created_unix_s == 0 {
                img.created_unix_s = now;
            }
        }

        let _guard = self.acquire_store_lock()?;
        let mut index = LayerIndex::load(&self.index_path())?;

        // Validate every referenced layer exists and has a valid on-disk header BEFORE mutating.
        for (diff_id, block_size) in layers {
            let key = layer_index_key(diff_id, *block_size);
            let Some(record) = index.layers.get(&key) else {
                return Err(StoreError::LayerNotFound {
                    diff_id: diff_id.clone(),
                });
            };
            let blob_path = record.blob_path(&self.root)?;
            verify_erofs_header_with_block_size(&blob_path, *block_size)?;
        }
        for img in &images {
            for diff_id in &img.layer_diff_ids {
                let key = layer_index_key(diff_id, img.block_size);
                if !index.layers.contains_key(&key) {
                    return Err(StoreError::LayerNotFound {
                        diff_id: diff_id.clone(),
                    });
                }
            }
        }

        // Apply all ref promotions, txn token cleanup, and image aliases in memory.
        for (diff_id, block_size) in layers {
            let key = layer_index_key(diff_id, *block_size);
            if let Some(record) = index.layers.get_mut(&key) {
                record.refs.insert(final_owner_ref.to_owned());
            }
        }
        for record in index.layers.values_mut() {
            record.refs.remove(txn_owner_ref);
        }
        for img in images {
            let key = image_index_key(&img.image_ref, img.block_size);
            index.images.insert(key, img);
        }

        index.save_atomic(&self.index_path())
    }

    /// Record an ordered multi-layer [`OciImageRecord`] in `index.json`.
    ///
    /// Fails closed if `record.layer_diff_ids` is empty or any referenced `(diff_id, block_size)`
    /// layer is absent from the store index.
    pub fn record_image(&self, mut record: OciImageRecord) -> Result<OciImageRecord, StoreError> {
        validate_owner_ref(&record.image_ref)?;
        if record.layer_diff_ids.is_empty() {
            return Err(StoreError::invalid_plan(
                "image record must contain at least 1 layer diff_id",
            ));
        }
        for diff_id in &record.layer_diff_ids {
            validate_sha256_digest(diff_id)?;
        }
        if let Some(digest) = &record.manifest_digest {
            validate_sha256_digest(digest)?;
        }
        if let Some(digest) = &record.config_digest {
            validate_sha256_digest(digest)?;
        }
        if record.created_unix_s == 0 {
            record.created_unix_s = unix_now_s();
        }

        let _guard = self.acquire_store_lock()?;
        let mut index = LayerIndex::load(&self.index_path())?;
        for diff_id in &record.layer_diff_ids {
            let layer_key = layer_index_key(diff_id, record.block_size);
            if !index.layers.contains_key(&layer_key) {
                return Err(StoreError::LayerNotFound {
                    diff_id: diff_id.clone(),
                });
            }
        }
        let key = image_index_key(&record.image_ref, record.block_size);
        index.images.insert(key, record.clone());
        index.save_atomic(&self.index_path())?;
        Ok(record)
    }

    /// Read-only lookup of a recorded multi-layer [`OciImageRecord`] by `(image_ref, block_size)`.
    pub fn get_image(
        &self,
        image_ref: &str,
        block_size: ErofsBlockSize,
    ) -> Result<Option<OciImageRecord>, StoreError> {
        validate_owner_ref(image_ref)?;
        let index = LayerIndex::load(&self.index_path())?;
        let key = image_index_key(image_ref, block_size);
        Ok(index.images.get(&key).cloned())
    }

    /// Read-only snapshot of all recorded multi-layer [`OciImageRecord`]s in deterministic key order.
    pub fn list_images(&self) -> Result<Vec<OciImageRecord>, StoreError> {
        let index = LayerIndex::load(&self.index_path())?;
        Ok(index.images.into_values().collect())
    }

    /// Remove a recorded [`OciImageRecord`] from `index.json` without deleting underlying layers.
    pub fn remove_image(
        &self,
        image_ref: &str,
        block_size: ErofsBlockSize,
    ) -> Result<bool, StoreError> {
        validate_owner_ref(image_ref)?;
        let _guard = self.acquire_store_lock()?;
        let mut index = LayerIndex::load(&self.index_path())?;
        let key = image_index_key(image_ref, block_size);
        let removed = index.images.remove(&key).is_some();
        if removed {
            index.save_atomic(&self.index_path())?;
        }
        Ok(removed)
    }

    /// Garbage-collect abandoned transaction refs, unreferenced layers, orphan blobs, and
    /// abandoned staging temp files.
    ///
    /// Crash-safety & concurrency invariants:
    /// 1. Acquires the exclusive interprocess `<root>/store.lock` and reloads `index.json`.
    /// 2. Recovers abandoned `txn:...` refs whose `<root>/txns/<id>.lock` is missing or
    ///    unlocked (never touching live transactions or non-transaction owner refs).
    /// 3. Removes zero-ref records (and any image records referencing removed layers) from
    ///    `index.json` and atomically persists `index.json` BEFORE unlinking blobs.
    /// 4. Sweeps unindexed orphan `.erofs` blobs from `blobs/sha256/`.
    /// 5. Sweeps ONLY abandoned staging temp files from `tmp/`—any file currently tracked
    ///    in-process or holding a live advisory `flock` is preserved.
    pub fn gc_unreferenced(&self) -> Result<GcReport, StoreError> {
        self.run_gc_internal(GcOptions::default())
    }

    /// Read-only probe for abandoned `txn:...` owner refs (used by dry-run GC without
    /// unlinking any lockfiles).
    pub(crate) fn find_abandoned_transactions_readonly(
        &self,
        index: &LayerIndex,
    ) -> Result<BTreeSet<String>, StoreError> {
        let txns_dir = self.txns_dir();
        let mut txn_refs: BTreeSet<String> = BTreeSet::new();
        for rec in index.layers.values() {
            for owner in &rec.refs {
                if owner.starts_with(TXN_OWNER_PREFIX) {
                    txn_refs.insert(owner.clone());
                }
            }
        }

        let mut abandoned: BTreeSet<String> = BTreeSet::new();
        for txn_ref in txn_refs {
            let txn_id = &txn_ref[TXN_OWNER_PREFIX.len()..];
            let lock_path = txns_dir.join(format!("{txn_id}.lock"));
            match File::open(&lock_path) {
                Ok(file) => match file.try_lock() {
                    Ok(()) => {
                        abandoned.insert(txn_ref);
                        let _ = file.unlock();
                        drop(file);
                    }
                    Err(TryLockError::WouldBlock) => {}
                    Err(TryLockError::Error(err)) => {
                        return Err(StoreError::io(
                            "failed probing transaction lockfile during GC",
                            Some(lock_path),
                            err,
                        ));
                    }
                },
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    abandoned.insert(txn_ref);
                }
                Err(err) => {
                    return Err(StoreError::io(
                        "failed opening transaction lockfile during GC",
                        Some(lock_path),
                        err,
                    ));
                }
            }
        }
        Ok(abandoned)
    }

    pub(crate) fn recover_abandoned_transactions(
        &self,
        index: &mut LayerIndex,
    ) -> Result<usize, StoreError> {
        let txns_dir = self.txns_dir();
        let mut txn_refs: BTreeSet<String> = BTreeSet::new();
        for rec in index.layers.values() {
            for owner in &rec.refs {
                if owner.starts_with(TXN_OWNER_PREFIX) {
                    txn_refs.insert(owner.clone());
                }
            }
        }

        let mut abandoned: BTreeSet<String> = BTreeSet::new();
        for txn_ref in txn_refs {
            let txn_id = &txn_ref[TXN_OWNER_PREFIX.len()..];
            let lock_path = txns_dir.join(format!("{txn_id}.lock"));
            match File::open(&lock_path) {
                Ok(file) => match file.try_lock() {
                    Ok(()) => {
                        // Lock is unheld: the transaction's owning process crashed/exited.
                        abandoned.insert(txn_ref);
                        let _ = fs::remove_file(&lock_path);
                        drop(file);
                    }
                    Err(TryLockError::WouldBlock) => {
                        // Transaction is actively in flight; preserve its staged refs.
                    }
                    Err(TryLockError::Error(err)) => {
                        return Err(StoreError::io(
                            "failed probing transaction lockfile during GC",
                            Some(lock_path),
                            err,
                        ));
                    }
                },
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    // No live lockfile exists for this transaction token; treat as abandoned.
                    abandoned.insert(txn_ref);
                }
                Err(err) => {
                    return Err(StoreError::io(
                        "failed opening transaction lockfile during GC",
                        Some(lock_path),
                        err,
                    ));
                }
            }
        }

        let mut removed_refs = 0usize;
        if !abandoned.is_empty() {
            for rec in index.layers.values_mut() {
                for txn_ref in &abandoned {
                    if rec.refs.remove(txn_ref) {
                        removed_refs += 1;
                    }
                }
            }
        }

        // Sweep any leftover unlocked `.lock` files in `txns/` even if no refs remain.
        if txns_dir.exists()
            && let Ok(entries) = fs::read_dir(&txns_dir)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                if let Ok(file) = File::open(&path)
                    && file.try_lock().is_ok()
                {
                    let _ = fs::remove_file(&path);
                    drop(file);
                }
            }
        }

        Ok(removed_refs)
    }

    fn create_staging_file(
        &self,
        block_size: ErofsBlockSize,
    ) -> Result<(PathBuf, File, TempFileGuard<'_>), StoreError> {
        let seq = INGEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let staging_path = self.root.join("tmp").join(format!(
            "ingest-{}-{seq}.{}.erofs.tmp",
            std::process::id(),
            block_size.label()
        ));

        // Acquire shared store lock while creating and locking the staging file so GC
        // (which takes exclusive store lock) can never observe an unlocked newly-created file.
        let _shared = self.acquire_store_lock_shared()?;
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
        staging_file.lock().map_err(|e| {
            let _ = fs::remove_file(&staging_path);
            StoreError::io(
                "failed to lock EROFS staging file",
                Some(staging_path.clone()),
                e,
            )
        })?;
        let lock_clone = staging_file.try_clone().map_err(|e| {
            let _ = fs::remove_file(&staging_path);
            StoreError::io(
                "failed to clone EROFS staging lock handle",
                Some(staging_path.clone()),
                e,
            )
        })?;
        {
            let mut active = self
                .active_staging
                .lock()
                .map_err(|_| StoreError::LockPoisoned)?;
            active.insert(staging_path.clone());
        }
        drop(_shared);

        let guard = TempFileGuard::new(staging_path.clone(), lock_clone, &self.active_staging);
        Ok((staging_path, staging_file, guard))
    }

    pub(crate) fn is_staging_active(&self, path: &Path) -> Result<bool, StoreError> {
        let active = self
            .active_staging
            .lock()
            .map_err(|_| StoreError::LockPoisoned)?;
        Ok(active.contains(path))
    }

    fn has_verified_dedup_candidate(
        &self,
        diff_id: &str,
        block_size: ErofsBlockSize,
        expected_compressed_digest: &str,
    ) -> Result<bool, StoreError> {
        validate_sha256_digest(diff_id)?;
        let key = layer_index_key(diff_id, block_size);
        let index = LayerIndex::load(&self.index_path())?;
        let Some(existing) = index.layers.get(&key) else {
            return Ok(false);
        };
        if existing.compressed_digest != expected_compressed_digest {
            return Ok(false);
        }
        let blob_path = existing.blob_path(&self.root)?;
        Ok(verify_cached_erofs_blob(&blob_path, existing, block_size))
    }

    fn try_dedup_hit(
        &self,
        diff_id: &str,
        block_size: ErofsBlockSize,
        owner_ref: &str,
    ) -> Result<Option<IngestLayerResult>, StoreError> {
        validate_sha256_digest(diff_id)?;
        let key = layer_index_key(diff_id, block_size);

        let _guard = self.acquire_store_lock()?;
        let mut index = LayerIndex::load(&self.index_path())?;
        let Some(existing) = index.layers.get_mut(&key) else {
            return Ok(None);
        };

        let blob_path = existing.blob_path(&self.root)?;
        // Recheck full on-disk EROFS header, length, and SHA-256 digest before trusting a cache hit.
        if !verify_cached_erofs_blob(&blob_path, existing, block_size) {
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

fn verify_compressed_stream<R: Read>(
    mut reader: R,
    expected_compressed_digest: &str,
    expected_compressed_bytes: Option<u64>,
    fallback_max_bytes: u64,
) -> Result<(), StoreError> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_READ_BUF_SIZE];
    let mut total_read = 0u64;
    let max_read = expected_compressed_bytes.unwrap_or(fallback_max_bytes);

    loop {
        let n = reader.read(&mut buf).map_err(|e| {
            StoreError::io(
                "failed reading compressed layer stream for digest verification",
                None,
                e,
            )
        })?;
        if n == 0 {
            break;
        }
        total_read = total_read.saturating_add(n as u64);
        if let Some(expected_len) = expected_compressed_bytes
            && total_read > expected_len
        {
            return Err(StoreError::invalid_manifest(
                None,
                format!(
                    "compressed layer byte length mismatch: expected {expected_len} bytes, stream exceeded length (read at least {total_read} bytes)"
                ),
            ));
        }
        if expected_compressed_bytes.is_none() && total_read > max_read {
            return Err(StoreError::LimitExceeded {
                limit: "max_compressed_stream_bytes",
                max: max_read,
                actual: total_read,
            });
        }
        hasher.update(&buf[..n]);
    }

    if let Some(expected_len) = expected_compressed_bytes
        && total_read != expected_len
    {
        return Err(StoreError::invalid_manifest(
            None,
            format!(
                "compressed layer byte length mismatch: expected {expected_len} bytes, read {total_read} bytes"
            ),
        ));
    }

    let digest = hasher.finalize();
    let actual_digest = format_sha256_digest(&digest);
    if actual_digest != expected_compressed_digest {
        return Err(StoreError::DigestMismatch {
            kind: "compressed_digest",
            expected: expected_compressed_digest.to_owned(),
            actual: actual_digest,
        });
    }

    Ok(())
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

/// Transparent SHA-256 hashing and byte-counting pass-through reader.
struct HashingReader<R> {
    inner: R,
    hasher: Sha256,
    bytes_read: u64,
}

impl<R: Read> HashingReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            bytes_read: 0,
        }
    }

    fn finalize_bytes(self) -> [u8; 32] {
        self.finalize_with_len().0
    }

    fn finalize_with_len(self) -> ([u8; 32], u64) {
        let digest = self.hasher.finalize();
        let mut out = [0u8; 32];
        out.copy_from_slice(&digest);
        (out, self.bytes_read)
    }
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.bytes_read = self.bytes_read.saturating_add(n as u64);
            self.hasher.update(&buf[..n]);
        }
        Ok(n)
    }
}

/// Multi-frame Zstandard streaming decoder supporting concatenated frames and skip frames.
pub(crate) struct MultiZstdDecoder<R: BufRead> {
    state: ZstdState<R>,
}

enum ZstdState<R: BufRead> {
    Idle(R),
    Active(Box<StreamingDecoder<R, ruzstd::decoding::FrameDecoder>>),
    Done,
}

impl<R: BufRead> MultiZstdDecoder<R> {
    pub(crate) fn new(reader: R) -> Self {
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

fn hash_and_verify_erofs_file(
    file: &mut File,
    path: &Path,
    expected_block_size: ErofsBlockSize,
    expected_image_bytes: u64,
) -> Result<String, StoreError> {
    file.seek(SeekFrom::Start(0)).map_err(|e| {
        StoreError::io(
            "failed to rewind EROFS file for hashing",
            Some(path.to_path_buf()),
            e,
        )
    })?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_READ_BUF_SIZE];
    let mut block0 = [0u8; EROFS_BLOCK_SIZE_16K];
    let block0_target = expected_block_size.bytes();
    let mut block0_filled = 0usize;
    let mut total_read = 0u64;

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
        if block0_filled < block0_target {
            let take = (block0_target - block0_filled).min(n);
            block0[block0_filled..block0_filled + take].copy_from_slice(&buf[..take]);
            block0_filled += take;
        }
        total_read = total_read.saturating_add(n as u64);
        hasher.update(&buf[..n]);
    }

    if total_read != expected_image_bytes || block0_filled < block0_target {
        return Err(StoreError::invalid_erofs(
            Some(path.to_path_buf()),
            format!(
                "finalized EROFS image size {total_read} diverged from build report {expected_image_bytes}"
            ),
        ));
    }

    let header =
        verify_erofs_header_from_block0(&mut block0[..block0_target], total_read, Some(path))?;
    if header.block_size != expected_block_size.bytes_u32() {
        return Err(StoreError::invalid_erofs(
            Some(path.to_path_buf()),
            format!(
                "unexpected EROFS block size {} bytes, expected {} ({} bytes)",
                header.block_size,
                expected_block_size.human_label(),
                expected_block_size.bytes()
            ),
        ));
    }
    if header.image_bytes != expected_image_bytes {
        return Err(StoreError::invalid_erofs(
            Some(path.to_path_buf()),
            "finalized EROFS image size diverged from build report",
        ));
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

pub(crate) fn remove_file_counting_bytes(path: &Path) -> Result<u64, StoreError> {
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

/// RAII guard that holds a live exclusive lock on an in-flight staging file, tracks it
/// in `active_staging`, and removes it if ingestion exits early on error.
struct TempFileGuard<'a> {
    path: Option<PathBuf>,
    lock_file: Option<File>,
    active_staging: &'a Mutex<BTreeSet<PathBuf>>,
}

impl<'a> TempFileGuard<'a> {
    fn new(path: PathBuf, lock_file: File, active_staging: &'a Mutex<BTreeSet<PathBuf>>) -> Self {
        Self {
            path: Some(path),
            lock_file: Some(lock_file),
            active_staging,
        }
    }

    fn disarm(&mut self) {
        if let Some(path) = self.path.take()
            && let Ok(mut active) = self.active_staging.lock()
        {
            active.remove(&path);
        }
        if let Some(file) = self.lock_file.take() {
            let _ = file.unlock();
        }
    }
}

impl Drop for TempFileGuard<'_> {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(&path);
            if let Ok(mut active) = self.active_staging.lock() {
                active.remove(&path);
            }
        }
        if let Some(file) = self.lock_file.take() {
            let _ = file.unlock();
        }
    }
}

/// Verify that an existing published EROFS blob matches its recorded block size, exact byte
/// length, valid EROFS block-0 superblock, and full SHA-256 content digest.
fn verify_cached_erofs_blob(
    blob_path: &Path,
    existing: &LayerRecord,
    block_size: ErofsBlockSize,
) -> bool {
    let Ok(mut file) = File::open(blob_path) else {
        return false;
    };
    match hash_and_verify_erofs_file(&mut file, blob_path, block_size, existing.erofs_bytes) {
        Ok(actual_sha256) => actual_sha256 == existing.erofs_sha256,
        Err(_) => false,
    }
}

/// Hash and verify freshly written data while it is still in the page cache.
/// A successful APFS replacement has synced the verified compressed file.
/// Otherwise sync the original open descriptor before publishing the blob.
fn verify_and_sync_staged_blob(
    mut file: File,
    path: &Path,
    block_size: ErofsBlockSize,
    image_bytes: u64,
    temp_guard: &mut TempFileGuard<'_>,
) -> Result<String, StoreError> {
    let digest = hash_and_verify_erofs_file(&mut file, path, block_size, image_bytes)?;
    #[cfg(target_os = "macos")]
    if apfs_compression_enabled()
        && try_apfs_compress_staging_blob(path, block_size, image_bytes, &digest, temp_guard)
    {
        return Ok(digest);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = temp_guard;
    file.sync_all().map_err(|e| {
        StoreError::io(
            "failed to fsync finalized EROFS blob",
            Some(path.to_path_buf()),
            e,
        )
    })?;
    Ok(digest)
}

#[cfg(target_os = "macos")]
fn apfs_compression_enabled() -> bool {
    !std::env::var_os("HACK_IMAGE_STORE_APFS_COMPRESS")
        .is_some_and(|v| v == "0" || v == "false" || v == "no")
}

/// Opportunistically apply APFS transparent filesystem compression (`UF_COMPRESSED`)
/// to an immutable EROFS staging blob on macOS before `0o444` publication.
///
/// The guest Linux kernel (`libkrunfw.5.dylib`, built without `CONFIG_EROFS_FS_ZIP`)
/// still reads standard uncompressed 4 KiB / 16 KiB EROFS blocks transparently via
/// host `pread`, while APFS stores 64 KiB compressed chunks on disk (~2.5-3.5x lower
/// real `st_blocks` allocation).
///
/// Always verifies bit-exact readback SHA-256, exact logical size, valid EROFS block 0,
/// and strictly fewer allocated 512-byte blocks before replacing `staging_path`.
/// Opt out with `HACK_IMAGE_STORE_APFS_COMPRESS=0`.
#[cfg(target_os = "macos")]
fn try_apfs_compress_staging_blob(
    staging_path: &Path,
    block_size: ErofsBlockSize,
    expected_image_bytes: u64,
    expected_erofs_sha256: &str,
    temp_guard: &mut TempFileGuard<'_>,
) -> bool {
    use std::os::unix::fs::MetadataExt;
    use std::process::{Command, Stdio};

    let Ok(orig_meta) = fs::metadata(staging_path) else {
        return false;
    };
    let orig_blocks = orig_meta.blocks();
    if orig_blocks == 0 {
        return false;
    }

    let mut compressed_os = staging_path.as_os_str().to_os_string();
    compressed_os.push(".afsc");
    let compressed_path = PathBuf::from(compressed_os);
    if let Ok(mut active) = temp_guard.active_staging.lock() {
        active.insert(compressed_path.clone());
    }

    struct AfscCleanup<'a> {
        path: PathBuf,
        active_staging: &'a Mutex<BTreeSet<PathBuf>>,
        keep: bool,
    }

    impl Drop for AfscCleanup<'_> {
        fn drop(&mut self) {
            if !self.keep {
                let _ = fs::remove_file(&self.path);
            }
            if let Ok(mut active) = self.active_staging.lock() {
                active.remove(&self.path);
            }
        }
    }

    let mut cleanup = AfscCleanup {
        path: compressed_path.clone(),
        active_staging: temp_guard.active_staging,
        keep: false,
    };

    let Ok(status) = Command::new("/usr/bin/ditto")
        .arg("--hfsCompression")
        .arg(staging_path)
        .arg(&compressed_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    else {
        return false;
    };
    if !status.success() {
        return false;
    }

    let Ok(comp_lmeta) = fs::symlink_metadata(&compressed_path) else {
        return false;
    };
    if !comp_lmeta.file_type().is_file() {
        return false;
    }

    use std::os::unix::fs::OpenOptionsExt;
    // Darwin `<sys/fcntl.h>`: `#define O_NOFOLLOW 0x00000100`.
    const DARWIN_O_NOFOLLOW: i32 = 0x0100;
    let Ok(mut comp_file) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(DARWIN_O_NOFOLLOW)
        .open(&compressed_path)
    else {
        return false;
    };
    let Ok(comp_meta) = comp_file.metadata() else {
        return false;
    };
    if !comp_meta.is_file()
        || comp_meta.dev() != comp_lmeta.dev()
        || comp_meta.ino() != comp_lmeta.ino()
        || comp_meta.len() != expected_image_bytes
        || comp_meta.blocks() >= orig_blocks
    {
        return false;
    }
    if comp_file.try_lock().is_err() {
        return false;
    }
    let Ok(actual_sha256) = hash_and_verify_erofs_file(
        &mut comp_file,
        &compressed_path,
        block_size,
        expected_image_bytes,
    ) else {
        return false;
    };
    if actual_sha256 != expected_erofs_sha256 {
        return false;
    }
    if comp_file.sync_all().is_err() {
        return false;
    }

    if fs::rename(&compressed_path, staging_path).is_err() {
        return false;
    }
    cleanup.keep = true;
    if let Some(old_lock) = temp_guard.lock_file.replace(comp_file) {
        let _ = old_lock.unlock();
    }
    true
}

#[cfg(all(test, target_os = "macos"))]
mod apfs_compress_tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn apfs_compresses_compressible_erofs_blob_with_bit_exact_readback() {
        let dir = std::env::temp_dir().join(format!(
            "hack-image-store-apfs-test-{}-{}",
            std::process::id(),
            unix_now_s()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = ErofsLayerStore::open(&dir).expect("open store");

        let mut tar_bytes = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_bytes);
            // 512 KiB highly compressible payload (simulates ELF/text/node_modules).
            let payload = vec![b'A'; 512 * 1024];
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, "usr/share/payload.txt", &payload[..])
                .expect("append tar entry");
            builder.finish().expect("finish tar");
        }

        let res = store
            .ingest_layer_stream(
                io::Cursor::new(tar_bytes),
                &IngestLayerRequest::with_block_size("test:apfs-compress", ErofsBlockSize::Kib4),
            )
            .expect("ingest layer");

        let meta = fs::metadata(&res.blob_path).expect("stat published blob");
        assert_eq!(meta.len(), res.record.erofs_bytes);
        let allocated_bytes = meta.blocks().saturating_mul(512);
        // Logical EROFS is > 512 KiB; APFS UF_COMPRESSED must shrink real blocks dramatically.
        assert!(
            allocated_bytes < meta.len() / 2,
            "expected APFS compression to shrink allocated bytes ({allocated_bytes}) well below logical size ({})",
            meta.len()
        );

        let mut file = File::open(&res.blob_path).expect("open blob");
        let verified_sha = hash_and_verify_erofs_file(
            &mut file,
            &res.blob_path,
            ErofsBlockSize::Kib4,
            res.record.erofs_bytes,
        )
        .expect("bit-exact EROFS verification after APFS compression");
        assert_eq!(verified_sha, res.record.erofs_sha256);

        let _ = fs::remove_dir_all(&dir);
    }
}
