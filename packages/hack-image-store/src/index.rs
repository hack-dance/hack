//! Crash-safe atomic JSON index (`index.json`) for the shared EROFS layer store.
//!
//! Commit point: `index.json` is always published by writing to a sibling temp file,
//! calling `sync_all()`, atomically renaming over `index.json`, and fsyncing the parent
//! directory. Readers never observe a partially written index.
//!
//! ## Schema versions
//! - **v1 (`LAYER_INDEX_SCHEMA_VERSION_V1 = 1`)**: Legacy 16 KiB-only schema keyed by
//!   `diff_id` (`"sha256:<64hex>"`) with blob path `blobs/sha256/<64hex>.erofs`. Loaded
//!   transparently and upgraded in-memory to v2 without losing existing blobs.
//! - **v2 (`LAYER_INDEX_SCHEMA_VERSION = 2`)**: Dual block-size schema keyed by
//!   `"<diff_id>@<4k|16k>"` with blob paths `blobs/sha256/<64hex>.4k.erofs` and
//!   `blobs/sha256/<64hex>.16k.erofs`, allowing a single host store to serve 4 KiB and
//!   16 KiB Linux guest kernels simultaneously without collisions.

use crate::erofs::ErofsBlockSize;
use crate::error::StoreError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Legacy v1 on-disk schema version (16 KiB-only, keyed by `diff_id`).
pub const LAYER_INDEX_SCHEMA_VERSION_V1: u32 = 1;
/// Current on-disk schema version of `index.json` (keyed by `(diff_id, block_size)`).
pub const LAYER_INDEX_SCHEMA_VERSION: u32 = 2;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Metadata record for a single content-addressed 4 KiB or 16 KiB EROFS layer blob.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerRecord {
    /// Uncompressed OCI tar SHA-256 digest (`"sha256:<64 lowercase hex>"`).
    pub diff_id: String,
    /// EROFS block size of this blob (`4k` or `16k`; defaults to `16k` for v1 records).
    #[serde(default)]
    pub block_size: ErofsBlockSize,
    /// Compressed (or raw) input stream SHA-256 digest (`"sha256:<64 lowercase hex>"`).
    pub compressed_digest: String,
    /// SHA-256 digest of the immutable block-aligned `.erofs` image file.
    pub erofs_sha256: String,
    /// Exact on-disk byte size of the `.erofs` file (always a multiple of `block_size.bytes()`).
    pub erofs_bytes: u64,
    /// Total unpacked payload bytes read from the OCI layer tar.
    pub unpacked_bytes: u64,
    /// Total reachable inodes in the EROFS filesystem (including root).
    pub entry_count: u64,
    /// Active owner references keeping this layer pinned against GC.
    pub refs: BTreeSet<String>,
    /// Creation timestamp (Unix seconds).
    pub created_unix_s: u64,
    /// Optional explicit filename inside `blobs/sha256/` (retained for migrated v1 blobs
    /// named `<hex>.erofs`; `None` for v2 blobs named `<hex>.<4k|16k>.erofs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_file: Option<String>,
}

impl LayerRecord {
    /// Canonical v2 index key (`"<diff_id>@<4k|16k>"`).
    pub fn index_key(&self) -> String {
        layer_index_key(&self.diff_id, self.block_size)
    }

    /// Resolve the on-disk filename inside `blobs/sha256/` for this record.
    pub fn blob_filename(&self) -> Result<String, StoreError> {
        let hex = validate_sha256_digest(&self.diff_id)?;
        if let Some(custom) = &self.blob_file {
            return Ok(custom.clone());
        }
        Ok(format!("{hex}.{}.erofs", self.block_size.label()))
    }

    /// Resolve the full on-disk blob path under `store_root`.
    pub fn blob_path(&self, store_root: &Path) -> Result<PathBuf, StoreError> {
        let filename = self.blob_filename()?;
        Ok(store_root.join("blobs").join("sha256").join(filename))
    }
}

/// Ordered multi-layer OCI image record stored in `index.json`.
///
/// Tracks the exact OCI base-to-top `diff_id` order (`layer_diff_ids[0]` = base layer,
/// `layer_diff_ids[N - 1]` = topmost layer) so `plan-vmm --ref <image-ref>` can reconstruct
/// deterministic multi-layer VMM disk attachments and topmost-first OverlayFS `lowerdir` order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OciImageRecord {
    /// Image reference / owner key (e.g. `"alpine:3.20"`, `"app:dev"`).
    pub image_ref: String,
    /// Target EROFS block size for this image's layers (`4k` or `16k`).
    pub block_size: ErofsBlockSize,
    /// Ordered base-to-top uncompressed tar `diff_id`s (`layers[0]` = base, `layers[N-1]` = top).
    pub layer_diff_ids: Vec<String>,
    /// Optional OCI manifest digest (`"sha256:..."`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_digest: Option<String>,
    /// Optional OCI config digest (`"sha256:..."`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_digest: Option<String>,
    /// Optional target platform string (e.g. `"linux/arm64"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// Verified OCI image execution defaults (`Env`, `Entrypoint`, `Cmd`, `WorkingDir`,
    /// `User`, `StopSignal`, `ExposedPorts`, `Labels`) extracted during OCI ingestion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defaults: Option<crate::oci_manifest::OciImageDefaults>,
    /// Creation/update timestamp (Unix seconds).
    #[serde(default)]
    pub created_unix_s: u64,
}

impl OciImageRecord {
    /// Canonical v2 image index key (`"<image_ref>@<4k|16k>"`).
    pub fn index_key(&self) -> String {
        image_index_key(&self.image_ref, self.block_size)
    }
}

/// On-disk manifest index tracking all EROFS layers keyed by `(diff_id, block_size)`
/// and optional ordered multi-layer OCI image records keyed by `(image_ref, block_size)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerIndex {
    /// Schema version (`LAYER_INDEX_SCHEMA_VERSION`).
    pub version: u32,
    /// Mapping from canonical key (`"sha256:<hex>@<4k|16k>"`) to its immutable layer record.
    pub layers: BTreeMap<String, LayerRecord>,
    /// Optional mapping from canonical image key (`"<image_ref>@<4k|16k>"`) to its ordered layer list.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub images: BTreeMap<String, OciImageRecord>,
}

impl Default for LayerIndex {
    fn default() -> Self {
        Self {
            version: LAYER_INDEX_SCHEMA_VERSION,
            layers: BTreeMap::new(),
            images: BTreeMap::new(),
        }
    }
}

impl LayerIndex {
    /// Load and validate `index.json`, returning an empty index if the file does not yet exist.
    ///
    /// Legacy v1 (`version == 1`) indexes are validated against v1 invariants and migrated
    /// in-memory to v2 keys (`"<diff_id>@16k"`) while preserving their existing `<hex>.erofs`
    /// blob filenames.
    pub fn load(path: &Path) -> Result<Self, StoreError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => {
                return Err(StoreError::io(
                    "failed to read layer index",
                    Some(path.to_path_buf()),
                    err,
                ));
            }
        };

        let parsed: Self =
            serde_json::from_slice(&bytes).map_err(|e| StoreError::CorruptIndex {
                path: path.to_path_buf(),
                detail: format!("JSON parse error: {e}"),
            })?;

        if parsed.version == LAYER_INDEX_SCHEMA_VERSION_V1 {
            let migrated = migrate_v1_index(parsed, path)?;
            migrated.validate(path)?;
            return Ok(migrated);
        }

        parsed.validate(path)?;
        Ok(parsed)
    }

    /// Atomically persist the index to `path` (`write temp -> sync_all -> rename -> fsync dir`).
    pub fn save_atomic(&self, path: &Path) -> Result<(), StoreError> {
        self.validate(path)?;

        let parent = path.parent().ok_or_else(|| StoreError::CorruptIndex {
            path: path.to_path_buf(),
            detail: "index path has no parent directory".to_owned(),
        })?;
        fs::create_dir_all(parent).map_err(|e| {
            StoreError::io(
                "failed to create index parent directory",
                Some(parent.to_path_buf()),
                e,
            )
        })?;

        let serialized = serde_json::to_vec_pretty(self).map_err(|e| StoreError::CorruptIndex {
            path: path.to_path_buf(),
            detail: format!("JSON serialization error: {e}"),
        })?;

        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".index.json.tmp.{}.{seq}", std::process::id());
        let tmp_path = parent.join(tmp_name);

        let write_result = (|| -> Result<(), StoreError> {
            let mut open_opts = File::options();
            open_opts.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                // `create_new(true)` (`O_CREAT | O_EXCL`) already refuses symlinks atomically.
                open_opts.mode(0o600);
            }
            let mut file = open_opts.open(&tmp_path).map_err(|e| {
                StoreError::io(
                    "failed to create temporary index file",
                    Some(tmp_path.clone()),
                    e,
                )
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o600))
                    .map_err(|e| {
                        StoreError::io(
                            "failed to set private permissions on temporary index file",
                            Some(tmp_path.clone()),
                            e,
                        )
                    })?;
            }
            file.write_all(&serialized).map_err(|e| {
                StoreError::io(
                    "failed to write temporary index file",
                    Some(tmp_path.clone()),
                    e,
                )
            })?;
            file.sync_all().map_err(|e| {
                StoreError::io(
                    "failed to fsync temporary index file",
                    Some(tmp_path.clone()),
                    e,
                )
            })?;
            drop(file);

            fs::rename(&tmp_path, path).map_err(|e| {
                StoreError::io(
                    "failed to atomically rename index file",
                    Some(path.to_path_buf()),
                    e,
                )
            })?;
            sync_dir(parent)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }

    /// Validate schema version, digest formats, map key consistency, alignment, and ref invariants.
    pub fn validate(&self, path: &Path) -> Result<(), StoreError> {
        if self.version != LAYER_INDEX_SCHEMA_VERSION {
            return Err(StoreError::CorruptIndex {
                path: path.to_path_buf(),
                detail: format!(
                    "unsupported index version {}, expected {LAYER_INDEX_SCHEMA_VERSION}",
                    self.version
                ),
            });
        }

        for (key, record) in &self.layers {
            let expected_key = layer_index_key(&record.diff_id, record.block_size);
            if key != &expected_key {
                return Err(StoreError::CorruptIndex {
                    path: path.to_path_buf(),
                    detail: format!(
                        "index key '{key}' does not match expected key '{expected_key}'"
                    ),
                });
            }
            let hex = validate_sha256_digest(&record.diff_id)?;
            validate_sha256_digest(&record.compressed_digest)?;
            validate_sha256_digest(&record.erofs_sha256)?;
            if record.erofs_bytes == 0
                || !record
                    .erofs_bytes
                    .is_multiple_of(record.block_size.bytes_u64())
            {
                return Err(StoreError::CorruptIndex {
                    path: path.to_path_buf(),
                    detail: format!(
                        "record '{}' ({}) has non-{}-aligned erofs_bytes {}",
                        record.diff_id,
                        record.block_size,
                        record.block_size.human_label(),
                        record.erofs_bytes
                    ),
                });
            }
            if let Some(blob_file) = &record.blob_file {
                let legacy_name = format!("{hex}.erofs");
                let canonical_name = format!("{hex}.{}.erofs", record.block_size.label());
                if blob_file != &legacy_name && blob_file != &canonical_name {
                    return Err(StoreError::CorruptIndex {
                        path: path.to_path_buf(),
                        detail: format!(
                            "record '{}' has invalid blob_file '{blob_file}'",
                            record.diff_id
                        ),
                    });
                }
            }
            for owner_ref in &record.refs {
                validate_any_owner_ref(owner_ref)?;
            }
        }

        for (key, image) in &self.images {
            validate_owner_ref(&image.image_ref)?;
            let expected_key = image_index_key(&image.image_ref, image.block_size);
            if key != &expected_key {
                return Err(StoreError::CorruptIndex {
                    path: path.to_path_buf(),
                    detail: format!(
                        "image index key '{key}' does not match expected key '{expected_key}'"
                    ),
                });
            }
            if image.layer_diff_ids.is_empty() {
                return Err(StoreError::CorruptIndex {
                    path: path.to_path_buf(),
                    detail: format!("image record '{}' has an empty layer list", image.image_ref),
                });
            }
            for diff_id in &image.layer_diff_ids {
                validate_sha256_digest(diff_id)?;
            }
            if let Some(digest) = &image.manifest_digest {
                validate_sha256_digest(digest)?;
            }
            if let Some(digest) = &image.config_digest {
                validate_sha256_digest(digest)?;
            }
        }

        Ok(())
    }
}

fn migrate_v1_index(v1: LayerIndex, path: &Path) -> Result<LayerIndex, StoreError> {
    let mut migrated = BTreeMap::new();
    for (key, mut record) in v1.layers {
        if key != record.diff_id {
            return Err(StoreError::CorruptIndex {
                path: path.to_path_buf(),
                detail: format!(
                    "v1 index key '{key}' does not match record diff_id '{}'",
                    record.diff_id
                ),
            });
        }
        let hex = validate_sha256_digest(&record.diff_id)?.to_owned();
        if record.block_size != ErofsBlockSize::Kib16 {
            return Err(StoreError::CorruptIndex {
                path: path.to_path_buf(),
                detail: format!(
                    "v1 index record '{}' had non-16k block_size {}",
                    record.diff_id, record.block_size
                ),
            });
        }
        if record.blob_file.is_none() {
            record.blob_file = Some(format!("{hex}.erofs"));
        }
        let v2_key = layer_index_key(&record.diff_id, ErofsBlockSize::Kib16);
        migrated.insert(v2_key, record);
    }

    Ok(LayerIndex {
        version: LAYER_INDEX_SCHEMA_VERSION,
        layers: migrated,
        images: BTreeMap::new(),
    })
}

/// Build the canonical v2 index key for a `(diff_id, block_size)` pair (`"<diff_id>@<4k|16k>"`).
pub fn layer_index_key(diff_id: &str, block_size: ErofsBlockSize) -> String {
    format!("{diff_id}@{}", block_size.label())
}

/// Build the canonical v2 image index key for an `(image_ref, block_size)` pair
/// (`"<image_ref>@<4k|16k>"`).
pub fn image_index_key(image_ref: &str, block_size: ErofsBlockSize) -> String {
    format!("{image_ref}@{}", block_size.label())
}

/// Parse a managed blob filename inside `blobs/sha256/`.
///
/// Recognizes:
/// - `<64hex>.4k.erofs` -> `Some(("sha256:<64hex>", Some(ErofsBlockSize::Kib4)))`
/// - `<64hex>.16k.erofs` -> `Some(("sha256:<64hex>", Some(ErofsBlockSize::Kib16)))`
/// - `<64hex>.erofs` (legacy v1) -> `Some(("sha256:<64hex>", None))`
pub fn parse_blob_filename(file_name: &str) -> Option<(String, Option<ErofsBlockSize>)> {
    let stem = file_name.strip_suffix(".erofs")?;
    if let Some(hex) = stem.strip_suffix(".4k")
        && is_valid_sha256_hex(hex)
    {
        return Some((format!("sha256:{hex}"), Some(ErofsBlockSize::Kib4)));
    }
    if let Some(hex) = stem.strip_suffix(".16k")
        && is_valid_sha256_hex(hex)
    {
        return Some((format!("sha256:{hex}"), Some(ErofsBlockSize::Kib16)));
    }
    if is_valid_sha256_hex(stem) {
        return Some((format!("sha256:{stem}"), None));
    }
    None
}

/// Validate a `"sha256:<64 lowercase hex chars>"` digest string and return the 64-char hex slice.
pub fn validate_sha256_digest(digest: &str) -> Result<&str, StoreError> {
    let Some(hex) = digest.strip_prefix("sha256:") else {
        return Err(StoreError::InvalidDigest {
            value: digest.to_owned(),
        });
    };
    if !is_valid_sha256_hex(hex) {
        return Err(StoreError::InvalidDigest {
            value: digest.to_owned(),
        });
    }
    Ok(hex)
}

/// Check whether `hex` is exactly 64 lowercase hexadecimal ASCII characters.
pub fn is_valid_sha256_hex(hex: &str) -> bool {
    hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Format a 32-byte SHA-256 digest as `"sha256:<64 lowercase hex>"`.
pub fn format_sha256_digest(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(7 + bytes.len() * 2);
    out.push_str("sha256:");
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Reserved internal owner-reference prefix for in-flight [`crate::StoreTransaction`] claims.
///
/// Public store write APIs reject caller-supplied references with this prefix so GC's
/// abandoned-transaction recovery can never prune a committed caller-owned reference.
pub(crate) const TXN_OWNER_PREFIX: &str = "txn:";

/// Validate any owner reference string (including internal `txn:` transaction tokens).
pub(crate) fn validate_any_owner_ref(owner_ref: &str) -> Result<(), StoreError> {
    if owner_ref.is_empty()
        || owner_ref.len() > 256
        || owner_ref.bytes().any(|b| b < 0x20 || b == 0x7F)
    {
        return Err(StoreError::InvalidOwnerRef {
            value: owner_ref.to_owned(),
        });
    }
    Ok(())
}

/// Validate a caller-supplied owner reference string (non-empty, bounded length, no NUL/control
/// chars, and not using the reserved internal `"txn:"` transaction prefix).
pub fn validate_owner_ref(owner_ref: &str) -> Result<(), StoreError> {
    validate_any_owner_ref(owner_ref)?;
    if owner_ref.starts_with(TXN_OWNER_PREFIX) {
        return Err(StoreError::InvalidOwnerRef {
            value: owner_ref.to_owned(),
        });
    }
    Ok(())
}

/// Best-effort parent directory `fsync` on Unix for crash-safe atomic renames.
pub(crate) fn sync_dir(dir: &Path) -> Result<(), StoreError> {
    #[cfg(unix)]
    {
        let handle = File::open(dir).map_err(|e| {
            StoreError::io(
                "failed to open directory for fsync",
                Some(dir.to_path_buf()),
                e,
            )
        })?;
        handle
            .sync_all()
            .map_err(|e| StoreError::io("failed to fsync directory", Some(dir.to_path_buf()), e))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Helper returning the canonical v2 blob path for a validated `(diff_id_hex, block_size)`.
pub(crate) fn blob_path_for_hex_and_block_size(
    root: &Path,
    diff_id_hex: &str,
    block_size: ErofsBlockSize,
) -> PathBuf {
    root.join("blobs")
        .join("sha256")
        .join(format!("{diff_id_hex}.{}.erofs", block_size.label()))
}
