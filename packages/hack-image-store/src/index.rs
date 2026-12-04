//! Crash-safe atomic JSON index (`index.json`) for the shared EROFS layer store.
//!
//! Commit point: `index.json` is always published by writing to a sibling temp file,
//! calling `sync_all()`, atomically renaming over `index.json`, and fsyncing the parent
//! directory. Readers never observe a partially written index.

use crate::error::StoreError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Current on-disk schema version of `index.json`.
pub const LAYER_INDEX_SCHEMA_VERSION: u32 = 1;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Metadata record for a single content-addressed 16 KiB EROFS layer blob.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerRecord {
    /// Uncompressed OCI tar SHA-256 digest (`"sha256:<64 lowercase hex>"`).
    pub diff_id: String,
    /// Compressed (or raw) input stream SHA-256 digest (`"sha256:<64 lowercase hex>"`).
    pub compressed_digest: String,
    /// SHA-256 digest of the immutable 16 KiB-aligned `.erofs` image file.
    pub erofs_sha256: String,
    /// Exact on-disk byte size of the `.erofs` file (always a multiple of 16,384).
    pub erofs_bytes: u64,
    /// Total unpacked payload bytes read from the OCI layer tar.
    pub unpacked_bytes: u64,
    /// Total reachable inodes in the EROFS filesystem (including root).
    pub entry_count: u64,
    /// Active owner references keeping this layer pinned against GC.
    pub refs: BTreeSet<String>,
    /// Creation timestamp (Unix seconds).
    pub created_unix_s: u64,
}

/// On-disk manifest index tracking all EROFS layers keyed by `diff_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerIndex {
    /// Schema version (`LAYER_INDEX_SCHEMA_VERSION`).
    pub version: u32,
    /// Mapping from `diff_id` (`"sha256:..."`) to its immutable layer record.
    pub layers: BTreeMap<String, LayerRecord>,
}

impl Default for LayerIndex {
    fn default() -> Self {
        Self {
            version: LAYER_INDEX_SCHEMA_VERSION,
            layers: BTreeMap::new(),
        }
    }
}

impl LayerIndex {
    /// Load and validate `index.json`, returning an empty index if the file does not yet exist.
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

        let index: Self = serde_json::from_slice(&bytes).map_err(|e| StoreError::CorruptIndex {
            path: path.to_path_buf(),
            detail: format!("JSON parse error: {e}"),
        })?;
        index.validate(path)?;
        Ok(index)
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
            let mut file = File::options()
                .create_new(true)
                .write(true)
                .open(&tmp_path)
                .map_err(|e| {
                    StoreError::io(
                        "failed to create temporary index file",
                        Some(tmp_path.clone()),
                        e,
                    )
                })?;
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

    /// Validate schema version, digest formats, map key consistency, and ref invariants.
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
            if key != &record.diff_id {
                return Err(StoreError::CorruptIndex {
                    path: path.to_path_buf(),
                    detail: format!(
                        "index key '{key}' does not match record diff_id '{}'",
                        record.diff_id
                    ),
                });
            }
            validate_sha256_digest(&record.diff_id)?;
            validate_sha256_digest(&record.compressed_digest)?;
            validate_sha256_digest(&record.erofs_sha256)?;
            if record.erofs_bytes == 0
                || !record
                    .erofs_bytes
                    .is_multiple_of(crate::erofs::EROFS_BLOCK_SIZE as u64)
            {
                return Err(StoreError::CorruptIndex {
                    path: path.to_path_buf(),
                    detail: format!(
                        "record '{}' has non-16KiB-aligned erofs_bytes {}",
                        record.diff_id, record.erofs_bytes
                    ),
                });
            }
            for owner_ref in &record.refs {
                validate_owner_ref(owner_ref)?;
            }
        }

        Ok(())
    }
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

/// Validate an owner reference string (non-empty, bounded length, no NUL/control chars).
pub fn validate_owner_ref(owner_ref: &str) -> Result<(), StoreError> {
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

/// Helper returning the expected blob path for a validated `diff_id`.
pub(crate) fn blob_path_for_hex(root: &Path, diff_id_hex: &str) -> PathBuf {
    root.join("blobs")
        .join("sha256")
        .join(format!("{diff_id_hex}.erofs"))
}
