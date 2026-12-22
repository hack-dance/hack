//! OCI Image Manifest, Image Config, and 4× parallel multi-layer EROFS ingestion.
//!
//! Parses standard OCI Image Manifest v1 (`application/vnd.oci.image.manifest.v1+json`),
//! Docker Image Manifest V2 Schema 2 (`application/vnd.docker.distribution.manifest.v2+json`),
//! OCI Image Index (`application/vnd.oci.image.index.v1+json`), and OCI Image Config JSON,
//! then ingests all layers from an OCI Image Layout (`index.json` + `blobs/sha256/<hex>`)
//! into [`ErofsLayerStore`] using a bounded pool of up to [`MAX_LAYER_CONCURRENCY`] (4)
//! parallel worker threads while preserving exact deterministic base-to-top layer order.
//!
//! ## Concurrency & Commit Boundaries
//! - Each worker opens its layer blob independently and calls
//!   [`ErofsLayerStore::ingest_layer_stream`].
//! - Decompression (gzip / zstd / plain tar), single-pass compressed + uncompressed SHA-256
//!   verification, and 4 KiB / 16 KiB EROFS staging writes run concurrently across up to
//!   4 worker threads.
//! - Only the final atomic `.erofs` blob rename and `index.json` commit acquire the store's
//!   internal mutex, ensuring crash-safe atomic publication without serializing decompression.

use crate::containerd::MAX_PLAN_LAYERS;
use crate::erofs::{BoundedStreamReader, ErofsBlockSize, ErofsBuildOptions};
use crate::error::StoreError;
use crate::index::{
    OciImageRecord, format_sha256_digest, is_valid_sha256_hex, validate_owner_ref,
    validate_sha256_digest,
};
use crate::runtime::{
    ErofsLayerInput, ImageDigest, ImageLayerSpec, PreparedImage, RuntimeKind, compute_snapshot_key,
};
use crate::store::{
    ErofsLayerStore, GZIP_MAGIC, IngestLayerRequest, IngestLayerResult, LayerCompression,
    MultiZstdDecoder, SquashedLayerSource, StoreTransaction, ZSTD_MAGIC, ZSTD_SKIP_MAGIC_TAIL,
};
use flate2::read::MultiGzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// Standard OCI Image Manifest v1 media type.
pub const OCI_IMAGE_MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";
/// Docker Registry HTTP API V2 Schema 2 manifest media type.
pub const DOCKER_MANIFEST_V2_MEDIA_TYPE: &str =
    "application/vnd.docker.distribution.manifest.v2+json";
/// Standard OCI Image Index v1 media type.
pub const OCI_IMAGE_INDEX_MEDIA_TYPE: &str = "application/vnd.oci.image.index.v1+json";
/// Docker Manifest List V2 Schema 2 media type.
pub const DOCKER_MANIFEST_LIST_V2_MEDIA_TYPE: &str =
    "application/vnd.docker.distribution.manifest.list.v2+json";
/// Standard OCI Image Config v1 media type.
pub const OCI_IMAGE_CONFIG_MEDIA_TYPE: &str = "application/vnd.oci.image.config.v1+json";
/// Docker Image Config v1 media type.
pub const DOCKER_IMAGE_CONFIG_MEDIA_TYPE: &str = "application/vnd.docker.container.image.v1+json";
/// Standard OCI uncompressed tar layer media type.
pub const OCI_LAYER_TAR_MEDIA_TYPE: &str = "application/vnd.oci.image.layer.v1.tar";
/// Standard OCI gzip-compressed tar layer media type.
pub const OCI_LAYER_TAR_GZIP_MEDIA_TYPE: &str = "application/vnd.oci.image.layer.v1.tar+gzip";
/// Standard OCI zstd-compressed tar layer media type.
pub const OCI_LAYER_TAR_ZSTD_MEDIA_TYPE: &str = "application/vnd.oci.image.layer.v1.tar+zstd";
/// Docker gzip-compressed tar layer media type.
pub const DOCKER_LAYER_TAR_GZIP_MEDIA_TYPE: &str =
    "application/vnd.docker.image.rootfs.diff.tar.gzip";

/// Maximum parallel worker threads used by [`ingest_oci_layout`].
pub const MAX_LAYER_CONCURRENCY: usize = 4;
/// Default maximum layer count permitted per OCI manifest (aligns with [`MAX_PLAN_LAYERS`]).
pub const MAX_OCI_LAYERS: usize = MAX_PLAN_LAYERS;
/// Hard ceiling on `OciIngestOptions::max_layers` to prevent unbounded thread/descriptor fanout.
pub const MAX_OCI_LAYERS_HARD_CAP: usize = 128;
/// Maximum byte length permitted for `index.json`, manifest JSON, or config JSON (4 MiB).
pub const MAX_OCI_JSON_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum archive member count permitted during bounded extraction in [`ingest_oci_archive_tar`].
pub const MAX_OCI_ARCHIVE_ENTRIES: usize = 1024;
/// Default maximum decoded byte budget permitted for an OCI / Docker save archive tarball (16 GiB).
pub const DEFAULT_MAX_OCI_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024 * 1024;

static ARCHIVE_EXTRACT_SEQ: AtomicU64 = AtomicU64::new(1);
/// Maximum nesting depth when dereferencing OCI Image Index descriptors.
const MAX_INDEX_DEPTH: usize = 2;

const OCI_REF_NAME_ANNOTATION: &str = "org.opencontainers.image.ref.name";

/// OCI `oci-layout` marker file (`{"imageLayoutVersion": "1.0.0"}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OciLayoutMarker {
    /// OCI Image Layout specification version (must be `"1.0.0"`).
    pub image_layout_version: String,
}

/// Target platform metadata attached to an [`OciDescriptor`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OciPlatform {
    /// CPU architecture (e.g. `"arm64"`, `"amd64"`).
    pub architecture: String,
    /// Operating system (e.g. `"linux"`).
    pub os: String,
    /// Optional CPU variant (e.g. `"v8"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

impl OciPlatform {
    /// Linux guest platform matching the host CPU, including on macOS hosts.
    /// Unknown architectures require an explicit selection rather than guessing.
    pub fn host_linux() -> Option<&'static str> {
        match std::env::consts::ARCH {
            "x86_64" => Some("linux/amd64"),
            "aarch64" => Some("linux/arm64"),
            _ => None,
        }
    }

    /// Format as canonical `"<os>/<architecture>[/<variant>]"` platform string.
    pub fn canonical_string(&self) -> String {
        match &self.variant {
            Some(variant) if !variant.is_empty() => {
                format!("{}/{}/{}", self.os, self.architecture, variant)
            }
            _ => format!("{}/{}", self.os, self.architecture),
        }
    }

    /// Check whether this platform matches a requested `"os/arch"` or `"os/arch/variant"` string.
    pub fn matches(&self, target: &str) -> bool {
        let canonical = self.canonical_string();
        if canonical == target {
            return true;
        }
        format!("{}/{}", self.os, self.architecture) == target
    }
}

/// OCI content descriptor referencing a blob in `blobs/sha256/<hex>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OciDescriptor {
    /// Descriptor media type.
    pub media_type: String,
    /// Content digest (`"sha256:<64 lowercase hex>"`).
    pub digest: String,
    /// Exact byte size of the referenced blob.
    pub size: u64,
    /// Optional target platform for multi-arch indexes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<OciPlatform>,
    /// Optional descriptor annotations (e.g. `org.opencontainers.image.ref.name`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub annotations: BTreeMap<String, String>,
}

/// OCI Image Layout `index.json` or multi-architecture OCI Image Index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OciImageIndex {
    /// Schema version (must be `2`).
    pub schema_version: u32,
    /// Optional index media type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    /// Candidate image manifest or nested index descriptors.
    pub manifests: Vec<OciDescriptor>,
    /// Optional index-level annotations.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub annotations: BTreeMap<String, String>,
}

/// Parsed OCI Image Manifest v1 or Docker Image Manifest V2 Schema 2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OciImageManifest {
    /// Schema version (must be `2`).
    pub schema_version: u32,
    /// Optional manifest media type (`OCI_IMAGE_MANIFEST_MEDIA_TYPE` or `DOCKER_MANIFEST_V2_MEDIA_TYPE`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    /// Image config descriptor.
    pub config: OciDescriptor,
    /// Ordered base-to-top filesystem layer descriptors.
    pub layers: Vec<OciDescriptor>,
    /// Optional manifest annotations.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub annotations: BTreeMap<String, String>,
}

/// OCI Image Config `config` object containing container execution defaults.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OciContainerConfig {
    /// Default environment entries formatted as `"KEY=VALUE"`.
    #[serde(rename = "Env", default)]
    pub env: Option<Vec<String>>,
    /// Default command arguments.
    #[serde(rename = "Cmd", default)]
    pub cmd: Option<Vec<String>>,
    /// Default container entrypoint vector.
    #[serde(rename = "Entrypoint", default)]
    pub entrypoint: Option<Vec<String>>,
    /// Default working directory inside the container.
    #[serde(rename = "WorkingDir", default)]
    pub working_dir: Option<String>,
    /// Default user string (e.g. `"1000:1000"` or `"node"`).
    #[serde(rename = "User", default)]
    pub user: Option<String>,
    /// Default stop signal string (e.g. `"SIGINT"`, `"SIGTERM"`).
    #[serde(rename = "StopSignal", default)]
    pub stop_signal: Option<String>,
    /// Exposed port map (keys like `"8080/tcp"`).
    #[serde(rename = "ExposedPorts", default)]
    pub exposed_ports: Option<BTreeMap<String, serde_json::Value>>,
    /// Arbitrary OCI image labels.
    #[serde(rename = "Labels", default)]
    pub labels: Option<BTreeMap<String, String>>,
}

/// OCI Image Config `rootfs` object listing uncompressed layer `diff_id`s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OciRootfs {
    /// Rootfs type (must be `"layers"`).
    #[serde(rename = "type")]
    pub rootfs_type: String,
    /// Ordered base-to-top uncompressed tar SHA-256 digests (`"sha256:..."`).
    pub diff_ids: Vec<String>,
}

/// Parsed OCI Image Config JSON (`application/vnd.oci.image.config.v1+json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OciImageConfig {
    /// Target CPU architecture (e.g. `"arm64"`).
    pub architecture: String,
    /// Target OS (e.g. `"linux"`).
    pub os: String,
    /// Optional architecture variant (e.g. `"v8"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    /// Optional container execution defaults block.
    #[serde(default)]
    pub config: Option<OciContainerConfig>,
    /// Ordered uncompressed layer `diff_ids`.
    pub rootfs: OciRootfs,
}

impl OciImageConfig {
    /// Format canonical `"<os>/<architecture>[/<variant>]"` platform string.
    pub fn platform_string(&self) -> String {
        match &self.variant {
            Some(variant) if !variant.is_empty() => {
                format!("{}/{}/{}", self.os, self.architecture, variant)
            }
            _ => format!("{}/{}", self.os, self.architecture),
        }
    }

    /// Extract normalized [`OciImageDefaults`] from `self.config`.
    pub fn extract_defaults(&self) -> Result<OciImageDefaults, StoreError> {
        let Some(cfg) = &self.config else {
            return Ok(OciImageDefaults::default());
        };

        let mut env = BTreeMap::new();
        if let Some(entries) = &cfg.env {
            for entry in entries {
                if entry.contains('\0') {
                    return Err(StoreError::invalid_manifest(
                        None,
                        "OCI config Env entry contains NUL byte",
                    ));
                }
                let (key, value) = match entry.split_once('=') {
                    Some((k, v)) => (k, v),
                    None => (entry.as_str(), ""),
                };
                if key.is_empty() {
                    return Err(StoreError::invalid_manifest(
                        None,
                        format!("OCI config Env entry '{entry}' has an empty key"),
                    ));
                }
                env.insert(key.to_owned(), value.to_owned());
            }
        }

        let cmd = cfg.cmd.clone().unwrap_or_default();
        for arg in &cmd {
            if arg.contains('\0') {
                return Err(StoreError::invalid_manifest(
                    None,
                    "OCI config Cmd entry contains NUL byte",
                ));
            }
        }

        let entrypoint = cfg.entrypoint.clone().unwrap_or_default();
        for arg in &entrypoint {
            if arg.contains('\0') {
                return Err(StoreError::invalid_manifest(
                    None,
                    "OCI config Entrypoint entry contains NUL byte",
                ));
            }
        }

        let working_dir = cfg
            .working_dir
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(dir) = &working_dir
            && dir.contains('\0')
        {
            return Err(StoreError::invalid_manifest(
                None,
                "OCI config WorkingDir contains NUL byte",
            ));
        }

        let user = cfg
            .user
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(u) = &user
            && u.contains('\0')
        {
            return Err(StoreError::invalid_manifest(
                None,
                "OCI config User contains NUL byte",
            ));
        }

        let stop_signal = match cfg.stop_signal.as_deref() {
            None => None,
            Some(raw) => {
                if raw.contains('\0') {
                    return Err(StoreError::invalid_manifest(
                        None,
                        "OCI config StopSignal contains NUL byte",
                    ));
                }
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else if trimmed.len() > 32
                    || !trimmed
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'_')
                {
                    return Err(StoreError::invalid_manifest(
                        None,
                        format!("OCI config StopSignal '{trimmed}' contains invalid characters"),
                    ));
                } else {
                    Some(trimmed.to_owned())
                }
            }
        };

        let exposed_ports = cfg
            .exposed_ports
            .as_ref()
            .map(|ports| ports.keys().cloned().collect())
            .unwrap_or_default();

        let labels = cfg.labels.clone().unwrap_or_default();

        Ok(OciImageDefaults {
            env,
            cmd,
            entrypoint,
            working_dir,
            user,
            stop_signal,
            exposed_ports,
            labels,
        })
    }
}

/// Container runtime defaults extracted from an OCI Image Config JSON.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OciImageDefaults {
    /// Deterministic `KEY -> VALUE` environment map parsed from `config.Env`.
    pub env: BTreeMap<String, String>,
    /// Default command arguments from `config.Cmd`.
    pub cmd: Vec<String>,
    /// Default entrypoint vector from `config.Entrypoint`.
    pub entrypoint: Vec<String>,
    /// Default working directory from `config.WorkingDir` (`None` if omitted or empty).
    pub working_dir: Option<String>,
    /// Default user spec from `config.User` (`None` if omitted or empty).
    pub user: Option<String>,
    /// Default stop signal from `config.StopSignal` (`None` if omitted or empty).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_signal: Option<String>,
    /// Sorted exposed port specs from `config.ExposedPorts` (e.g. `"8080/tcp"`).
    pub exposed_ports: Vec<String>,
    /// Deterministic image labels from `config.Labels`.
    pub labels: BTreeMap<String, String>,
}

/// Options controlling [`ingest_oci_layout`].
#[derive(Debug, Clone)]
pub struct OciIngestOptions {
    /// Target EROFS block size (`4k` or `16k`; defaults to [`ErofsBlockSize::Kib16`]).
    pub block_size: ErofsBlockSize,
    /// Owner reference pinned on every ingested layer in [`ErofsLayerStore`].
    pub owner_ref: String,
    /// Optional explicit human-readable image reference override.
    ///
    /// When `None`, falls back to the manifest descriptor's
    /// `org.opencontainers.image.ref.name` annotation or the manifest digest.
    pub image_ref: Option<String>,
    /// Optional `"sha256:..."` manifest digest selector when `index.json` has multiple entries.
    pub manifest_digest: Option<String>,
    /// Verify an exported config before adding any layer or image reference.
    /// With a manifest selector, require the exact leaf manifest as well.
    pub expected_config: Option<String>,
    /// Optional platform selector (e.g. `"linux/arm64"`) for multi-arch `index.json`.
    pub platform: Option<String>,
    /// Worker thread cap (clamped to `1..=MAX_LAYER_CONCURRENCY`, default `4`).
    pub max_concurrency: usize,
    /// Maximum layer count permitted (clamped to `1..=MAX_OCI_LAYERS_HARD_CAP`, default `32`).
    pub max_layers: usize,
    /// Per-layer EROFS builder options and safety bounds (`block_size` is synced from `self.block_size`).
    pub build_options: ErofsBuildOptions,
    /// When true, flatten all ordered OCI layers into a single content-addressed EROFS image
    /// (eliminating per-layer `virtio-blk` devices and multi-layer OverlayFS lookup depth).
    pub squash: bool,
}

impl OciIngestOptions {
    /// Construct default 16 KiB ingestion options pinned to `owner_ref` with 4× concurrency.
    pub fn new(owner_ref: impl Into<String>) -> Self {
        Self {
            block_size: ErofsBlockSize::Kib16,
            owner_ref: owner_ref.into(),
            image_ref: None,
            manifest_digest: None,
            expected_config: None,
            platform: None,
            max_concurrency: MAX_LAYER_CONCURRENCY,
            max_layers: MAX_OCI_LAYERS,
            build_options: ErofsBuildOptions::default(),
            squash: false,
        }
    }

    fn verify_export(&self, config: &str, manifest: &str) -> Result<(), StoreError> {
        let Some(expected) = &self.expected_config else {
            return Ok(());
        };
        validate_sha256_digest(expected)?;
        if expected != config {
            return Err(StoreError::DigestMismatch {
                kind: "config_digest",
                expected: expected.clone(),
                actual: config.to_owned(),
            });
        }
        if let Some(selected) = &self.manifest_digest
            && selected != manifest
        {
            return Err(StoreError::DigestMismatch {
                kind: "manifest_digest",
                expected: selected.clone(),
                actual: manifest.to_owned(),
            });
        }
        Ok(())
    }

    /// Construct ingestion options targeting `block_size` (`Kib4` or `Kib16`), pinned to `owner_ref`.
    pub fn with_block_size(owner_ref: impl Into<String>, block_size: ErofsBlockSize) -> Self {
        Self {
            block_size,
            build_options: ErofsBuildOptions {
                block_size,
                ..ErofsBuildOptions::default()
            },
            ..Self::new(owner_ref)
        }
    }
}

/// Per-layer ingestion summary returned inside [`IngestedOciImage`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestedOciLayer {
    /// Zero-based index in OCI base-to-top layer order.
    pub layer_index: usize,
    /// Uncompressed OCI layer `diff_id` (`"sha256:..."`).
    pub diff_id: String,
    /// Compressed OCI blob digest (`"sha256:..."`).
    pub compressed_digest: String,
    /// Manifest layer media type.
    pub media_type: String,
    /// Path to the immutable `.erofs` blob in [`ErofsLayerStore`].
    pub erofs_path: PathBuf,
    /// SHA-256 digest of the `.erofs` blob.
    pub erofs_sha256: String,
    /// On-disk byte size of the `.erofs` blob.
    pub erofs_bytes: u64,
    /// Total unpacked payload bytes read from the layer tar.
    pub unpacked_bytes: u64,
    /// Total reachable EROFS inodes in this layer.
    pub entry_count: u64,
    /// `true` when an existing verified `.erofs` blob was reused without rebuilding.
    pub deduplicated: bool,
}

/// Complete result of ingesting an OCI Image Layout via [`ingest_oci_layout`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestedOciImage {
    /// Prepared image metadata with ordered base-to-top EROFS layer paths.
    pub prepared: PreparedImage,
    /// Full layer specification ready to hand directly to [`crate::ContainerRuntime::prepare_image`].
    pub image_layer_spec: ImageLayerSpec,
    /// Extracted container defaults (`Env`, `Cmd`, `Entrypoint`, `WorkingDir`, `User`, `ExposedPorts`, `Labels`).
    pub defaults: OciImageDefaults,
    /// Canonical target platform string from OCI image config (e.g. `"linux/arm64"`).
    pub platform: String,
    /// Validated OCI manifest digest (`"sha256:..."`).
    pub manifest_digest: String,
    /// Validated OCI config digest (`"sha256:..."`).
    pub config_digest: String,
    /// EROFS block size produced for every layer in this image.
    pub block_size: ErofsBlockSize,
    /// Per-layer ingestion details in exact deterministic OCI base-to-top order.
    pub layers: Vec<IngestedOciLayer>,
    /// Number of layers reused from the store via content-addressed deduplication.
    pub deduplicated_layers: usize,
}

/// Parse and validate an OCI Image Manifest v1 or Docker V2 Schema 2 manifest from raw JSON bytes.
pub fn parse_oci_manifest(bytes: &[u8]) -> Result<OciImageManifest, StoreError> {
    parse_oci_manifest_with_path(bytes, None)
}

fn parse_oci_manifest_with_path(
    bytes: &[u8],
    path: Option<PathBuf>,
) -> Result<OciImageManifest, StoreError> {
    if bytes.len() as u64 > MAX_OCI_JSON_BYTES {
        return Err(StoreError::LimitExceeded {
            limit: "max_oci_manifest_bytes",
            max: MAX_OCI_JSON_BYTES,
            actual: bytes.len() as u64,
        });
    }
    let manifest: OciImageManifest = serde_json::from_slice(bytes).map_err(|e| {
        StoreError::invalid_manifest(path.clone(), format!("manifest JSON parse error: {e}"))
    })?;

    if manifest.schema_version != 2 {
        return Err(StoreError::invalid_manifest(
            path,
            format!(
                "unsupported manifest schemaVersion {}, expected 2",
                manifest.schema_version
            ),
        ));
    }

    if let Some(media_type) = &manifest.media_type
        && !is_supported_manifest_media_type(media_type)
    {
        return Err(StoreError::invalid_manifest(
            path,
            format!("unsupported manifest mediaType '{media_type}'"),
        ));
    }

    validate_sha256_digest(&manifest.config.digest)?;
    if !manifest.config.media_type.is_empty()
        && manifest.config.media_type != OCI_IMAGE_CONFIG_MEDIA_TYPE
        && manifest.config.media_type != DOCKER_IMAGE_CONFIG_MEDIA_TYPE
    {
        return Err(StoreError::invalid_manifest(
            path,
            format!(
                "unsupported image config mediaType '{}'",
                manifest.config.media_type
            ),
        ));
    }

    if manifest.layers.is_empty() {
        return Err(StoreError::invalid_manifest(
            path,
            "manifest must contain at least one filesystem layer",
        ));
    }
    if manifest.layers.len() > MAX_OCI_LAYERS_HARD_CAP {
        return Err(StoreError::LimitExceeded {
            limit: "max_oci_layers",
            max: MAX_OCI_LAYERS_HARD_CAP as u64,
            actual: manifest.layers.len() as u64,
        });
    }

    for (idx, layer) in manifest.layers.iter().enumerate() {
        validate_sha256_digest(&layer.digest)?;
        if compression_for_layer_media_type(&layer.media_type).is_none() {
            return Err(StoreError::invalid_manifest(
                path,
                format!(
                    "layer {idx} has unsupported mediaType '{}'",
                    layer.media_type
                ),
            ));
        }
    }

    Ok(manifest)
}

/// Parse and validate an OCI Image Config JSON document from raw bytes.
pub fn parse_oci_image_config(bytes: &[u8]) -> Result<OciImageConfig, StoreError> {
    parse_oci_image_config_with_path(bytes, None)
}

fn parse_oci_image_config_with_path(
    bytes: &[u8],
    path: Option<PathBuf>,
) -> Result<OciImageConfig, StoreError> {
    if bytes.len() as u64 > MAX_OCI_JSON_BYTES {
        return Err(StoreError::LimitExceeded {
            limit: "max_oci_config_bytes",
            max: MAX_OCI_JSON_BYTES,
            actual: bytes.len() as u64,
        });
    }
    let config: OciImageConfig = serde_json::from_slice(bytes).map_err(|e| {
        StoreError::invalid_manifest(path.clone(), format!("image config JSON parse error: {e}"))
    })?;

    if config.architecture.trim().is_empty() || config.os.trim().is_empty() {
        return Err(StoreError::invalid_manifest(
            path,
            "image config must declare non-empty 'os' and 'architecture'",
        ));
    }
    if config.rootfs.rootfs_type != "layers" {
        return Err(StoreError::invalid_manifest(
            path,
            format!(
                "unsupported rootfs.type '{}', expected 'layers'",
                config.rootfs.rootfs_type
            ),
        ));
    }
    if config.rootfs.diff_ids.is_empty() {
        return Err(StoreError::invalid_manifest(
            path,
            "image config rootfs.diff_ids must not be empty",
        ));
    }
    for diff_id in &config.rootfs.diff_ids {
        validate_sha256_digest(diff_id)?;
    }

    Ok(config)
}

/// Parse and validate an OCI Image Index (`index.json`) from raw bytes.
pub fn parse_oci_image_index(bytes: &[u8]) -> Result<OciImageIndex, StoreError> {
    parse_oci_image_index_with_path(bytes, None)
}

fn parse_oci_image_index_with_path(
    bytes: &[u8],
    path: Option<PathBuf>,
) -> Result<OciImageIndex, StoreError> {
    if bytes.len() as u64 > MAX_OCI_JSON_BYTES {
        return Err(StoreError::LimitExceeded {
            limit: "max_oci_index_bytes",
            max: MAX_OCI_JSON_BYTES,
            actual: bytes.len() as u64,
        });
    }
    let index: OciImageIndex = serde_json::from_slice(bytes).map_err(|e| {
        StoreError::invalid_manifest(path.clone(), format!("OCI index JSON parse error: {e}"))
    })?;

    if index.schema_version != 2 {
        return Err(StoreError::invalid_manifest(
            path,
            format!(
                "unsupported OCI index schemaVersion {}, expected 2",
                index.schema_version
            ),
        ));
    }
    if let Some(media_type) = &index.media_type
        && !is_supported_index_media_type(media_type)
    {
        return Err(StoreError::invalid_manifest(
            path,
            format!("unsupported OCI index mediaType '{media_type}'"),
        ));
    }
    if index.manifests.is_empty() {
        return Err(StoreError::invalid_manifest(
            path,
            "OCI index contains no manifest descriptors",
        ));
    }
    for desc in &index.manifests {
        validate_sha256_digest(&desc.digest)?;
    }
    Ok(index)
}

/// Ingest a multi-layer OCI Image Layout directory (`index.json` + `blobs/sha256/<digest>`)
/// into `store` using up to [`MAX_LAYER_CONCURRENCY`] (4) parallel worker threads.
///
/// Validates layout metadata, manifest and config digests, layer count ceilings, and every
/// layer's compressed digest and uncompressed `diff_id`, preserving exact deterministic
/// base-to-top OCI layer order in the returned [`IngestedOciImage`].
pub fn ingest_oci_layout(
    store: &ErofsLayerStore,
    layout_dir: &Path,
    options: OciIngestOptions,
) -> Result<IngestedOciImage, StoreError> {
    validate_owner_ref(&options.owner_ref)?;
    if let Some(selected_digest) = &options.manifest_digest {
        validate_sha256_digest(selected_digest)?;
    }

    let layout_meta = fs::metadata(layout_dir).map_err(|e| {
        StoreError::io(
            "failed to stat OCI layout directory",
            Some(layout_dir.to_path_buf()),
            e,
        )
    })?;
    if !layout_meta.is_dir() {
        return Err(StoreError::invalid_manifest(
            Some(layout_dir.to_path_buf()),
            "OCI layout path is not a directory",
        ));
    }

    // Validate optional `oci-layout` marker file when present.
    let marker_path = layout_dir.join("oci-layout");
    if marker_path.exists() {
        let marker_bytes = read_bounded_file(&marker_path, MAX_OCI_JSON_BYTES)?;
        let marker: OciLayoutMarker = serde_json::from_slice(&marker_bytes).map_err(|e| {
            StoreError::invalid_manifest(
                Some(marker_path.clone()),
                format!("oci-layout JSON parse error: {e}"),
            )
        })?;
        if marker.image_layout_version != "1.0.0" {
            return Err(StoreError::invalid_manifest(
                Some(marker_path),
                format!(
                    "unsupported imageLayoutVersion '{}', expected '1.0.0'",
                    marker.image_layout_version
                ),
            ));
        }
    }

    let blobs_sha256_dir = layout_dir.join("blobs").join("sha256");
    if !blobs_sha256_dir.is_dir() {
        return Err(StoreError::invalid_manifest(
            Some(blobs_sha256_dir),
            "OCI layout missing blobs/sha256 directory",
        ));
    }

    let index_path = layout_dir.join("index.json");
    let index_bytes = read_bounded_file(&index_path, MAX_OCI_JSON_BYTES)?;
    let root_index = parse_oci_image_index_with_path(&index_bytes, Some(index_path.clone()))?;

    let (manifest_desc, manifest_bytes, manifest_path) = resolve_manifest_descriptor(
        &blobs_sha256_dir,
        &root_index,
        options.manifest_digest.as_deref(),
        options.platform.as_deref(),
        0,
    )?;

    let manifest = parse_oci_manifest_with_path(&manifest_bytes, Some(manifest_path.clone()))?;
    options.verify_export(&manifest.config.digest, &manifest_desc.digest)?;

    let effective_max_layers = options.max_layers.clamp(1, MAX_OCI_LAYERS_HARD_CAP);
    if manifest.layers.len() > effective_max_layers {
        return Err(StoreError::LimitExceeded {
            limit: "max_oci_layers",
            max: effective_max_layers as u64,
            actual: manifest.layers.len() as u64,
        });
    }

    // Read and digest-verify the OCI image config blob.
    let (config_bytes, config_path) = read_and_verify_json_blob(
        &blobs_sha256_dir,
        &manifest.config.digest,
        manifest.config.size,
        "config_digest",
    )?;
    let config = parse_oci_image_config_with_path(&config_bytes, Some(config_path))?;

    if config.rootfs.diff_ids.len() != manifest.layers.len() {
        return Err(StoreError::invalid_manifest(
            Some(manifest_path),
            format!(
                "layer count mismatch: manifest declares {} layers, config rootfs.diff_ids declares {}",
                manifest.layers.len(),
                config.rootfs.diff_ids.len()
            ),
        ));
    }

    let defaults = config.extract_defaults()?;
    let platform = config.platform_string();
    if let Some(requested) = options.platform.as_deref() {
        let actual = OciPlatform {
            os: config.os.clone(),
            architecture: config.architecture.clone(),
            variant: config.variant.clone(),
        };
        if !actual.matches(requested) {
            return Err(StoreError::invalid_manifest(
                Some(manifest_path),
                format!(
                    "image config platform '{platform}' does not match requested '{requested}'"
                ),
            ));
        }
    }

    // Pre-validate every layer blob path and exact compressed byte size before spawning workers.
    let mut layer_jobs: Vec<LayerWorkItem> = Vec::with_capacity(manifest.layers.len());
    for (idx, (layer_desc, diff_id)) in manifest
        .layers
        .iter()
        .zip(config.rootfs.diff_ids.iter())
        .enumerate()
    {
        let comp_hex = validate_sha256_digest(&layer_desc.digest)?;
        let blob_path = blobs_sha256_dir.join(comp_hex);
        let blob_meta = fs::metadata(&blob_path).map_err(|e| {
            StoreError::io(
                format!("missing OCI layer {idx} blob"),
                Some(blob_path.clone()),
                e,
            )
        })?;
        if !blob_meta.is_file() {
            return Err(StoreError::invalid_manifest(
                Some(blob_path),
                format!("OCI layer {idx} blob is not a regular file"),
            ));
        }
        if blob_meta.len() != layer_desc.size {
            return Err(StoreError::invalid_manifest(
                Some(blob_path),
                format!(
                    "OCI layer {idx} size mismatch: manifest declares {} bytes, blob on disk is {} bytes",
                    layer_desc.size,
                    blob_meta.len()
                ),
            ));
        }
        let compression =
            compression_for_layer_media_type(&layer_desc.media_type).ok_or_else(|| {
                StoreError::invalid_manifest(
                    Some(blob_path.clone()),
                    format!(
                        "layer {idx} has unsupported mediaType '{}'",
                        layer_desc.media_type
                    ),
                )
            })?;

        layer_jobs.push(LayerWorkItem {
            layer_index: idx,
            blob_path,
            compressed_digest: layer_desc.digest.clone(),
            compressed_size: layer_desc.size,
            diff_id: diff_id.clone(),
            media_type: layer_desc.media_type.clone(),
            compression,
        });
    }

    // Sync target block_size into per-layer build options.
    let mut effective_build_options = options.build_options.clone();
    effective_build_options.block_size = options.block_size;

    // Begin a crash-recoverable store transaction: workers stage layer refs under the
    // transaction's temporary `txn:...` token; only after all layers succeed do we
    // atomically promote refs to `options.owner_ref` and publish all image aliases.
    let txn = store.begin_transaction("oci")?;

    let (ingested_layers, runtime_layers, erofs_paths, deduplicated_layers) = if options.squash {
        if effective_build_options.whiteout_mode != crate::erofs::WhiteoutMode::OverlayFs {
            return Err(StoreError::invalid_manifest(
                None,
                "squashed OCI ingestion requires WhiteoutMode::OverlayFs",
            ));
        }
        let mut diff_hasher = Sha256::new();
        diff_hasher.update(b"hack-erofs-squash-v3\0whiteout=overlayfs\0");
        let mut comp_hasher = Sha256::new();
        comp_hasher.update(b"hack-erofs-squash-comp-v3\0whiteout=overlayfs\0");
        for job in &layer_jobs {
            diff_hasher.update(job.diff_id.as_bytes());
            diff_hasher.update(b"\0");
            comp_hasher.update(job.compressed_digest.as_bytes());
            comp_hasher.update(b"\0");
        }
        let squashed_diff_id = format_sha256_digest(&diff_hasher.finalize());
        let squashed_comp_digest = format_sha256_digest(&comp_hasher.finalize());
        let sources: Vec<SquashedLayerSource<'_>> = layer_jobs
            .iter()
            .map(|job| SquashedLayerSource {
                blob_path: &job.blob_path,
                expected_compressed_digest: &job.compressed_digest,
                expected_compressed_bytes: job.compressed_size,
                expected_diff_id: &job.diff_id,
                compression: job.compression,
            })
            .collect();
        let res = txn.ingest_squashed_layers(
            &squashed_diff_id,
            &squashed_comp_digest,
            &sources,
            &effective_build_options,
        )?;
        let dedup = usize::from(res.deduplicated);
        let erofs_paths = vec![res.blob_path.clone()];
        let runtime_layers = vec![ErofsLayerInput {
            diff_id: res.record.diff_id.clone(),
            compressed_digest: squashed_comp_digest.clone(),
            erofs_path: res.blob_path.clone(),
            erofs_sha256: res.record.erofs_sha256.clone(),
            erofs_bytes: res.record.erofs_bytes,
        }];
        let ingested_layers = vec![IngestedOciLayer {
            layer_index: 0,
            diff_id: res.record.diff_id,
            compressed_digest: squashed_comp_digest,
            media_type: OCI_LAYER_TAR_MEDIA_TYPE.to_owned(),
            erofs_path: res.blob_path,
            erofs_sha256: res.record.erofs_sha256,
            erofs_bytes: res.record.erofs_bytes,
            unpacked_bytes: res.record.unpacked_bytes,
            entry_count: res.record.entry_count,
            deduplicated: res.deduplicated,
        }];
        (ingested_layers, runtime_layers, erofs_paths, dedup)
    } else {
        let layer_count = layer_jobs.len();
        let worker_count = options
            .max_concurrency
            .clamp(1, MAX_LAYER_CONCURRENCY)
            .min(layer_count);

        let next_idx = AtomicUsize::new(0);
        let cancelled = AtomicBool::new(false);
        let results: Mutex<Vec<Option<IngestLayerResult>>> = Mutex::new(vec![None; layer_count]);
        let first_error: Mutex<Option<(usize, StoreError)>> = Mutex::new(None);

        let jobs_ref = &layer_jobs;
        let txn_ref = &txn;
        let build_opts_ref = &effective_build_options;
        let results_ref = &results;
        let first_error_ref = &first_error;
        let next_idx_ref = &next_idx;
        let cancelled_ref = &cancelled;

        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(move || {
                    loop {
                        if cancelled_ref.load(Ordering::Acquire) {
                            break;
                        }
                        let idx = next_idx_ref.fetch_add(1, Ordering::Relaxed);
                        let Some(job) = jobs_ref.get(idx) else {
                            break;
                        };

                        let outcome = ingest_single_layer_job(txn_ref, job, build_opts_ref);
                        match outcome {
                            Ok(res) => match results_ref.lock() {
                                Ok(mut guard) => {
                                    if let Some(slot) = guard.get_mut(idx) {
                                        *slot = Some(res);
                                    }
                                }
                                Err(_) => {
                                    cancelled_ref.store(true, Ordering::Release);
                                    break;
                                }
                            },
                            Err(err) => {
                                cancelled_ref.store(true, Ordering::Release);
                                if let Ok(mut err_guard) = first_error_ref.lock() {
                                    let replace = match err_guard.as_ref() {
                                        None => true,
                                        Some((prev_idx, _)) => idx < *prev_idx,
                                    };
                                    if replace {
                                        *err_guard = Some((idx, err));
                                    }
                                }
                                break;
                            }
                        }
                    }
                });
            }
        });

        if let Some((_, err)) = first_error
            .into_inner()
            .map_err(|_| StoreError::LockPoisoned)?
        {
            // Dropping `txn` here rolls back only `txn.owner_ref()` without releasing
            // any pre-existing refs held by `options.owner_ref`.
            return Err(err);
        }

        let ordered_results = results.into_inner().map_err(|_| StoreError::LockPoisoned)?;
        let mut ingested_layers = Vec::with_capacity(layer_count);
        let mut runtime_layers = Vec::with_capacity(layer_count);
        let mut erofs_paths = Vec::with_capacity(layer_count);
        let mut deduplicated_layers = 0usize;

        for (job, maybe_res) in layer_jobs.into_iter().zip(ordered_results) {
            let Some(res) = maybe_res else {
                return Err(StoreError::invalid_manifest(
                    Some(job.blob_path),
                    format!(
                        "parallel worker did not produce a result for layer {}",
                        job.layer_index
                    ),
                ));
            };
            if res.deduplicated {
                deduplicated_layers += 1;
            }
            erofs_paths.push(res.blob_path.clone());
            runtime_layers.push(ErofsLayerInput {
                diff_id: res.record.diff_id.clone(),
                compressed_digest: job.compressed_digest.clone(),
                erofs_path: res.blob_path.clone(),
                erofs_sha256: res.record.erofs_sha256.clone(),
                erofs_bytes: res.record.erofs_bytes,
            });
            ingested_layers.push(IngestedOciLayer {
                layer_index: job.layer_index,
                diff_id: res.record.diff_id,
                compressed_digest: job.compressed_digest,
                media_type: job.media_type,
                erofs_path: res.blob_path,
                erofs_sha256: res.record.erofs_sha256,
                erofs_bytes: res.record.erofs_bytes,
                unpacked_bytes: res.record.unpacked_bytes,
                entry_count: res.record.entry_count,
                deduplicated: res.deduplicated,
            });
        }
        (
            ingested_layers,
            runtime_layers,
            erofs_paths,
            deduplicated_layers,
        )
    };

    let image_digest = ImageDigest::parse(manifest_desc.digest.clone())
        .map_err(|e| StoreError::invalid_manifest(Some(manifest_path.clone()), e.to_string()))?;
    let image_ref = options
        .image_ref
        .or_else(|| {
            manifest_desc
                .annotations
                .get(OCI_REF_NAME_ANNOTATION)
                .cloned()
        })
        .or_else(|| manifest.annotations.get(OCI_REF_NAME_ANNOTATION).cloned())
        .unwrap_or_else(|| manifest_desc.digest.clone());
    let snapshot_key = compute_snapshot_key(&platform, &runtime_layers);

    let layer_diff_ids: Vec<String> = ingested_layers.iter().map(|l| l.diff_id.clone()).collect();
    let layer_keys: Vec<(String, ErofsBlockSize)> = layer_diff_ids
        .iter()
        .map(|diff_id| (diff_id.clone(), options.block_size))
        .collect();

    let mut image_records = Vec::with_capacity(2);
    if validate_owner_ref(&image_ref).is_ok() {
        image_records.push(OciImageRecord {
            image_ref: image_ref.clone(),
            block_size: options.block_size,
            layer_diff_ids: layer_diff_ids.clone(),
            manifest_digest: Some(manifest_desc.digest.clone()),
            config_digest: Some(manifest.config.digest.clone()),
            platform: Some(platform.clone()),
            defaults: Some(defaults.clone()),
            created_unix_s: 0,
        });
    }
    if options.owner_ref != image_ref {
        image_records.push(OciImageRecord {
            image_ref: options.owner_ref.clone(),
            block_size: options.block_size,
            layer_diff_ids,
            manifest_digest: Some(manifest_desc.digest.clone()),
            config_digest: Some(manifest.config.digest.clone()),
            platform: Some(platform.clone()),
            defaults: Some(defaults.clone()),
            created_unix_s: 0,
        });
    }

    // Atomically promote all staged layers to `options.owner_ref`, strip the temporary
    // `txn:...` token, and publish all image alias records in one locked `index.json` commit.
    txn.commit(&options.owner_ref, &layer_keys, image_records)?;

    let prepared = PreparedImage {
        image_digest: image_digest.clone(),
        image_ref: image_ref.clone(),
        runtime_kind: RuntimeKind::ContainerdErofs,
        snapshot_key,
        erofs_layers: erofs_paths,
    };

    let image_layer_spec = ImageLayerSpec {
        image_ref,
        image_digest,
        platform: platform.clone(),
        layers: runtime_layers,
    };

    Ok(IngestedOciImage {
        prepared,
        image_layer_spec,
        defaults,
        platform,
        manifest_digest: manifest_desc.digest,
        config_digest: manifest.config.digest,
        block_size: options.block_size,
        layers: ingested_layers,
        deduplicated_layers,
    })
}

struct LayerWorkItem {
    layer_index: usize,
    blob_path: PathBuf,
    compressed_digest: String,
    compressed_size: u64,
    diff_id: String,
    media_type: String,
    compression: LayerCompression,
}

fn ingest_single_layer_job(
    txn: &StoreTransaction<'_>,
    job: &LayerWorkItem,
    build_options: &ErofsBuildOptions,
) -> Result<IngestLayerResult, StoreError> {
    let request = IngestLayerRequest {
        expected_diff_id: Some(job.diff_id.clone()),
        expected_compressed_digest: Some(job.compressed_digest.clone()),
        expected_compressed_bytes: Some(job.compressed_size),
        compression: job.compression,
        owner_ref: String::new(),
        build_options: build_options.clone(),
    };

    for attempt in 0..2 {
        let file = File::open(&job.blob_path).map_err(|e| {
            StoreError::io(
                format!("failed to open OCI layer {} blob", job.layer_index),
                Some(job.blob_path.clone()),
                e,
            )
        })?;
        match txn.ingest_layer_stream(file, &request) {
            Ok(res) => return Ok(res),
            Err(StoreError::LayerNotFound { .. }) if attempt == 0 => {
                // Concurrent GC evicted a warm candidate right after compressed-stream
                // verification; reopen and rebuild once.
                continue;
            }
            Err(err) => return Err(err),
        }
    }
    Err(StoreError::LayerNotFound {
        diff_id: job.diff_id.clone(),
    })
}

fn resolve_manifest_descriptor(
    blobs_sha256_dir: &Path,
    index: &OciImageIndex,
    requested_digest: Option<&str>,
    requested_platform: Option<&str>,
    depth: usize,
) -> Result<(OciDescriptor, Vec<u8>, PathBuf), StoreError> {
    if depth > MAX_INDEX_DEPTH {
        return Err(StoreError::invalid_manifest(
            None,
            format!("OCI image index nesting exceeded max depth {MAX_INDEX_DEPTH}"),
        ));
    }

    let selected = select_descriptor(&index.manifests, requested_digest, requested_platform)?;
    let (blob_bytes, blob_path) = read_and_verify_json_blob(
        blobs_sha256_dir,
        &selected.digest,
        selected.size,
        "manifest_digest",
    )?;

    if is_supported_index_media_type(&selected.media_type) {
        let nested = parse_oci_image_index_with_path(&blob_bytes, Some(blob_path))?;
        return resolve_manifest_descriptor(
            blobs_sha256_dir,
            &nested,
            None,
            requested_platform,
            depth + 1,
        );
    }

    if !selected.media_type.is_empty() && !is_supported_manifest_media_type(&selected.media_type) {
        return Err(StoreError::invalid_manifest(
            Some(blob_path),
            format!(
                "selected descriptor has unsupported mediaType '{}'",
                selected.media_type
            ),
        ));
    }

    Ok((selected.clone(), blob_bytes, blob_path))
}

fn select_descriptor<'a>(
    manifests: &'a [OciDescriptor],
    requested_digest: Option<&str>,
    requested_platform: Option<&str>,
) -> Result<&'a OciDescriptor, StoreError> {
    if let Some(digest) = requested_digest {
        return manifests
            .iter()
            .find(|desc| desc.digest == digest)
            .ok_or_else(|| {
                StoreError::invalid_manifest(
                    None,
                    format!("manifest digest '{digest}' not found in OCI index"),
                )
            });
    }

    if let Some(platform) = requested_platform {
        if let Some(matched) = manifests
            .iter()
            .find(|desc| desc.platform.as_ref().is_some_and(|p| p.matches(platform)))
        {
            return Ok(matched);
        }
        if let [single] = manifests
            && single.platform.is_none()
            && is_supported_manifest_media_type(&single.media_type)
        {
            return Ok(single);
        }
        // If an index entry wraps another index without top-level platform metadata, descend into it.
        if let Some(nested_index) = manifests
            .iter()
            .find(|desc| is_supported_index_media_type(&desc.media_type))
        {
            return Ok(nested_index);
        }
        return Err(StoreError::invalid_manifest(
            None,
            format!("no OCI manifest matching platform '{platform}' found in index"),
        ));
    }

    manifests
        .first()
        .ok_or_else(|| StoreError::invalid_manifest(None, "OCI index has no manifests"))
}

fn read_and_verify_json_blob(
    blobs_sha256_dir: &Path,
    expected_digest: &str,
    expected_size: u64,
    digest_kind: &'static str,
) -> Result<(Vec<u8>, PathBuf), StoreError> {
    let hex = validate_sha256_digest(expected_digest)?;
    let path = blobs_sha256_dir.join(hex);
    let bytes = read_bounded_file(&path, MAX_OCI_JSON_BYTES)?;
    if bytes.len() as u64 != expected_size {
        return Err(StoreError::invalid_manifest(
            Some(path),
            format!(
                "OCI blob size mismatch for {expected_digest}: descriptor declares {expected_size} bytes, disk has {} bytes",
                bytes.len()
            ),
        ));
    }
    let actual_digest = format_sha256_digest(&Sha256::digest(&bytes));
    if actual_digest != expected_digest {
        return Err(StoreError::DigestMismatch {
            kind: digest_kind,
            expected: expected_digest.to_owned(),
            actual: actual_digest,
        });
    }
    Ok((bytes, path))
}

fn read_bounded_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>, StoreError> {
    let meta = fs::metadata(path).map_err(|e| {
        StoreError::io(
            "failed to stat OCI metadata file",
            Some(path.to_path_buf()),
            e,
        )
    })?;
    if !meta.is_file() {
        return Err(StoreError::invalid_manifest(
            Some(path.to_path_buf()),
            "expected regular file",
        ));
    }
    if meta.len() > max_bytes {
        return Err(StoreError::LimitExceeded {
            limit: "max_oci_json_bytes",
            max: max_bytes,
            actual: meta.len(),
        });
    }
    let file = File::open(path).map_err(|e| {
        StoreError::io(
            "failed to open OCI metadata file",
            Some(path.to_path_buf()),
            e,
        )
    })?;
    let mut buf = Vec::with_capacity(meta.len().min(64 * 1024) as usize);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| {
            StoreError::io(
                "failed to read OCI metadata file",
                Some(path.to_path_buf()),
                e,
            )
        })?;
    if buf.len() as u64 > max_bytes {
        return Err(StoreError::LimitExceeded {
            limit: "max_oci_json_bytes",
            max: max_bytes,
            actual: buf.len() as u64,
        });
    }
    Ok(buf)
}

fn is_supported_manifest_media_type(media_type: &str) -> bool {
    matches!(
        media_type,
        OCI_IMAGE_MANIFEST_MEDIA_TYPE | DOCKER_MANIFEST_V2_MEDIA_TYPE
    )
}

fn is_supported_index_media_type(media_type: &str) -> bool {
    matches!(
        media_type,
        OCI_IMAGE_INDEX_MEDIA_TYPE | DOCKER_MANIFEST_LIST_V2_MEDIA_TYPE
    )
}

/// Map an OCI/Docker layer descriptor `mediaType` to its expected [`LayerCompression`].
pub fn compression_for_layer_media_type(media_type: &str) -> Option<LayerCompression> {
    match media_type {
        OCI_LAYER_TAR_GZIP_MEDIA_TYPE
        | DOCKER_LAYER_TAR_GZIP_MEDIA_TYPE
        | "application/vnd.oci.image.layer.nondistributable.v1.tar+gzip"
        | "application/vnd.docker.image.rootfs.foreign.diff.tar.gzip" => {
            Some(LayerCompression::Gzip)
        }
        OCI_LAYER_TAR_ZSTD_MEDIA_TYPE
        | "application/vnd.oci.image.layer.nondistributable.v1.tar+zstd" => {
            Some(LayerCompression::Zstd)
        }
        OCI_LAYER_TAR_MEDIA_TYPE | "application/vnd.oci.image.layer.nondistributable.v1.tar" => {
            Some(LayerCompression::Plain)
        }
        _ => None,
    }
}

/// Ingest an OCI Image Archive tarball (`oci-archive` layout or `docker save` / `registry_image`
/// `.tar`, `.tar.gz`, or `.tar.zst`) directly into `store`.
///
/// ## Supported Archive Formats
/// 1. **OCI Image Layout tarball** (`index.json` + `blobs/sha256/<hex>`, optional `oci-layout`):
///    delegated directly to [`ingest_oci_layout`] after bounded extraction.
/// 2. **Docker Save / `registry_image` tarball** (`manifest.json` + `<config_hex>.json` +
///    `layer-<N>.<tar|tar.gz|tar.zst>`): validates config SHA-256 (when named `<64hex>.json`
///    or `blobs/sha256/<64hex>`), validates `rootfs.diff_ids`, verifies every layer's exact byte
///    length and uncompressed `diff_id` during 4× parallel EROFS ingestion, and commits atomically.
///
/// ## Safety Bounds
/// - Outer archive compression (`plain`, `gzip`, `zstd`) is auto-detected and wrapped in a
///   strict decoded byte ceiling (`options.build_options.limits.effective_decoded_tar_bytes()`
///   capped at [`DEFAULT_MAX_OCI_ARCHIVE_BYTES`]).
/// - Rejects absolute paths, `..` traversal, NUL/backslash paths, symlinks, hardlinks,
///   special files, duplicate file paths, and archives exceeding [`MAX_OCI_ARCHIVE_ENTRIES`].
/// - Temporary extraction directory is always removed via RAII on both success and failure.
pub fn ingest_oci_archive_tar(
    store: &ErofsLayerStore,
    archive_path: &Path,
    options: OciIngestOptions,
) -> Result<IngestedOciImage, StoreError> {
    validate_owner_ref(&options.owner_ref)?;
    if let Some(selected_digest) = &options.manifest_digest {
        validate_sha256_digest(selected_digest)?;
    }
    if let Some(ref image_ref) = options.image_ref {
        validate_owner_ref(image_ref)?;
    }

    let meta = fs::metadata(archive_path).map_err(|e| {
        StoreError::io(
            "failed to stat OCI archive tarball",
            Some(archive_path.to_path_buf()),
            e,
        )
    })?;
    if !meta.is_file() {
        return Err(StoreError::invalid_manifest(
            Some(archive_path.to_path_buf()),
            "OCI archive path is not a regular file",
        ));
    }

    let seq = ARCHIVE_EXTRACT_SEQ.fetch_add(1, Ordering::Relaxed);
    let extract_dir = store
        .root()
        .join("tmp")
        .join(format!("oci-archive-{}-{seq}", std::process::id()));
    fs::create_dir_all(&extract_dir).map_err(|e| {
        StoreError::io(
            "failed to create temporary OCI archive extraction directory",
            Some(extract_dir.clone()),
            e,
        )
    })?;
    let _extract_guard = ExtractDirGuard(extract_dir.clone());

    let max_archive_bytes = options
        .build_options
        .limits
        .effective_decoded_tar_bytes()
        .min(DEFAULT_MAX_OCI_ARCHIVE_BYTES);
    extract_bounded_archive(archive_path, &extract_dir, max_archive_bytes)?;

    // Prefer native OCI Image Layout when both `index.json` and `blobs/sha256/` are present.
    if extract_dir.join("index.json").is_file() && extract_dir.join("blobs").join("sha256").is_dir()
    {
        return ingest_oci_layout(store, &extract_dir, options);
    }

    // Fallback: Docker Save / `runtime-core::registry_image` format (`manifest.json`).
    let docker_manifest_path = extract_dir.join("manifest.json");
    if docker_manifest_path.is_file() {
        return ingest_docker_save_dir(store, &extract_dir, &docker_manifest_path, options);
    }

    Err(StoreError::invalid_manifest(
        Some(archive_path.to_path_buf()),
        "archive is neither an OCI layout (missing index.json + blobs/sha256/) nor a Docker save archive (missing manifest.json)",
    ))
}

struct ExtractDirGuard(PathBuf);

impl Drop for ExtractDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn extract_bounded_archive(
    archive_path: &Path,
    extract_dir: &Path,
    max_archive_bytes: u64,
) -> Result<(), StoreError> {
    let file = File::open(archive_path).map_err(|e| {
        StoreError::io(
            "failed to open OCI archive tarball",
            Some(archive_path.to_path_buf()),
            e,
        )
    })?;
    let mut buffered = BufReader::with_capacity(256 * 1024, file);
    let prefix = buffered.fill_buf().map_err(|e| {
        StoreError::io(
            "failed peeking OCI archive header",
            Some(archive_path.to_path_buf()),
            e,
        )
    })?;

    if prefix.len() >= 2 && prefix[0..2] == GZIP_MAGIC {
        let gz = MultiGzDecoder::new(buffered);
        let (bounded, breached) = BoundedStreamReader::new(gz, max_archive_bytes);
        let res = extract_tar_stream(bounded, extract_dir, archive_path, max_archive_bytes);
        let actual = breached.load(Ordering::Acquire);
        if actual > 0 {
            return Err(StoreError::LimitExceeded {
                limit: "max_oci_archive_bytes",
                max: max_archive_bytes,
                actual,
            });
        }
        res
    } else if prefix.len() >= 4
        && (prefix[0..4] == ZSTD_MAGIC
            || ((prefix[0] & 0xF0) == 0x50 && prefix[1..4] == ZSTD_SKIP_MAGIC_TAIL))
    {
        let zstd = MultiZstdDecoder::new(buffered);
        let (bounded, breached) = BoundedStreamReader::new(zstd, max_archive_bytes);
        let res = extract_tar_stream(bounded, extract_dir, archive_path, max_archive_bytes);
        let actual = breached.load(Ordering::Acquire);
        if actual > 0 {
            return Err(StoreError::LimitExceeded {
                limit: "max_oci_archive_bytes",
                max: max_archive_bytes,
                actual,
            });
        }
        res
    } else {
        let (bounded, breached) = BoundedStreamReader::new(buffered, max_archive_bytes);
        let res = extract_tar_stream(bounded, extract_dir, archive_path, max_archive_bytes);
        let actual = breached.load(Ordering::Acquire);
        if actual > 0 {
            return Err(StoreError::LimitExceeded {
                limit: "max_oci_archive_bytes",
                max: max_archive_bytes,
                actual,
            });
        }
        res
    }
}

fn extract_tar_stream<R: Read>(
    reader: R,
    extract_dir: &Path,
    archive_path: &Path,
    max_archive_bytes: u64,
) -> Result<(), StoreError> {
    let mut archive = tar::Archive::new(reader);
    let entries = archive.entries().map_err(|e| {
        StoreError::invalid_manifest(
            Some(archive_path.to_path_buf()),
            format!("failed reading OCI archive tar entries: {e}"),
        )
    })?;

    let mut entry_count = 0usize;
    let mut extracted_bytes = 0u64;
    let mut seen_files: BTreeSet<String> = BTreeSet::new();
    let mut copy_buf = vec![0u8; 256 * 1024];

    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| {
            StoreError::invalid_manifest(
                Some(archive_path.to_path_buf()),
                format!("corrupt OCI archive tar entry: {e}"),
            )
        })?;

        entry_count += 1;
        if entry_count > MAX_OCI_ARCHIVE_ENTRIES {
            return Err(StoreError::LimitExceeded {
                limit: "max_oci_archive_entries",
                max: MAX_OCI_ARCHIVE_ENTRIES as u64,
                actual: entry_count as u64,
            });
        }

        let entry_type = entry.header().entry_type();
        let raw_bytes = entry.path_bytes();
        let raw_path =
            std::str::from_utf8(raw_bytes.as_ref()).map_err(|_| StoreError::UnsafeTarPath {
                raw_path: String::from_utf8_lossy(raw_bytes.as_ref()).into_owned(),
                reason: "archive entry path is not valid UTF-8".to_owned(),
            })?;

        // Ignore benign root "." directory entries produced by `tar -cf ... .`.
        if matches!(entry_type, tar::EntryType::Directory) && (raw_path == "." || raw_path == "./")
        {
            continue;
        }

        let normalized = sanitize_archive_rel_path(raw_path)?;
        let dest_path = extract_dir.join(&normalized);

        match entry_type {
            tar::EntryType::Directory => {
                fs::create_dir_all(&dest_path).map_err(|e| {
                    StoreError::io(
                        "failed creating directory from OCI archive",
                        Some(dest_path),
                        e,
                    )
                })?;
            }
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                if !seen_files.insert(normalized.clone()) {
                    return Err(StoreError::invalid_manifest(
                        Some(archive_path.to_path_buf()),
                        format!("duplicate file entry '{normalized}' in OCI archive"),
                    ));
                }
                if let Some(parent) = dest_path.parent() {
                    fs::create_dir_all(parent).map_err(|e| {
                        StoreError::io(
                            "failed creating parent directory for OCI archive entry",
                            Some(parent.to_path_buf()),
                            e,
                        )
                    })?;
                }
                let mut out = File::options()
                    .create_new(true)
                    .write(true)
                    .open(&dest_path)
                    .map_err(|e| {
                        StoreError::io(
                            "failed creating extracted OCI archive file",
                            Some(dest_path.clone()),
                            e,
                        )
                    })?;

                loop {
                    let n = entry.read(&mut copy_buf).map_err(|e| {
                        StoreError::io(
                            "failed reading OCI archive entry payload",
                            Some(archive_path.to_path_buf()),
                            e,
                        )
                    })?;
                    if n == 0 {
                        break;
                    }
                    extracted_bytes = extracted_bytes.saturating_add(n as u64);
                    if extracted_bytes > max_archive_bytes {
                        return Err(StoreError::LimitExceeded {
                            limit: "max_oci_archive_bytes",
                            max: max_archive_bytes,
                            actual: extracted_bytes,
                        });
                    }
                    out.write_all(&copy_buf[..n]).map_err(|e| {
                        StoreError::io(
                            "failed writing extracted OCI archive file",
                            Some(dest_path.clone()),
                            e,
                        )
                    })?;
                }
            }
            other => {
                return Err(StoreError::invalid_manifest(
                    Some(archive_path.to_path_buf()),
                    format!(
                        "unsupported tar entry type '{other:?}' for '{raw_path}' in OCI archive"
                    ),
                ));
            }
        }
    }

    Ok(())
}

/// Sanitize a relative path inside an OCI / Docker save archive tarball.
/// Rejects absolute paths, `..` traversal, NUL bytes, backslashes, and oversized components.
fn sanitize_archive_rel_path(raw: &str) -> Result<String, StoreError> {
    if raw.is_empty() {
        return Err(StoreError::UnsafeTarPath {
            raw_path: raw.to_owned(),
            reason: "empty path".to_owned(),
        });
    }
    if raw.contains('\0') {
        return Err(StoreError::UnsafeTarPath {
            raw_path: raw.to_owned(),
            reason: "path contains NUL byte".to_owned(),
        });
    }
    if raw.contains('\\') {
        return Err(StoreError::UnsafeTarPath {
            raw_path: raw.to_owned(),
            reason: "path contains backslash".to_owned(),
        });
    }
    if raw.starts_with('/') {
        return Err(StoreError::UnsafeTarPath {
            raw_path: raw.to_owned(),
            reason: "absolute path is not allowed".to_owned(),
        });
    }

    let mut components: Vec<&str> = Vec::new();
    for segment in raw.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(StoreError::UnsafeTarPath {
                raw_path: raw.to_owned(),
                reason: "parent directory traversal ('..') is not allowed".to_owned(),
            });
        }
        if segment.len() > 255 {
            return Err(StoreError::UnsafeTarPath {
                raw_path: raw.to_owned(),
                reason: "path component exceeds 255 bytes".to_owned(),
            });
        }
        components.push(segment);
    }

    if components.is_empty() {
        return Err(StoreError::UnsafeTarPath {
            raw_path: raw.to_owned(),
            reason: "path resolves to archive root".to_owned(),
        });
    }
    Ok(components.join("/"))
}

#[derive(Debug, Deserialize)]
struct DockerSaveManifestEntry {
    #[serde(rename = "Config")]
    config: String,
    #[serde(rename = "RepoTags", default)]
    repo_tags: Option<Vec<String>>,
    #[serde(rename = "Layers")]
    layers: Vec<String>,
}

fn extract_embedded_sha256_hex(rel_path: &str) -> Option<&str> {
    if let Some(stem) = rel_path.strip_suffix(".json")
        && is_valid_sha256_hex(stem)
    {
        return Some(stem);
    }
    if let Some(hex) = rel_path.strip_prefix("blobs/sha256/")
        && is_valid_sha256_hex(hex)
    {
        return Some(hex);
    }
    None
}

fn detect_layer_media_type(path: &Path, rel_path: &str) -> Result<&'static str, StoreError> {
    let lower = rel_path.to_ascii_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        return Ok(OCI_LAYER_TAR_GZIP_MEDIA_TYPE);
    }
    if lower.ends_with(".tar.zst") || lower.ends_with(".zst") {
        return Ok(OCI_LAYER_TAR_ZSTD_MEDIA_TYPE);
    }
    let mut file = File::open(path).map_err(|e| {
        StoreError::io(
            "failed opening extracted archive layer for magic inspection",
            Some(path.to_path_buf()),
            e,
        )
    })?;
    let mut magic = [0u8; 4];
    let n = file.read(&mut magic).map_err(|e| {
        StoreError::io(
            "failed reading extracted archive layer magic bytes",
            Some(path.to_path_buf()),
            e,
        )
    })?;
    if n >= 2 && magic[0..2] == GZIP_MAGIC {
        Ok(OCI_LAYER_TAR_GZIP_MEDIA_TYPE)
    } else if n >= 4
        && (magic[0..4] == ZSTD_MAGIC
            || ((magic[0] & 0xF0) == 0x50 && magic[1..4] == ZSTD_SKIP_MAGIC_TAIL))
    {
        Ok(OCI_LAYER_TAR_ZSTD_MEDIA_TYPE)
    } else {
        Ok(OCI_LAYER_TAR_MEDIA_TYPE)
    }
}

fn ingest_docker_save_dir(
    store: &ErofsLayerStore,
    extract_dir: &Path,
    manifest_path: &Path,
    options: OciIngestOptions,
) -> Result<IngestedOciImage, StoreError> {
    let manifest_bytes = read_bounded_file(manifest_path, MAX_OCI_JSON_BYTES)?;
    let entries: Vec<DockerSaveManifestEntry> =
        serde_json::from_slice(&manifest_bytes).map_err(|e| {
            StoreError::invalid_manifest(
                Some(manifest_path.to_path_buf()),
                format!("Docker save manifest.json parse error: {e}"),
            )
        })?;
    if entries.is_empty() {
        return Err(StoreError::invalid_manifest(
            Some(manifest_path.to_path_buf()),
            "Docker save manifest.json contains no image entries",
        ));
    }

    let selected = if entries.len() == 1 {
        &entries[0]
    } else if let Some(ref wanted) = options.image_ref {
        entries
            .iter()
            .find(|entry| {
                entry
                    .repo_tags
                    .as_ref()
                    .is_some_and(|tags| tags.iter().any(|t| t == wanted))
            })
            .ok_or_else(|| {
                StoreError::invalid_manifest(
                    Some(manifest_path.to_path_buf()),
                    format!(
                        "Docker save archive contains {} images and none matches ref '{wanted}'",
                        entries.len()
                    ),
                )
            })?
    } else {
        return Err(StoreError::invalid_manifest(
            Some(manifest_path.to_path_buf()),
            format!(
                "Docker save archive contains {} images; specify '--ref <image_ref>' to select one",
                entries.len()
            ),
        ));
    };

    let config_rel = sanitize_archive_rel_path(&selected.config)?;
    let config_path = extract_dir.join(&config_rel);
    let config_bytes = read_bounded_file(&config_path, MAX_OCI_JSON_BYTES)?;
    let config_digest = format_sha256_digest(&Sha256::digest(&config_bytes));

    // Cryptographically verify config SHA-256 whenever the archive filename embeds the hex digest.
    if let Some(expected_hex) = extract_embedded_sha256_hex(&config_rel) {
        let expected_digest = format!("sha256:{expected_hex}");
        if config_digest != expected_digest {
            return Err(StoreError::DigestMismatch {
                kind: "config_digest",
                expected: expected_digest,
                actual: config_digest,
            });
        }
    }

    let config = parse_oci_image_config_with_path(&config_bytes, Some(config_path))?;

    if selected.layers.is_empty() {
        return Err(StoreError::invalid_manifest(
            Some(manifest_path.to_path_buf()),
            "Docker save manifest entry must contain at least one layer",
        ));
    }
    let effective_max_layers = options.max_layers.clamp(1, MAX_OCI_LAYERS_HARD_CAP);
    if selected.layers.len() > effective_max_layers {
        return Err(StoreError::LimitExceeded {
            limit: "max_oci_layers",
            max: effective_max_layers as u64,
            actual: selected.layers.len() as u64,
        });
    }
    if config.rootfs.diff_ids.len() != selected.layers.len() {
        return Err(StoreError::invalid_manifest(
            Some(manifest_path.to_path_buf()),
            format!(
                "layer count mismatch: manifest.json declares {} layers, config rootfs.diff_ids declares {}",
                selected.layers.len(),
                config.rootfs.diff_ids.len()
            ),
        ));
    }

    let defaults = config.extract_defaults()?;
    let platform = config.platform_string();
    if let Some(requested) = options.platform.as_deref() {
        let actual = OciPlatform {
            os: config.os.clone(),
            architecture: config.architecture.clone(),
            variant: config.variant.clone(),
        };
        if !actual.matches(requested) {
            return Err(StoreError::invalid_manifest(
                Some(manifest_path.to_path_buf()),
                format!(
                    "image config platform '{platform}' does not match requested '{requested}'"
                ),
            ));
        }
    }

    struct ArchiveLayerJob {
        layer_index: usize,
        blob_path: PathBuf,
        verified_compressed_digest: String,
        compressed_size: u64,
        diff_id: String,
        media_type: String,
    }

    let mut layer_jobs: Vec<ArchiveLayerJob> = Vec::with_capacity(selected.layers.len());
    let mut synthetic_descriptors = Vec::with_capacity(selected.layers.len());
    let mut hash_buf = vec![0u8; 256 * 1024];
    for (idx, (layer_rel_raw, diff_id)) in selected
        .layers
        .iter()
        .zip(config.rootfs.diff_ids.iter())
        .enumerate()
    {
        let layer_rel = sanitize_archive_rel_path(layer_rel_raw)?;
        let blob_path = extract_dir.join(&layer_rel);
        let blob_meta = fs::metadata(&blob_path).map_err(|e| {
            StoreError::io(
                format!("missing Docker save layer {idx} file"),
                Some(blob_path.clone()),
                e,
            )
        })?;
        if !blob_meta.is_file() {
            return Err(StoreError::invalid_manifest(
                Some(blob_path),
                format!("Docker save layer {idx} path is not a regular file"),
            ));
        }
        let compressed_size = blob_meta.len();
        let expected_compressed_digest = layer_rel
            .strip_prefix("blobs/sha256/")
            .filter(|hex| is_valid_sha256_hex(hex))
            .map(|hex| format!("sha256:{hex}"));
        let mut file = File::open(&blob_path).map_err(|e| {
            StoreError::io(
                format!("failed to open archive layer {idx} blob"),
                Some(blob_path.clone()),
                e,
            )
        })?;
        let mut hasher = Sha256::new();
        let mut total_read = 0u64;
        loop {
            let n = file.read(&mut hash_buf).map_err(|e| {
                StoreError::io(
                    format!("failed hashing archive layer {idx} blob"),
                    Some(blob_path.clone()),
                    e,
                )
            })?;
            if n == 0 {
                break;
            }
            total_read = total_read.saturating_add(n as u64);
            if total_read > compressed_size {
                return Err(StoreError::invalid_manifest(
                    Some(blob_path.clone()),
                    format!(
                        "archive layer {idx} grew while hashing (expected {compressed_size} bytes)"
                    ),
                ));
            }
            hasher.update(&hash_buf[..n]);
        }
        if total_read != compressed_size {
            return Err(StoreError::invalid_manifest(
                Some(blob_path.clone()),
                format!(
                    "archive layer {idx} size changed while hashing (expected {compressed_size}, read {total_read})"
                ),
            ));
        }
        let verified_compressed_digest = format_sha256_digest(&hasher.finalize());
        if let Some(ref expected) = expected_compressed_digest
            && expected != &verified_compressed_digest
        {
            return Err(StoreError::DigestMismatch {
                kind: "compressed_digest",
                expected: expected.clone(),
                actual: verified_compressed_digest,
            });
        }
        let media_type = detect_layer_media_type(&blob_path, &layer_rel)?;

        synthetic_descriptors.push(OciDescriptor {
            media_type: media_type.to_owned(),
            digest: verified_compressed_digest.clone(),
            size: compressed_size,
            platform: None,
            annotations: BTreeMap::new(),
        });
        layer_jobs.push(ArchiveLayerJob {
            layer_index: idx,
            blob_path,
            verified_compressed_digest,
            compressed_size,
            diff_id: diff_id.clone(),
            media_type: media_type.to_owned(),
        });
    }

    // Compute and verify the deterministic canonical OCI Image Manifest digest from the incoming
    // archive's verified config + layer descriptors BEFORE staging any layers so normal and
    // squashed modes always produce identical manifest identity regardless of cache history.
    let synthetic_manifest = OciImageManifest {
        schema_version: 2,
        media_type: Some(OCI_IMAGE_MANIFEST_MEDIA_TYPE.to_owned()),
        config: OciDescriptor {
            media_type: OCI_IMAGE_CONFIG_MEDIA_TYPE.to_owned(),
            digest: config_digest.clone(),
            size: config_bytes.len() as u64,
            platform: None,
            annotations: BTreeMap::new(),
        },
        layers: synthetic_descriptors,
        annotations: BTreeMap::new(),
    };
    let synthetic_bytes = serde_json::to_vec(&synthetic_manifest).map_err(|e| {
        StoreError::invalid_manifest(
            Some(manifest_path.to_path_buf()),
            format!("failed encoding canonical manifest digest: {e}"),
        )
    })?;
    let manifest_digest = format_sha256_digest(&Sha256::digest(&synthetic_bytes));
    options.verify_export(&config_digest, &manifest_digest)?;
    if let Some(ref requested_digest) = options.manifest_digest
        && requested_digest != &manifest_digest
    {
        return Err(StoreError::DigestMismatch {
            kind: "manifest_digest",
            expected: requested_digest.clone(),
            actual: manifest_digest,
        });
    }

    let mut effective_build_options = options.build_options.clone();
    effective_build_options.block_size = options.block_size;

    let txn = store.begin_transaction("oci-archive")?;

    let (ingested_layers, runtime_layers, erofs_paths, deduplicated_layers) = if options.squash {
        if effective_build_options.whiteout_mode != crate::erofs::WhiteoutMode::OverlayFs {
            return Err(StoreError::invalid_manifest(
                None,
                "squashed OCI ingestion requires WhiteoutMode::OverlayFs",
            ));
        }
        let mut diff_hasher = Sha256::new();
        diff_hasher.update(b"hack-erofs-squash-v3\0whiteout=overlayfs\0");
        let mut comp_hasher = Sha256::new();
        comp_hasher.update(b"hack-erofs-squash-comp-v3\0whiteout=overlayfs\0");
        for job in &layer_jobs {
            diff_hasher.update(job.diff_id.as_bytes());
            diff_hasher.update(b"\0");
            comp_hasher.update(job.verified_compressed_digest.as_bytes());
            comp_hasher.update(b"\0");
        }

        let squashed_diff_id = format_sha256_digest(&diff_hasher.finalize());
        let squashed_comp_digest = format_sha256_digest(&comp_hasher.finalize());
        let sources: Vec<SquashedLayerSource<'_>> = layer_jobs
            .iter()
            .map(|job| SquashedLayerSource {
                blob_path: &job.blob_path,
                expected_compressed_digest: job.verified_compressed_digest.as_str(),
                expected_compressed_bytes: job.compressed_size,
                expected_diff_id: &job.diff_id,
                compression: LayerCompression::Auto,
            })
            .collect();
        let res = txn.ingest_squashed_layers(
            &squashed_diff_id,
            &squashed_comp_digest,
            &sources,
            &effective_build_options,
        )?;
        let dedup = usize::from(res.deduplicated);
        let erofs_paths = vec![res.blob_path.clone()];
        let runtime_layers = vec![ErofsLayerInput {
            diff_id: res.record.diff_id.clone(),
            compressed_digest: squashed_comp_digest.clone(),
            erofs_path: res.blob_path.clone(),
            erofs_sha256: res.record.erofs_sha256.clone(),
            erofs_bytes: res.record.erofs_bytes,
        }];
        let ingested_layers = vec![IngestedOciLayer {
            layer_index: 0,
            diff_id: res.record.diff_id,
            compressed_digest: squashed_comp_digest,
            media_type: OCI_LAYER_TAR_MEDIA_TYPE.to_owned(),
            erofs_path: res.blob_path,
            erofs_sha256: res.record.erofs_sha256,
            erofs_bytes: res.record.erofs_bytes,
            unpacked_bytes: res.record.unpacked_bytes,
            entry_count: res.record.entry_count,
            deduplicated: res.deduplicated,
        }];
        (ingested_layers, runtime_layers, erofs_paths, dedup)
    } else {
        let layer_count = layer_jobs.len();
        let worker_count = options
            .max_concurrency
            .clamp(1, MAX_LAYER_CONCURRENCY)
            .min(layer_count);

        let next_idx = AtomicUsize::new(0);
        let cancelled = AtomicBool::new(false);
        let results: Mutex<Vec<Option<IngestLayerResult>>> = Mutex::new(vec![None; layer_count]);
        let first_error: Mutex<Option<(usize, StoreError)>> = Mutex::new(None);

        let jobs_ref = &layer_jobs;
        let txn_ref = &txn;
        let build_opts_ref = &effective_build_options;
        let results_ref = &results;
        let first_error_ref = &first_error;
        let next_idx_ref = &next_idx;
        let cancelled_ref = &cancelled;

        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(move || {
                    loop {
                        if cancelled_ref.load(Ordering::Acquire) {
                            break;
                        }
                        let idx = next_idx_ref.fetch_add(1, Ordering::Relaxed);
                        let Some(job) = jobs_ref.get(idx) else {
                            break;
                        };

                        let request = IngestLayerRequest {
                            expected_diff_id: Some(job.diff_id.clone()),
                            expected_compressed_digest: Some(
                                job.verified_compressed_digest.clone(),
                            ),
                            expected_compressed_bytes: Some(job.compressed_size),
                            compression: LayerCompression::Auto,
                            owner_ref: String::new(),
                            build_options: build_opts_ref.clone(),
                        };

                        let outcome = (|| -> Result<IngestLayerResult, StoreError> {
                            for attempt in 0..2 {
                                let file = File::open(&job.blob_path).map_err(|e| {
                                    StoreError::io(
                                        format!(
                                            "failed to open archive layer {} blob",
                                            job.layer_index
                                        ),
                                        Some(job.blob_path.clone()),
                                        e,
                                    )
                                })?;
                                match txn_ref.ingest_layer_stream(file, &request) {
                                    Ok(res) => return Ok(res),
                                    Err(StoreError::LayerNotFound { .. }) if attempt == 0 => {
                                        continue;
                                    }
                                    Err(err) => return Err(err),
                                }
                            }
                            Err(StoreError::LayerNotFound {
                                diff_id: job.diff_id.clone(),
                            })
                        })();

                        match outcome {
                            Ok(res) => match results_ref.lock() {
                                Ok(mut guard) => {
                                    if let Some(slot) = guard.get_mut(idx) {
                                        *slot = Some(res);
                                    }
                                }
                                Err(_) => {
                                    cancelled_ref.store(true, Ordering::Release);
                                    break;
                                }
                            },
                            Err(err) => {
                                cancelled_ref.store(true, Ordering::Release);
                                if let Ok(mut err_guard) = first_error_ref.lock() {
                                    let replace = match err_guard.as_ref() {
                                        None => true,
                                        Some((prev_idx, _)) => idx < *prev_idx,
                                    };
                                    if replace {
                                        *err_guard = Some((idx, err));
                                    }
                                }
                                break;
                            }
                        }
                    }
                });
            }
        });

        if let Some((_, err)) = first_error
            .into_inner()
            .map_err(|_| StoreError::LockPoisoned)?
        {
            return Err(err);
        }

        let ordered_results = results.into_inner().map_err(|_| StoreError::LockPoisoned)?;
        let mut ingested_layers = Vec::with_capacity(layer_count);
        let mut runtime_layers = Vec::with_capacity(layer_count);
        let mut erofs_paths = Vec::with_capacity(layer_count);
        let mut deduplicated_layers = 0usize;

        for (job, maybe_res) in layer_jobs.into_iter().zip(ordered_results) {
            let Some(res) = maybe_res else {
                return Err(StoreError::invalid_manifest(
                    Some(job.blob_path),
                    format!(
                        "parallel worker did not produce a result for archive layer {}",
                        job.layer_index
                    ),
                ));
            };
            if res.deduplicated {
                deduplicated_layers += 1;
            }
            let compressed_digest = job.verified_compressed_digest;
            erofs_paths.push(res.blob_path.clone());
            runtime_layers.push(ErofsLayerInput {
                diff_id: res.record.diff_id.clone(),
                compressed_digest: compressed_digest.clone(),
                erofs_path: res.blob_path.clone(),
                erofs_sha256: res.record.erofs_sha256.clone(),
                erofs_bytes: res.record.erofs_bytes,
            });
            ingested_layers.push(IngestedOciLayer {
                layer_index: job.layer_index,
                diff_id: res.record.diff_id,
                compressed_digest,
                media_type: job.media_type,
                erofs_path: res.blob_path,
                erofs_sha256: res.record.erofs_sha256,
                erofs_bytes: res.record.erofs_bytes,
                unpacked_bytes: res.record.unpacked_bytes,
                entry_count: res.record.entry_count,
                deduplicated: res.deduplicated,
            });
        }
        (
            ingested_layers,
            runtime_layers,
            erofs_paths,
            deduplicated_layers,
        )
    };

    let image_digest = ImageDigest::parse(manifest_digest.clone()).map_err(|e| {
        StoreError::invalid_manifest(Some(manifest_path.to_path_buf()), e.to_string())
    })?;
    let image_ref = options
        .image_ref
        .or_else(|| {
            selected
                .repo_tags
                .as_ref()
                .and_then(|tags| tags.iter().find(|t| !t.is_empty()).cloned())
        })
        .unwrap_or_else(|| manifest_digest.clone());
    let snapshot_key = compute_snapshot_key(&platform, &runtime_layers);

    let layer_diff_ids: Vec<String> = ingested_layers.iter().map(|l| l.diff_id.clone()).collect();
    let layer_keys: Vec<(String, ErofsBlockSize)> = layer_diff_ids
        .iter()
        .map(|diff_id| (diff_id.clone(), options.block_size))
        .collect();

    let mut image_records = Vec::with_capacity(2);
    if validate_owner_ref(&image_ref).is_ok() {
        image_records.push(OciImageRecord {
            image_ref: image_ref.clone(),
            block_size: options.block_size,
            layer_diff_ids: layer_diff_ids.clone(),
            manifest_digest: Some(manifest_digest.clone()),
            config_digest: Some(config_digest.clone()),
            platform: Some(platform.clone()),
            defaults: Some(defaults.clone()),
            created_unix_s: 0,
        });
    }
    if options.owner_ref != image_ref {
        image_records.push(OciImageRecord {
            image_ref: options.owner_ref.clone(),
            block_size: options.block_size,
            layer_diff_ids,
            manifest_digest: Some(manifest_digest.clone()),
            config_digest: Some(config_digest.clone()),
            platform: Some(platform.clone()),
            defaults: Some(defaults.clone()),
            created_unix_s: 0,
        });
    }

    txn.commit(&options.owner_ref, &layer_keys, image_records)?;

    let prepared = PreparedImage {
        image_digest: image_digest.clone(),
        image_ref: image_ref.clone(),
        runtime_kind: RuntimeKind::ContainerdErofs,
        snapshot_key,
        erofs_layers: erofs_paths,
    };

    let image_layer_spec = ImageLayerSpec {
        image_ref,
        image_digest,
        platform: platform.clone(),
        layers: runtime_layers,
    };

    Ok(IngestedOciImage {
        prepared,
        image_layer_spec,
        defaults,
        platform,
        manifest_digest,
        config_digest,
        block_size: options.block_size,
        layers: ingested_layers,
        deduplicated_layers,
    })
}

#[cfg(test)]
mod squash_tests {
    use super::*;
    use crate::erofs::{read_erofs_file, verify_erofs_image};
    use crate::vmm_plan::VmmStackPlan;
    use flate2::{Compression, write::GzEncoder};

    fn make_tar_gz(entries: &[(&str, &[u8])]) -> (Vec<u8>, String, String) {
        let mut tar_bytes = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_bytes);
            for &(path, data) in entries {
                let mut hdr = tar::Header::new_gnu();
                hdr.set_size(data.len() as u64);
                hdr.set_mode(0o644);
                hdr.set_uid(0);
                hdr.set_gid(0);
                hdr.set_mtime(0);
                hdr.set_cksum();
                builder.append_data(&mut hdr, path, data).unwrap();
            }
            builder.finish().unwrap();
        }
        let diff_id = format_sha256_digest(&Sha256::digest(&tar_bytes));
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(&tar_bytes).unwrap();
        let comp = gz.finish().unwrap();
        let comp_digest = format_sha256_digest(&Sha256::digest(&comp));
        (comp, comp_digest, diff_id)
    }

    fn write_oci_layout(dir: &Path, layers: &[(Vec<u8>, String, String)]) {
        let blobs = dir.join("blobs/sha256");
        fs::create_dir_all(&blobs).unwrap();
        fs::write(dir.join("oci-layout"), r#"{"imageLayoutVersion":"1.0.0"}"#).unwrap();

        let mut layer_descs = Vec::new();
        let mut diff_ids = Vec::new();
        for (bytes, comp_digest, diff_id) in layers {
            let hex = comp_digest.strip_prefix("sha256:").unwrap();
            fs::write(blobs.join(hex), bytes).unwrap();
            layer_descs.push(serde_json::json!({
                "mediaType": OCI_LAYER_TAR_GZIP_MEDIA_TYPE,
                "digest": comp_digest,
                "size": bytes.len(),
            }));
            diff_ids.push(diff_id.clone());
        }

        let config = serde_json::json!({
            "architecture": "arm64",
            "os": "linux",
            "rootfs": { "type": "layers", "diff_ids": diff_ids },
            "config": { "Cmd": ["/bin/sh"] }
        });
        let config_bytes = serde_json::to_vec(&config).unwrap();
        let config_digest = format_sha256_digest(&Sha256::digest(&config_bytes));
        fs::write(
            blobs.join(config_digest.strip_prefix("sha256:").unwrap()),
            &config_bytes,
        )
        .unwrap();

        let manifest = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
            "config": {
                "mediaType": OCI_IMAGE_CONFIG_MEDIA_TYPE,
                "digest": config_digest,
                "size": config_bytes.len(),
            },
            "layers": layer_descs,
        });
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        let manifest_digest = format_sha256_digest(&Sha256::digest(&manifest_bytes));
        fs::write(
            blobs.join(manifest_digest.strip_prefix("sha256:").unwrap()),
            &manifest_bytes,
        )
        .unwrap();

        let index = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": OCI_IMAGE_INDEX_MEDIA_TYPE,
            "manifests": [{
                "mediaType": OCI_IMAGE_MANIFEST_MEDIA_TYPE,
                "digest": manifest_digest,
                "size": manifest_bytes.len(),
                "platform": { "os": "linux", "architecture": "arm64" },
                "annotations": { "org.opencontainers.image.ref.name": "test/squash:v1" }
            }]
        });
        fs::write(dir.join("index.json"), serde_json::to_vec(&index).unwrap()).unwrap();
    }

    #[test]
    fn squash_applies_overrides_whiteouts_opaque_dirs_and_compacts_dead_blocks() {
        let root =
            std::env::temp_dir().join(format!("hack-img-squash-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let layout_dir = root.join("oci");
        let store_dir = root.join("store");

        let large_deleted = vec![b'X'; 256 * 1024];
        let layer0 = make_tar_gz(&[
            ("etc/keep.txt", b"keep-v0"),
            ("etc/override.txt", b"old-v0"),
            ("etc/remove.txt", b"gone-v0"),
            ("var/big-deleted.bin", &large_deleted),
            ("opt/dir/old1.txt", b"old-1"),
            ("opt/dir/sub/old2.txt", b"old-2"),
        ]);
        let layer0_comp_hex = layer0.1.strip_prefix("sha256:").unwrap().to_owned();
        // Layer 1 tests: file override, .wh.<file> deletion, and .wh..wh..opq appearing AFTER
        // a current-layer child under a nested subdirectory.
        let layer1 = make_tar_gz(&[
            ("etc/override.txt", b"new-v1"),
            ("etc/.wh.remove.txt", b""),
            ("var/.wh.big-deleted.bin", b""),
            ("opt/dir/sub/new2.txt", b"new-2"),
            ("opt/dir/.wh..wh..opq", b""),
            ("opt/dir/new1.txt", b"new-1"),
        ]);
        write_oci_layout(&layout_dir, &[layer0, layer1]);

        let store = ErofsLayerStore::open(&store_dir).unwrap();
        let mut opts = OciIngestOptions::with_block_size("test/squash:v1", ErofsBlockSize::Kib4);
        opts.platform = Some("linux/arm64".to_owned());
        opts.squash = true;

        let ingested = ingest_oci_layout(&store, &layout_dir, opts.clone()).unwrap();
        assert_eq!(ingested.layers.len(), 1);
        assert_eq!(ingested.prepared.erofs_layers.len(), 1);
        assert_eq!(ingested.deduplicated_layers, 0);

        let blob = &ingested.layers[0].erofs_path;
        let summary = verify_erofs_image(blob).unwrap();
        assert_eq!(
            summary.whiteouts, 0,
            "squashed EROFS must contain zero whiteout devices"
        );
        assert_eq!(
            summary.opaque_dirs, 0,
            "squashed EROFS must contain zero opaque xattrs"
        );
        // Dead 256 KiB file must be compacted out of the finalized image (~48 KiB live metadata+files).
        assert!(
            summary.image_bytes <= 64 * 1024,
            "expected dead 256 KiB block compaction, got {} bytes",
            summary.image_bytes
        );

        assert_eq!(read_erofs_file(blob, "etc/keep.txt").unwrap(), b"keep-v0");
        assert_eq!(
            read_erofs_file(blob, "etc/override.txt").unwrap(),
            b"new-v1"
        );
        assert!(read_erofs_file(blob, "etc/remove.txt").is_err());
        assert!(read_erofs_file(blob, "var/big-deleted.bin").is_err());
        assert!(read_erofs_file(blob, "opt/dir/old1.txt").is_err());
        assert!(read_erofs_file(blob, "opt/dir/sub/old2.txt").is_err());
        assert_eq!(read_erofs_file(blob, "opt/dir/new1.txt").unwrap(), b"new-1");
        assert_eq!(
            read_erofs_file(blob, "opt/dir/sub/new2.txt").unwrap(),
            b"new-2"
        );

        // Second ingest deduplicates cleanly after verifying all input compressed blobs.
        let second = ingest_oci_layout(&store, &layout_dir, opts.clone()).unwrap();
        assert_eq!(second.layers.len(), 1);
        assert_eq!(second.deduplicated_layers, 1);
        assert_eq!(
            second.layers[0].erofs_sha256,
            ingested.layers[0].erofs_sha256
        );

        // Tampering a compressed input blob must fail closed even when the squashed blob is cached.
        let blob_file = layout_dir.join("blobs/sha256").join(&layer0_comp_hex);
        let mut tampered = fs::read(&blob_file).unwrap();
        tampered[0] ^= 0xff;
        fs::write(&blob_file, &tampered).unwrap();
        let err = ingest_oci_layout(&store, &layout_dir, opts).unwrap_err();
        assert!(
            matches!(err, StoreError::DigestMismatch { .. }),
            "expected DigestMismatch on tampered cached squashed input, got {err:?}"
        );

        // VmmStackPlan produces exactly 1 disk for the squashed image.
        let stack_plan = VmmStackPlan::from_store_refs(
            &store,
            vec!["test/squash:v1".to_owned()],
            ErofsBlockSize::Kib4,
            0,
            true,
        )
        .unwrap();
        assert_eq!(stack_plan.disks.len(), 1);
        assert_eq!(stack_plan.images[0].erofs_devices, vec!["/dev/vda"]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn squash_rejects_preserve_oci_and_rebuilds_same_length_corrupted_cached_output() {
        use std::os::unix::fs::PermissionsExt;

        let root =
            std::env::temp_dir().join(format!("hack-img-squash-integrity-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let layout_dir = root.join("oci");
        let store_dir = root.join("store");

        let payload = vec![0x42u8; 16 * 1024];
        let layer0 = make_tar_gz(&[("etc/data.bin", &payload), ("etc/remove.txt", b"gone")]);
        let layer1 = make_tar_gz(&[("etc/.wh.remove.txt", b"")]);
        let l0_comp_digest = layer0.1.clone();
        let l0_diff_id = layer0.2.clone();
        let l0_size = layer0.0.len() as u64;
        let l1_comp_digest = layer1.1.clone();
        let l1_diff_id = layer1.2.clone();
        let l1_size = layer1.0.len() as u64;
        write_oci_layout(&layout_dir, &[layer0, layer1]);

        let store = ErofsLayerStore::open(&store_dir).unwrap();

        // 1. PreserveOci must be refused for squashed ingestion so it can never poison cache.
        let mut preserve_opts =
            OciIngestOptions::with_block_size("test/sq:preserve", ErofsBlockSize::Kib4);
        preserve_opts.squash = true;
        preserve_opts.build_options.whiteout_mode = crate::erofs::WhiteoutMode::PreserveOci;
        let preserve_err = ingest_oci_layout(&store, &layout_dir, preserve_opts)
            .expect_err("PreserveOci must fail closed for squashed ingestion");
        assert!(matches!(preserve_err, StoreError::InvalidManifest { .. }));

        // 2. Normal OverlayFs squashed ingest succeeds and caches the verified blob.
        let mut overlay_opts =
            OciIngestOptions::with_block_size("test/sq:v1", ErofsBlockSize::Kib4);
        overlay_opts.squash = true;
        let first = ingest_oci_layout(&store, &layout_dir, overlay_opts).unwrap();
        assert_eq!(first.deduplicated_layers, 0);
        let squashed_diff_id = first.layers[0].diff_id.clone();
        let squashed_comp_digest = first.layers[0].compressed_digest.clone();
        let cached_blob = first.layers[0].erofs_path.clone();
        let original_sha = first.layers[0].erofs_sha256.clone();

        // Attach an additional owner pin and a live transaction ref to the cached blob.
        store
            .add_ref_with_block_size(&squashed_diff_id, ErofsBlockSize::Kib4, "owner-pinned")
            .unwrap();
        let live_txn = store.begin_transaction("keep-txn").unwrap();
        let live_txn_ref = live_txn.owner_ref().to_owned();
        let l0_path = layout_dir
            .join("blobs/sha256")
            .join(l0_comp_digest.strip_prefix("sha256:").unwrap());
        let l1_path = layout_dir
            .join("blobs/sha256")
            .join(l1_comp_digest.strip_prefix("sha256:").unwrap());
        let txn_sources = [
            crate::store::SquashedLayerSource {
                blob_path: &l0_path,
                expected_compressed_digest: &l0_comp_digest,
                expected_compressed_bytes: l0_size,
                expected_diff_id: &l0_diff_id,
                compression: LayerCompression::Gzip,
            },
            crate::store::SquashedLayerSource {
                blob_path: &l1_path,
                expected_compressed_digest: &l1_comp_digest,
                expected_compressed_bytes: l1_size,
                expected_diff_id: &l1_diff_id,
                compression: LayerCompression::Gzip,
            },
        ];
        let build_4k = ErofsBuildOptions {
            block_size: ErofsBlockSize::Kib4,
            ..ErofsBuildOptions::default()
        };
        let txn_attach = live_txn
            .ingest_squashed_layers(
                &squashed_diff_id,
                &squashed_comp_digest,
                &txn_sources,
                &build_4k,
            )
            .unwrap();
        assert!(txn_attach.deduplicated);

        // 3. Mutate a payload byte outside block 0 while keeping exact header and exact byte length.
        let mut bytes = fs::read(&cached_blob).unwrap();
        assert!(bytes.len() > 4096);
        bytes[4096] ^= 0xff;
        fs::set_permissions(&cached_blob, fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(&cached_blob, &bytes).unwrap();
        fs::set_permissions(&cached_blob, fs::Permissions::from_mode(0o444)).unwrap();

        // 4. Subsequent squashed ingest must reject the corrupted cached blob, rebuild cleanly,
        //    and preserve every prior owner and active transaction reference under the store lock.
        let mut recheck_opts =
            OciIngestOptions::with_block_size("test/sq:v2", ErofsBlockSize::Kib4);
        recheck_opts.squash = true;
        let rebuilt = ingest_oci_layout(&store, &layout_dir, recheck_opts).unwrap();
        assert_eq!(
            rebuilt.deduplicated_layers, 0,
            "corrupted cached squashed blob must not be deduplicated"
        );
        assert_eq!(rebuilt.layers[0].erofs_sha256, original_sha);
        assert_eq!(
            read_erofs_file(&rebuilt.layers[0].erofs_path, "etc/data.bin").unwrap(),
            payload
        );
        assert!(read_erofs_file(&rebuilt.layers[0].erofs_path, "etc/remove.txt").is_err());

        let (record_after, _) = store
            .get_layer_with_block_size(&squashed_diff_id, ErofsBlockSize::Kib4)
            .unwrap()
            .expect("repaired layer must remain indexed");
        assert!(record_after.refs.contains("test/sq:v1"));
        assert!(record_after.refs.contains("owner-pinned"));
        assert!(record_after.refs.contains(&live_txn_ref));
        assert!(record_after.refs.contains("test/sq:v2"));

        // Releasing the new owner must NOT allow GC to evict the repaired blob while prior owners
        // and the active transaction remain attached.
        store
            .release_ref_with_block_size(&squashed_diff_id, ErofsBlockSize::Kib4, "test/sq:v2")
            .unwrap();
        let gc_protected = store.gc_unreferenced().unwrap();
        assert!(gc_protected.removed_layers.is_empty());
        assert!(cached_blob.exists());

        // Dropping the remaining owners and live transaction allows GC to reclaim it cleanly.
        store
            .release_ref_with_block_size(&squashed_diff_id, ErofsBlockSize::Kib4, "test/sq:v1")
            .unwrap();
        store
            .release_ref_with_block_size(&squashed_diff_id, ErofsBlockSize::Kib4, "owner-pinned")
            .unwrap();
        drop(live_txn);
        let gc_final = store.gc_unreferenced().unwrap();
        assert_eq!(gc_final.removed_layers, vec![squashed_diff_id]);
        assert!(!cached_blob.exists());

        let _ = fs::remove_dir_all(&root);
    }
}
