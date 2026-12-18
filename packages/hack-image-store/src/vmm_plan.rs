//! Deterministic multi-layer EROFS rootfs planner for `hack-vmm`.
//!
//! Translates an ordered OCI image layer stack (from an [`OciImageRecord`],
//! [`IngestedOciImage`], or explicit list of `diff_id`s in [`ErofsLayerStore`])
//! into a verified, JSON-serializable [`VmmRootfsPlan`] directly consumable by
//! `hack-vmm` (`DiskSpec` attachments) and `hack-vm-agent` (`erofs_devices`).
//!
//! ## OCI vs Linux OverlayFS Ordering Semantics
//! - **OCI Image Manifest (`layers[0..N]`)**: ordered **base-to-top** (`layers[0]`
//!   is the lowest base filesystem layer; `layers[N - 1]` is the topmost layer).
//! - **`disks` (`layer-0`, `layer-1`, ...)**: attached to `hack-vmm` as read-only
//!   raw `virtio-blk` disks in OCI base-to-top order starting at
//!   `start_device_index` (`0` -> `/dev/vda`, `1` -> `/dev/vdb`, ..., `25` -> `/dev/vdz`).
//! - **Linux OverlayFS (`lowerdir=top:...:base`) & `erofs_devices`**: evaluated
//!   **left-to-right, topmost OCI layer FIRST, base layer LAST**. `hack-vm-agent`
//!   mounts `erofs_devices` in array order and joins them directly into
//!   `lowerdir=...`, so [`VmmRootfsPlan::erofs_devices`] and
//!   [`VmmRootfsPlan::overlay_lowerdir_order`] are strictly reversed relative to
//!   OCI base-to-top order (e.g. `["/dev/vdc", "/dev/vdb", "/dev/vda"]` for a
//!   3-layer stack starting at `/dev/vda`).

use crate::erofs::{ErofsBlockSize, verify_erofs_header_with_block_size, verify_erofs_image};
use crate::error::StoreError;
use crate::index::{OciImageRecord, layer_index_key, validate_owner_ref, validate_sha256_digest};
use crate::oci_manifest::{IngestedOciImage, OciImageDefaults};
use crate::store::ErofsLayerStore;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::PathBuf;

/// Maximum EROFS layers supported in a single VMM rootfs plan (`/dev/vda`..`/dev/vdz`).
pub const MAX_VMM_ROOTFS_LAYERS: usize = 26;

/// Disk format identifier emitted for immutable EROFS blobs (matches `hack-vmm`'s `DiskFormat::Raw`).
pub const VMM_DISK_FORMAT_RAW: &str = "raw";

/// Convert a zero-based `virtio-blk` index (`0..26`) to a Linux `/dev/vd[a-z]` device path.
///
/// Fails closed if `index >= MAX_VMM_ROOTFS_LAYERS` because `hack-vmm` and `hack-vm-agent`
/// strictly require single-letter `/dev/vd[a-z]` block device paths.
pub fn vmm_virtio_blk_device_path(index: usize) -> Result<String, StoreError> {
    if index >= MAX_VMM_ROOTFS_LAYERS {
        return Err(StoreError::LimitExceeded {
            limit: "max_vmm_virtio_blk_index",
            max: MAX_VMM_ROOTFS_LAYERS as u64,
            actual: (index as u64).saturating_add(1),
        });
    }
    let letter = (b'a' + index as u8) as char;
    Ok(format!("/dev/vd{letter}"))
}

/// Read-only raw `virtio-blk` disk attachment matching `hack-vmm`'s `DiskSpec` JSON contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmmDiskAttachment {
    /// Deterministic block device ID (`"layer-0"`, `"layer-1"`, ...) in OCI base-to-top order.
    pub id: String,
    /// Canonical absolute host path to the immutable `.erofs` blob.
    pub path: PathBuf,
    /// Disk image format (`"raw"`, matching `hack-vmm`'s `DiskFormat::Raw`).
    pub format: String,
    /// Always `true` for shared immutable EROFS layers.
    pub read_only: bool,
    /// Expected Linux guest virtio-blk device path (e.g. `"/dev/vda"`).
    pub guest_device: String,
    /// Zero-based OCI manifest layer index (`0` = base layer, `N - 1` = topmost layer).
    pub oci_layer_index: usize,
    /// Uncompressed OCI layer `diff_id` (`"sha256:..."`).
    pub diff_id: String,
    /// SHA-256 digest of the immutable `.erofs` image file (`"sha256:..."`).
    pub erofs_sha256: String,
    /// Exact on-disk byte size of the `.erofs` image file.
    pub erofs_bytes: u64,
}

/// Topmost-first OverlayFS `lowerdir` precedence entry pairing a guest device with its OCI layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmmOverlayLayerEntry {
    /// Zero-based OverlayFS `lowerdir` position (`0` = topmost / highest precedence).
    pub lowerdir_index: usize,
    /// Zero-based OCI manifest layer index (`N - 1` = topmost, `0` = base).
    pub oci_layer_index: usize,
    /// Matching `virtio-blk` disk ID (e.g. `"layer-2"` for topmost in a 3-layer stack).
    pub disk_id: String,
    /// Guest `virtio-blk` device path (e.g. `"/dev/vdc"`).
    pub guest_device: String,
    /// Uncompressed OCI layer `diff_id` (`"sha256:..."`).
    pub diff_id: String,
}

/// Validated, JSON-serializable multi-layer EROFS rootfs plan consumable by `hack-vmm`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmmRootfsPlan {
    /// Optional human-readable image reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_ref: Option<String>,
    /// Verified EROFS block size across all layers (`"4k"` or `"16k"`).
    pub block_size: ErofsBlockSize,
    /// EROFS block size in bytes (`4096` or `16384`).
    pub block_size_bytes: usize,
    /// Starting guest `virtio-blk` device index (`0` -> `/dev/vda`).
    pub start_device_index: usize,
    /// Total layers in this plan (`1..=26`).
    pub layer_count: usize,
    /// Sum of `erofs_bytes` across all layers in `disks`.
    pub total_erofs_bytes: u64,
    /// Read-only raw `virtio-blk` disks in OCI base-to-top order (`layer-0` = base, `layer-(N-1)` = top).
    pub disks: Vec<VmmDiskAttachment>,
    /// Guest `virtio-blk` device paths in **OverlayFS `lowerdir` order (topmost OCI layer FIRST, base LAST)**.
    ///
    /// Directly passed to `hack-vmm run-container --erofs-device ...` and `hack-vm-agent`,
    /// which mounts each device and joins them left-to-right into `lowerdir=...`.
    pub erofs_devices: Vec<String>,
    /// Explicit topmost-first OverlayFS `lowerdir` precedence map corresponding 1:1 with `erofs_devices`.
    pub overlay_lowerdir_order: Vec<VmmOverlayLayerEntry>,
    /// Verified OCI image execution defaults recorded for this image, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defaults: Option<OciImageDefaults>,
}

impl VmmRootfsPlan {
    /// Resolve `image_ref` from `store` for `block_size` and build a verified [`VmmRootfsPlan`].
    ///
    /// Resolution order:
    /// 1. Exact ordered [`OciImageRecord`] stored under `(image_ref, block_size)` (written by
    ///    `ingest-oci`, `plan-vmm --tar`, or [`ErofsLayerStore::record_image`]).
    /// 2. If no [`OciImageRecord`] exists, checks layers pinned by `image_ref` matching
    ///    `block_size`: succeeds unambiguously when **exactly 1** layer is found, fails closed
    ///    with [`StoreError::ImageNotFound`] if 0 layers match, or fails closed with
    ///    [`StoreError::InvalidPlan`] if multiple unordered layers share `image_ref`.
    pub fn from_store_ref(
        store: &ErofsLayerStore,
        image_ref: &str,
        block_size: ErofsBlockSize,
        start_device_index: usize,
    ) -> Result<Self, StoreError> {
        Self::from_store_ref_with_options(store, image_ref, block_size, start_device_index, false)
    }

    /// Resolve `image_ref` from `store` for `block_size` with optional full EROFS tree
    /// verification on every layer.
    pub fn from_store_ref_with_options(
        store: &ErofsLayerStore,
        image_ref: &str,
        block_size: ErofsBlockSize,
        start_device_index: usize,
        verify_full_erofs: bool,
    ) -> Result<Self, StoreError> {
        validate_owner_ref(image_ref)?;

        if let Some(image_record) = store.get_image(image_ref, block_size)? {
            return VmmRootfsPlanBuilder::from_image_record(store, &image_record)
                .start_device_index(start_device_index)
                .verify_full_erofs(verify_full_erofs)
                .build();
        }

        // Fallback for single-layer `hack-image-store ingest --ref <owner>`: unambiguous only when 1 layer matches.
        let matching: Vec<String> = store
            .list_layers_for_block_size(block_size)?
            .into_iter()
            .filter(|rec| rec.refs.contains(image_ref))
            .map(|rec| rec.diff_id)
            .collect();

        match matching.len() {
            0 => Err(StoreError::ImageNotFound {
                image_ref: image_ref.to_owned(),
                block_size: block_size.label(),
            }),
            1 => VmmRootfsPlanBuilder::from_diff_ids(store, matching, block_size)
                .image_ref(image_ref)
                .start_device_index(start_device_index)
                .verify_full_erofs(verify_full_erofs)
                .build(),
            count => Err(StoreError::invalid_plan(format!(
                "ref '{image_ref}' matches {count} unordered {} layers with no recorded OCI image order; ingest via 'ingest-oci' or 'plan-vmm --tar ...' to establish base-to-top layer order",
                block_size.label()
            ))),
        }
    }
}

/// Builder for constructing a verified [`VmmRootfsPlan`] from an [`ErofsLayerStore`].
#[derive(Debug)]
pub struct VmmRootfsPlanBuilder<'a> {
    store: &'a ErofsLayerStore,
    diff_ids: Vec<String>,
    block_size: ErofsBlockSize,
    image_ref: Option<String>,
    defaults: Option<OciImageDefaults>,
    start_device_index: usize,
    verify_full_erofs: bool,
}

impl<'a> VmmRootfsPlanBuilder<'a> {
    /// Start building a plan from an ordered [`OciImageRecord`] (base-to-top layer order).
    pub fn from_image_record(store: &'a ErofsLayerStore, record: &OciImageRecord) -> Self {
        Self {
            store,
            diff_ids: record.layer_diff_ids.clone(),
            block_size: record.block_size,
            image_ref: Some(record.image_ref.clone()),
            defaults: record.defaults.clone(),
            start_device_index: 0,
            verify_full_erofs: false,
        }
    }

    /// Start building a plan directly from an [`IngestedOciImage`] (base-to-top layer order).
    pub fn from_ingested_image(store: &'a ErofsLayerStore, image: &IngestedOciImage) -> Self {
        Self {
            store,
            diff_ids: image.layers.iter().map(|l| l.diff_id.clone()).collect(),
            block_size: image.block_size,
            image_ref: Some(image.prepared.image_ref.clone()),
            defaults: Some(image.defaults.clone()),
            start_device_index: 0,
            verify_full_erofs: false,
        }
    }

    /// Start building a plan from an explicit OCI base-to-top list of layer `diff_id`s
    /// (`diff_ids[0]` = base layer, `diff_ids[N - 1]` = topmost layer).
    pub fn from_diff_ids(
        store: &'a ErofsLayerStore,
        diff_ids: Vec<String>,
        block_size: ErofsBlockSize,
    ) -> Self {
        Self {
            store,
            diff_ids,
            block_size,
            image_ref: None,
            defaults: None,
            start_device_index: 0,
            verify_full_erofs: false,
        }
    }

    /// Attach an explicit `image_ref` label to the resulting plan.
    pub fn image_ref(mut self, image_ref: impl Into<String>) -> Self {
        self.image_ref = Some(image_ref.into());
        self
    }

    /// Set the starting guest `virtio-blk` device index (`0` -> `/dev/vda`, `1` -> `/dev/vdb`, ...).
    pub fn start_device_index(mut self, index: usize) -> Self {
        self.start_device_index = index;
        self
    }

    /// When `true`, run full EROFS directory/inode tree verification (`verify_erofs_image`)
    /// on every layer in addition to superblock/CRC32C/block-size verification.
    pub fn verify_full_erofs(mut self, enabled: bool) -> Self {
        self.verify_full_erofs = enabled;
        self
    }

    /// Validate bounds, verify every EROFS blob on disk, and build the deterministic [`VmmRootfsPlan`].
    pub fn build(self) -> Result<VmmRootfsPlan, StoreError> {
        let layer_count = self.diff_ids.len();
        if layer_count == 0 {
            return Err(StoreError::invalid_plan(
                "VMM rootfs plan requires at least 1 EROFS layer",
            ));
        }
        if layer_count > MAX_VMM_ROOTFS_LAYERS {
            return Err(StoreError::LimitExceeded {
                limit: "max_vmm_rootfs_layers",
                max: MAX_VMM_ROOTFS_LAYERS as u64,
                actual: layer_count as u64,
            });
        }
        let end_device_index = self
            .start_device_index
            .checked_add(layer_count)
            .ok_or_else(|| StoreError::invalid_plan("start_device_index overflowed"))?;
        if end_device_index > MAX_VMM_ROOTFS_LAYERS {
            return Err(StoreError::LimitExceeded {
                limit: "max_vmm_virtio_blk_index",
                max: MAX_VMM_ROOTFS_LAYERS as u64,
                actual: end_device_index as u64,
            });
        }

        if let Some(ref image_ref) = self.image_ref {
            validate_owner_ref(image_ref)?;
        }

        let mut disks = Vec::with_capacity(layer_count);
        let mut total_erofs_bytes = 0u64;

        for (oci_layer_index, diff_id) in self.diff_ids.into_iter().enumerate() {
            validate_sha256_digest(&diff_id)?;
            let Some((record, blob_path)) = self
                .store
                .get_layer_with_block_size(&diff_id, self.block_size)?
            else {
                return Err(StoreError::LayerNotFound { diff_id });
            };

            if record.block_size != self.block_size {
                return Err(StoreError::invalid_erofs(
                    Some(blob_path),
                    format!(
                        "layer '{diff_id}' index block_size '{}' does not match requested '{}'",
                        record.block_size.label(),
                        self.block_size.label()
                    ),
                ));
            }

            let abs_path = fs::canonicalize(&blob_path).map_err(|e| {
                StoreError::io(
                    format!("EROFS blob missing or unreadable for layer '{diff_id}'"),
                    Some(blob_path.clone()),
                    e,
                )
            })?;
            let meta = fs::metadata(&abs_path).map_err(|e| {
                StoreError::io(
                    format!("failed to stat EROFS blob for layer '{diff_id}'"),
                    Some(abs_path.clone()),
                    e,
                )
            })?;
            if !meta.is_file() {
                return Err(StoreError::io(
                    format!("EROFS blob path is not a regular file for layer '{diff_id}'"),
                    Some(abs_path),
                    io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"),
                ));
            }

            let header = verify_erofs_header_with_block_size(&abs_path, self.block_size)?;
            if header.image_bytes != record.erofs_bytes {
                return Err(StoreError::invalid_erofs(
                    Some(abs_path),
                    format!(
                        "on-disk EROFS blob size {} does not match indexed erofs_bytes {}",
                        header.image_bytes, record.erofs_bytes
                    ),
                ));
            }
            if self.verify_full_erofs {
                let summary = verify_erofs_image(&abs_path)?;
                if summary.block_size != self.block_size.bytes_u32() {
                    return Err(StoreError::invalid_erofs(
                        Some(abs_path),
                        format!(
                            "verified EROFS block size {} does not match expected {}",
                            summary.block_size,
                            self.block_size.bytes_u32()
                        ),
                    ));
                }
            }

            let guest_device =
                vmm_virtio_blk_device_path(self.start_device_index + oci_layer_index)?;
            let disk_id = format!("layer-{oci_layer_index}");
            total_erofs_bytes = total_erofs_bytes.saturating_add(record.erofs_bytes);

            disks.push(VmmDiskAttachment {
                id: disk_id,
                path: abs_path,
                format: VMM_DISK_FORMAT_RAW.to_owned(),
                read_only: true,
                guest_device,
                oci_layer_index,
                diff_id,
                erofs_sha256: record.erofs_sha256,
                erofs_bytes: record.erofs_bytes,
            });
        }

        // Linux OverlayFS evaluates `lowerdir=` left-to-right (topmost OCI layer FIRST, base LAST).
        let mut erofs_devices = Vec::with_capacity(layer_count);
        let mut overlay_lowerdir_order = Vec::with_capacity(layer_count);
        for (lowerdir_index, disk) in disks.iter().rev().enumerate() {
            erofs_devices.push(disk.guest_device.clone());
            overlay_lowerdir_order.push(VmmOverlayLayerEntry {
                lowerdir_index,
                oci_layer_index: disk.oci_layer_index,
                disk_id: disk.id.clone(),
                guest_device: disk.guest_device.clone(),
                diff_id: disk.diff_id.clone(),
            });
        }

        Ok(VmmRootfsPlan {
            image_ref: self.image_ref,
            block_size: self.block_size,
            block_size_bytes: self.block_size.bytes(),
            start_device_index: self.start_device_index,
            layer_count,
            total_erofs_bytes,
            disks,
            erofs_devices,
            overlay_lowerdir_order,
            defaults: self.defaults,
        })
    }
}

/// Deduplicated read-only raw `virtio-blk` disk specification for a multi-image [`VmmStackPlan`].
///
/// Matches `hack-vmm`'s `DiskSpec` JSON contract (`id`, `path`, `format`, `read_only`) while
/// exposing the assigned guest block device, layer digests, and cross-image deduplication count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmmDiskSpec {
    /// Deterministic block device ID (`"layer-0"`, `"layer-1"`, ...) in first-seen deduplicated order.
    pub id: String,
    /// Canonical absolute host path to the immutable `.erofs` blob.
    pub path: PathBuf,
    /// Disk image format (`"raw"`, matching `hack-vmm`'s `DiskFormat::Raw`).
    pub format: String,
    /// Always `true` for shared immutable EROFS layers.
    pub read_only: bool,
    /// Expected Linux guest virtio-blk device path (e.g. `"/dev/vda"`).
    pub guest_device: String,
    /// Zero-based index into [`VmmStackPlan::disks`].
    pub disk_index: usize,
    /// Uncompressed OCI layer `diff_id` (`"sha256:..."`).
    pub diff_id: String,
    /// SHA-256 digest of the immutable `.erofs` image file (`"sha256:..."`).
    pub erofs_sha256: String,
    /// Exact on-disk byte size of the `.erofs` image file.
    pub erofs_bytes: u64,
    /// Number of layer references across all images in the stack sharing this disk.
    pub reference_count: usize,
}

/// Per-image OverlayFS rootfs mount plan within a deduplicated [`VmmStackPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmmStackImagePlan {
    /// Image reference resolved from the store (in the exact order requested).
    pub image_ref: String,
    /// Number of OCI layers composing this image (`>= 1`).
    pub layer_count: usize,
    /// Sum of `erofs_bytes` across all layers of this image before stack-wide deduplication.
    pub image_erofs_bytes: u64,
    /// Guest `virtio-blk` device paths in **OverlayFS `lowerdir` order (topmost OCI layer FIRST,
    /// base layer LAST)** pointing into [`VmmStackPlan::disks`].
    pub erofs_devices: Vec<String>,
    /// Explicit topmost-first OverlayFS `lowerdir` precedence map corresponding 1:1 with `erofs_devices`.
    pub overlay_lowerdir_order: Vec<VmmOverlayLayerEntry>,
    /// Ordered OCI base-to-top `diff_id`s (`[0]` = base, `[N - 1]` = topmost).
    pub layer_diff_ids: Vec<String>,
    /// Optional OCI manifest digest recorded for this image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_digest: Option<String>,
    /// Optional OCI config digest recorded for this image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_digest: Option<String>,
    /// Optional target platform string recorded for this image (e.g. `"linux/arm64"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// Verified OCI image execution defaults recorded for this image, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defaults: Option<OciImageDefaults>,
}

/// Unified, deduplicated multi-image EROFS rootfs plan for a per-project `hack-vmm` microVM.
///
/// Identical `(diff_id, block_size)` layers shared by multiple images in a Compose stack
/// (e.g. common `alpine` or `debian` base layers) are attached **once** as a read-only
/// `virtio-blk` disk in [`Self::disks`], while each image in [`Self::images`] lists its exact
/// topmost-first OverlayFS `lowerdir` device paths referencing those shared guest devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmmStackPlan {
    /// Verified EROFS block size across all images and layers (`"4k"` or `"16k"`).
    pub block_size: ErofsBlockSize,
    /// EROFS block size in bytes (`4096` or `16384`).
    pub block_size_bytes: usize,
    /// Starting guest `virtio-blk` device index (`0` -> `/dev/vda`).
    pub start_device_index: usize,
    /// Number of unique deduplicated EROFS layer blobs attached as `virtio-blk` disks.
    pub unique_layer_count: usize,
    /// Total layer references across all images before deduplication.
    pub total_layer_references: usize,
    /// Duplicate layer attachments eliminated (`total_layer_references - unique_layer_count`).
    pub deduplicated_layers_saved: usize,
    /// Sum of `erofs_bytes` across all unique deduplicated `disks`.
    pub total_erofs_bytes: u64,
    /// Sum of `erofs_bytes` saved by deduplicating shared layers across images.
    pub deduplicated_bytes_saved: u64,
    /// Deduplicated read-only raw `virtio-blk` disks in deterministic first-seen order.
    pub disks: Vec<VmmDiskSpec>,
    /// Per-image OverlayFS plans in requested image order, referencing `disks`.
    pub images: Vec<VmmStackImagePlan>,
}

impl VmmStackPlan {
    /// Resolve an ordered list of `image_refs` from `store` for `block_size` and construct a
    /// deduplicated, verified [`VmmStackPlan`].
    pub fn from_store_refs(
        store: &ErofsLayerStore,
        image_refs: Vec<String>,
        block_size: ErofsBlockSize,
        start_device_index: usize,
        verify_erofs: bool,
    ) -> Result<Self, StoreError> {
        VmmStackPlanBuilder::new(store, image_refs, block_size)
            .start_device_index(start_device_index)
            .verify_erofs(verify_erofs)
            .build()
    }
}

/// Builder for constructing a deduplicated multi-image [`VmmStackPlan`] from [`ErofsLayerStore`].
#[derive(Debug)]
pub struct VmmStackPlanBuilder<'a> {
    store: &'a ErofsLayerStore,
    image_refs: Vec<String>,
    block_size: ErofsBlockSize,
    start_device_index: usize,
    verify_erofs: bool,
}

impl<'a> VmmStackPlanBuilder<'a> {
    /// Start building a multi-image stack plan for `image_refs` at `block_size`.
    pub fn new(
        store: &'a ErofsLayerStore,
        image_refs: Vec<String>,
        block_size: ErofsBlockSize,
    ) -> Self {
        Self {
            store,
            image_refs,
            block_size,
            start_device_index: 0,
            verify_erofs: false,
        }
    }

    /// Append an additional image reference to the stack plan.
    pub fn add_image_ref(mut self, image_ref: impl Into<String>) -> Self {
        self.image_refs.push(image_ref.into());
        self
    }

    /// Set the starting guest `virtio-blk` device index (`0` -> `/dev/vda`, `1` -> `/dev/vdb`, ...).
    pub fn start_device_index(mut self, index: usize) -> Self {
        self.start_device_index = index;
        self
    }

    /// When `true`, run full EROFS inode/directory tree verification (`verify_erofs_image`)
    /// on every unique layer blob in addition to superblock/CRC32C/block-size verification.
    pub fn verify_erofs(mut self, enabled: bool) -> Self {
        self.verify_erofs = enabled;
        self
    }

    /// Resolve every image ref, deduplicate `(diff_id, block_size)` blobs across the stack,
    /// verify every unique EROFS blob on disk, enforce virtio-blk bounds, and return [`VmmStackPlan`].
    pub fn build(self) -> Result<VmmStackPlan, StoreError> {
        if self.image_refs.is_empty() {
            return Err(StoreError::invalid_plan(
                "VMM stack plan requires at least 1 image reference",
            ));
        }
        if self.start_device_index >= MAX_VMM_ROOTFS_LAYERS {
            return Err(StoreError::LimitExceeded {
                limit: "max_vmm_virtio_blk_index",
                max: MAX_VMM_ROOTFS_LAYERS as u64,
                actual: (self.start_device_index as u64).saturating_add(1),
            });
        }

        // Validate every image reference and refuse duplicates before resolving layers.
        let mut seen_refs = BTreeSet::new();
        for image_ref in &self.image_refs {
            validate_owner_ref(image_ref)?;
            if !seen_refs.insert(image_ref.as_str()) {
                return Err(StoreError::invalid_plan(format!(
                    "duplicate image reference '{image_ref}' in VMM stack plan"
                )));
            }
        }

        // Resolve each image reference to its ordered base-to-top layer diff_ids + metadata.
        struct ResolvedStackImage {
            image_ref: String,
            diff_ids: Vec<String>,
            manifest_digest: Option<String>,
            config_digest: Option<String>,
            platform: Option<String>,
            defaults: Option<OciImageDefaults>,
        }

        let mut resolved_images = Vec::with_capacity(self.image_refs.len());
        for image_ref in &self.image_refs {
            if let Some(record) = self.store.get_image(image_ref, self.block_size)? {
                if record.layer_diff_ids.is_empty() {
                    return Err(StoreError::invalid_plan(format!(
                        "image '{image_ref}' has an empty layer list"
                    )));
                }
                resolved_images.push(ResolvedStackImage {
                    image_ref: record.image_ref,
                    diff_ids: record.layer_diff_ids,
                    manifest_digest: record.manifest_digest,
                    config_digest: record.config_digest,
                    platform: record.platform,
                    defaults: record.defaults,
                });
                continue;
            }

            // Fallback for single-layer `hack-image-store ingest --ref <owner>`: unambiguous only when 1 layer matches.
            let matching: Vec<String> = self
                .store
                .list_layers_for_block_size(self.block_size)?
                .into_iter()
                .filter(|rec| rec.refs.contains(image_ref))
                .map(|rec| rec.diff_id)
                .collect();

            match matching.len() {
                0 => {
                    return Err(StoreError::ImageNotFound {
                        image_ref: image_ref.clone(),
                        block_size: self.block_size.label(),
                    });
                }
                1 => {
                    resolved_images.push(ResolvedStackImage {
                        image_ref: image_ref.clone(),
                        diff_ids: matching,
                        manifest_digest: None,
                        config_digest: None,
                        platform: None,
                        defaults: None,
                    });
                }
                count => {
                    return Err(StoreError::invalid_plan(format!(
                        "ref '{image_ref}' matches {count} unordered {} layers with no recorded OCI image order; ingest via 'ingest-oci', 'ingest-oci-archive', or 'plan-vmm --tar ...' to establish base-to-top layer order",
                        self.block_size.label()
                    )));
                }
            }
        }

        let mut disks: Vec<VmmDiskSpec> = Vec::new();
        let mut layer_to_disk_idx: BTreeMap<String, usize> = BTreeMap::new();
        let mut images: Vec<VmmStackImagePlan> = Vec::with_capacity(resolved_images.len());
        let mut total_layer_references = 0usize;
        let mut deduplicated_layers_saved = 0usize;
        let mut total_erofs_bytes = 0u64;
        let mut deduplicated_bytes_saved = 0u64;

        for resolved in resolved_images {
            let mut image_disk_indices: Vec<usize> = Vec::with_capacity(resolved.diff_ids.len());
            let mut image_erofs_bytes = 0u64;

            for diff_id in &resolved.diff_ids {
                validate_sha256_digest(diff_id)?;
                total_layer_references = total_layer_references.saturating_add(1);
                let dedup_key = layer_index_key(diff_id, self.block_size);

                let disk_idx = if let Some(&existing_idx) = layer_to_disk_idx.get(&dedup_key) {
                    let disk = &mut disks[existing_idx];
                    disk.reference_count = disk.reference_count.saturating_add(1);
                    deduplicated_layers_saved = deduplicated_layers_saved.saturating_add(1);
                    deduplicated_bytes_saved =
                        deduplicated_bytes_saved.saturating_add(disk.erofs_bytes);
                    image_erofs_bytes = image_erofs_bytes.saturating_add(disk.erofs_bytes);
                    existing_idx
                } else {
                    let disk_idx = disks.len();
                    let device_index = self
                        .start_device_index
                        .checked_add(disk_idx)
                        .ok_or_else(|| StoreError::invalid_plan("start_device_index overflowed"))?;
                    let guest_device = vmm_virtio_blk_device_path(device_index)?;

                    let Some((record, blob_path)) = self
                        .store
                        .get_layer_with_block_size(diff_id, self.block_size)?
                    else {
                        return Err(StoreError::LayerNotFound {
                            diff_id: diff_id.clone(),
                        });
                    };

                    if record.block_size != self.block_size {
                        return Err(StoreError::invalid_erofs(
                            Some(blob_path),
                            format!(
                                "layer '{diff_id}' index block_size '{}' does not match requested '{}'",
                                record.block_size.label(),
                                self.block_size.label()
                            ),
                        ));
                    }

                    let abs_path = fs::canonicalize(&blob_path).map_err(|e| {
                        StoreError::io(
                            format!("EROFS blob missing or unreadable for layer '{diff_id}'"),
                            Some(blob_path.clone()),
                            e,
                        )
                    })?;
                    let meta = fs::metadata(&abs_path).map_err(|e| {
                        StoreError::io(
                            format!("failed to stat EROFS blob for layer '{diff_id}'"),
                            Some(abs_path.clone()),
                            e,
                        )
                    })?;
                    if !meta.is_file() {
                        return Err(StoreError::io(
                            format!("EROFS blob path is not a regular file for layer '{diff_id}'"),
                            Some(abs_path),
                            io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"),
                        ));
                    }

                    let header = verify_erofs_header_with_block_size(&abs_path, self.block_size)?;
                    if header.image_bytes != record.erofs_bytes {
                        return Err(StoreError::invalid_erofs(
                            Some(abs_path),
                            format!(
                                "on-disk EROFS blob size {} does not match indexed erofs_bytes {}",
                                header.image_bytes, record.erofs_bytes
                            ),
                        ));
                    }
                    if self.verify_erofs {
                        let summary = verify_erofs_image(&abs_path)?;
                        if summary.block_size != self.block_size.bytes_u32() {
                            return Err(StoreError::invalid_erofs(
                                Some(abs_path),
                                format!(
                                    "verified EROFS block size {} does not match expected {}",
                                    summary.block_size,
                                    self.block_size.bytes_u32()
                                ),
                            ));
                        }
                    }

                    total_erofs_bytes = total_erofs_bytes.saturating_add(record.erofs_bytes);
                    image_erofs_bytes = image_erofs_bytes.saturating_add(record.erofs_bytes);
                    disks.push(VmmDiskSpec {
                        id: format!("layer-{disk_idx}"),
                        path: abs_path,
                        format: VMM_DISK_FORMAT_RAW.to_owned(),
                        read_only: true,
                        guest_device,
                        disk_index: disk_idx,
                        diff_id: diff_id.clone(),
                        erofs_sha256: record.erofs_sha256,
                        erofs_bytes: record.erofs_bytes,
                        reference_count: 1,
                    });
                    layer_to_disk_idx.insert(dedup_key, disk_idx);
                    disk_idx
                };

                image_disk_indices.push(disk_idx);
            }

            let layer_count = image_disk_indices.len();
            let mut erofs_devices = Vec::with_capacity(layer_count);
            let mut overlay_lowerdir_order = Vec::with_capacity(layer_count);
            // Reverse OCI base-to-top order into OverlayFS lowerdir order (topmost FIRST, base LAST).
            for (lowerdir_index, (oci_layer_index, &disk_idx)) in
                image_disk_indices.iter().enumerate().rev().enumerate()
            {
                let disk = &disks[disk_idx];
                erofs_devices.push(disk.guest_device.clone());
                overlay_lowerdir_order.push(VmmOverlayLayerEntry {
                    lowerdir_index,
                    oci_layer_index,
                    disk_id: disk.id.clone(),
                    guest_device: disk.guest_device.clone(),
                    diff_id: disk.diff_id.clone(),
                });
            }

            images.push(VmmStackImagePlan {
                image_ref: resolved.image_ref,
                layer_count,
                image_erofs_bytes,
                erofs_devices,
                overlay_lowerdir_order,
                layer_diff_ids: resolved.diff_ids,
                manifest_digest: resolved.manifest_digest,
                config_digest: resolved.config_digest,
                platform: resolved.platform,
                defaults: resolved.defaults,
            });
        }

        let unique_layer_count = disks.len();
        Ok(VmmStackPlan {
            block_size: self.block_size,
            block_size_bytes: self.block_size.bytes(),
            start_device_index: self.start_device_index,
            unique_layer_count,
            total_layer_references,
            deduplicated_layers_saved,
            total_erofs_bytes,
            deduplicated_bytes_saved,
            disks,
            images,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::erofs::{list_erofs_dir, read_erofs_file};
    use crate::store::IngestLayerRequest;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(name: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "hack-image-store-vmm-plan-{name}-{}-{seq}",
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

    /// Resolve a file under `dir/name` across planned EROFS layers strictly in `plan.overlay_lowerdir_order`
    /// (topmost OCI layer FIRST, base layer LAST), honoring Linux OverlayFS whiteout (`EROFS_FT_CHRDEV` = 3)
    /// and top-layer file shadowing semantics.
    fn resolve_overlay_file(plan: &VmmRootfsPlan, dir: &str, name: &str) -> Option<Vec<u8>> {
        const EROFS_FT_CHRDEV: u8 = 3;
        for lower in &plan.overlay_lowerdir_order {
            let disk = plan
                .disks
                .iter()
                .find(|d| d.guest_device == lower.guest_device)
                .expect("matching disk for guest_device");
            let entries = match list_erofs_dir(&disk.path, dir) {
                Ok(entries) => entries,
                Err(_) => continue,
            };
            if let Some(entry) = entries.into_iter().find(|e| e.name == name) {
                if entry.file_type == EROFS_FT_CHRDEV {
                    // OverlayFS whiteout hides any file with the same name in lower layers.
                    return None;
                }
                let full_path = if dir.is_empty() {
                    name.to_owned()
                } else {
                    format!("{dir}/{name}")
                };
                return Some(read_erofs_file(&disk.path, &full_path).expect("read erofs file"));
            }
        }
        None
    }

    #[test]
    fn three_layer_plan_enforces_topmost_first_overlay_precedence_and_whiteouts() {
        let root = temp_dir("three-layer-whiteout");
        let store = ErofsLayerStore::open(&root).expect("open store");

        // Layer 0 (base): defines app.conf, legacy.conf, and base_only.conf.
        let base_tar = build_tar(&[
            ("etc/app.conf", b"version=base\n"),
            ("etc/legacy.conf", b"remove-me\n"),
            ("etc/base_only.conf", b"from-base\n"),
        ]);
        // Layer 1 (middle): overrides app.conf and adds mid.conf.
        let mid_tar = build_tar(&[
            ("etc/app.conf", b"version=middle\n"),
            ("etc/mid.conf", b"from-middle\n"),
        ]);
        // Layer 2 (top): overrides app.conf AND deletes legacy.conf via OCI whiteout `.wh.legacy.conf`.
        let top_tar = build_tar(&[
            ("etc/app.conf", b"version=top\n"),
            ("etc/.wh.legacy.conf", b""),
        ]);

        let req = IngestLayerRequest::with_block_size("app:3layer", ErofsBlockSize::Kib4);
        let base = store.ingest_layer_stream(&base_tar[..], &req).unwrap();
        let mid = store.ingest_layer_stream(&mid_tar[..], &req).unwrap();
        let top = store.ingest_layer_stream(&top_tar[..], &req).unwrap();

        let image_record = store
            .record_image(OciImageRecord {
                image_ref: "app:3layer".to_owned(),
                block_size: ErofsBlockSize::Kib4,
                layer_diff_ids: vec![
                    base.record.diff_id.clone(),
                    mid.record.diff_id.clone(),
                    top.record.diff_id.clone(),
                ],
                manifest_digest: None,
                config_digest: None,
                platform: Some("linux/arm64".to_owned()),
                defaults: None,
                created_unix_s: 0,
            })
            .expect("record image");

        let plan = VmmRootfsPlanBuilder::from_image_record(&store, &image_record)
            .verify_full_erofs(true)
            .build()
            .expect("build 3-layer VMM rootfs plan");

        assert_eq!(plan.image_ref.as_deref(), Some("app:3layer"));
        assert_eq!(plan.block_size, ErofsBlockSize::Kib4);
        assert_eq!(plan.block_size_bytes, 4096);
        assert_eq!(plan.start_device_index, 0);
        assert_eq!(plan.layer_count, 3);
        assert_eq!(plan.disks.len(), 3);

        // Disks are attached in OCI base-to-top order (`layer-0` = base -> `/dev/vda`, `layer-2` = top -> `/dev/vdc`).
        assert_eq!(plan.disks[0].id, "layer-0");
        assert_eq!(plan.disks[0].guest_device, "/dev/vda");
        assert_eq!(plan.disks[0].oci_layer_index, 0);
        assert_eq!(plan.disks[0].diff_id, base.record.diff_id);
        assert_eq!(plan.disks[0].format, "raw");
        assert!(plan.disks[0].read_only);
        assert!(plan.disks[0].path.is_absolute());

        assert_eq!(plan.disks[1].id, "layer-1");
        assert_eq!(plan.disks[1].guest_device, "/dev/vdb");
        assert_eq!(plan.disks[1].oci_layer_index, 1);
        assert_eq!(plan.disks[1].diff_id, mid.record.diff_id);

        assert_eq!(plan.disks[2].id, "layer-2");
        assert_eq!(plan.disks[2].guest_device, "/dev/vdc");
        assert_eq!(plan.disks[2].oci_layer_index, 2);
        assert_eq!(plan.disks[2].diff_id, top.record.diff_id);

        // OverlayFS `lowerdir` order (`erofs_devices`) MUST be topmost OCI layer FIRST, base LAST!
        assert_eq!(
            plan.erofs_devices,
            vec![
                "/dev/vdc".to_owned(),
                "/dev/vdb".to_owned(),
                "/dev/vda".to_owned()
            ]
        );
        assert_eq!(plan.overlay_lowerdir_order[0].lowerdir_index, 0);
        assert_eq!(plan.overlay_lowerdir_order[0].oci_layer_index, 2);
        assert_eq!(plan.overlay_lowerdir_order[0].disk_id, "layer-2");
        assert_eq!(plan.overlay_lowerdir_order[0].guest_device, "/dev/vdc");
        assert_eq!(plan.overlay_lowerdir_order[2].lowerdir_index, 2);
        assert_eq!(plan.overlay_lowerdir_order[2].oci_layer_index, 0);
        assert_eq!(plan.overlay_lowerdir_order[2].disk_id, "layer-0");
        assert_eq!(plan.overlay_lowerdir_order[2].guest_device, "/dev/vda");

        // Prove real OverlayFS shadowing and whiteout precedence across the on-disk EROFS layers:
        assert_eq!(
            resolve_overlay_file(&plan, "etc", "app.conf").as_deref(),
            Some(&b"version=top\n"[..])
        );
        assert_eq!(
            resolve_overlay_file(&plan, "etc", "mid.conf").as_deref(),
            Some(&b"from-middle\n"[..])
        );
        assert_eq!(
            resolve_overlay_file(&plan, "etc", "base_only.conf").as_deref(),
            Some(&b"from-base\n"[..])
        );
        assert_eq!(
            resolve_overlay_file(&plan, "etc", "legacy.conf"),
            None,
            "top-layer whiteout must hide base-layer etc/legacy.conf"
        );

        // Verify custom start_device_index=1 shifts devices to /dev/vdb../dev/vdd.
        let shifted = VmmRootfsPlan::from_store_ref(&store, "app:3layer", ErofsBlockSize::Kib4, 1)
            .expect("shifted plan from store ref");
        assert_eq!(
            shifted.erofs_devices,
            vec![
                "/dev/vdd".to_owned(),
                "/dev/vdc".to_owned(),
                "/dev/vdb".to_owned()
            ]
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn plan_fails_closed_on_missing_blob_block_size_mismatch_and_bounds() {
        let root = temp_dir("fail-closed");
        let store = ErofsLayerStore::open(&root).expect("open store");

        let tar_bytes = build_tar(&[("etc/ok.txt", b"ok\n")]);
        let res_4k = store
            .ingest_layer_stream(
                &tar_bytes[..],
                &IngestLayerRequest::with_block_size("img:bounds", ErofsBlockSize::Kib4),
            )
            .unwrap();

        // 1. Empty layer list fails closed.
        let err_empty = VmmRootfsPlanBuilder::from_diff_ids(&store, vec![], ErofsBlockSize::Kib4)
            .build()
            .unwrap_err();
        assert!(matches!(err_empty, StoreError::InvalidPlan { .. }));

        // 2. >26 layers fails closed.
        let too_many = vec![res_4k.record.diff_id.clone(); MAX_VMM_ROOTFS_LAYERS + 1];
        let err_too_many =
            VmmRootfsPlanBuilder::from_diff_ids(&store, too_many, ErofsBlockSize::Kib4)
                .build()
                .unwrap_err();
        assert!(matches!(
            err_too_many,
            StoreError::LimitExceeded {
                limit: "max_vmm_rootfs_layers",
                ..
            }
        ));

        // 3. start_device_index pushing past /dev/vdz fails closed.
        let err_offset = VmmRootfsPlanBuilder::from_diff_ids(
            &store,
            vec![res_4k.record.diff_id.clone(), res_4k.record.diff_id.clone()],
            ErofsBlockSize::Kib4,
        )
        .start_device_index(25)
        .build()
        .unwrap_err();
        assert!(matches!(
            err_offset,
            StoreError::LimitExceeded {
                limit: "max_vmm_virtio_blk_index",
                ..
            }
        ));

        // 4. Requesting 16k when only 4k exists fails closed with LayerNotFound.
        let err_bs = VmmRootfsPlanBuilder::from_diff_ids(
            &store,
            vec![res_4k.record.diff_id.clone()],
            ErofsBlockSize::Kib16,
        )
        .build()
        .unwrap_err();
        assert!(matches!(err_bs, StoreError::LayerNotFound { .. }));

        // 5. Replacing the 4k blob on disk with a 16k blob fails closed on header block-size check.
        let res_16k = store
            .ingest_layer_stream(
                &tar_bytes[..],
                &IngestLayerRequest::with_block_size("img:bounds", ErofsBlockSize::Kib16),
            )
            .unwrap();
        let make_writable = |p: &Path| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o644));
            }
        };
        make_writable(&res_4k.blob_path);
        fs::copy(&res_16k.blob_path, &res_4k.blob_path).expect("swap 4k blob with 16k blob");
        let err_mismatch = VmmRootfsPlanBuilder::from_diff_ids(
            &store,
            vec![res_4k.record.diff_id.clone()],
            ErofsBlockSize::Kib4,
        )
        .build()
        .unwrap_err();
        assert!(matches!(err_mismatch, StoreError::InvalidErofs { .. }));

        // 6. Deleting the blob on disk fails closed with Io error.
        fs::remove_file(&res_4k.blob_path).expect("delete 4k blob");
        let err_missing = VmmRootfsPlanBuilder::from_diff_ids(
            &store,
            vec![res_4k.record.diff_id.clone()],
            ErofsBlockSize::Kib4,
        )
        .build()
        .unwrap_err();
        assert!(matches!(err_missing, StoreError::Io { .. }));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stack_plan_deduplicates_shared_base_layers_across_multiple_images() {
        let root = temp_dir("stack-dedup");
        let store = ErofsLayerStore::open(&root).expect("open store");

        let alpine_base = build_tar(&[("etc/alpine-release", b"3.21.0\n")]);
        let pg_layer = build_tar(&[("usr/bin/postgres", &[0x50u8; 8_000])]);
        let redis_layer = build_tar(&[("usr/bin/redis-server", &[0x52u8; 4_000])]);
        let bun_layer = build_tar(&[("usr/bin/bun", &[0x42u8; 10_000])]);

        let base = store
            .ingest_layer_stream(
                &alpine_base[..],
                &IngestLayerRequest::with_block_size("postgres:17-alpine", ErofsBlockSize::Kib4),
            )
            .unwrap();
        let pg = store
            .ingest_layer_stream(
                &pg_layer[..],
                &IngestLayerRequest::with_block_size("postgres:17-alpine", ErofsBlockSize::Kib4),
            )
            .unwrap();
        let redis = store
            .ingest_layer_stream(
                &redis_layer[..],
                &IngestLayerRequest::with_block_size("redis:8-alpine", ErofsBlockSize::Kib4),
            )
            .unwrap();
        let bun = store
            .ingest_layer_stream(
                &bun_layer[..],
                &IngestLayerRequest::with_block_size("oven/bun:1.4.4-alpine", ErofsBlockSize::Kib4),
            )
            .unwrap();

        store
            .record_image(OciImageRecord {
                image_ref: "postgres:17-alpine".to_owned(),
                block_size: ErofsBlockSize::Kib4,
                layer_diff_ids: vec![base.record.diff_id.clone(), pg.record.diff_id.clone()],
                manifest_digest: None,
                config_digest: None,
                platform: Some("linux/arm64".to_owned()),
                defaults: None,
                created_unix_s: 100,
            })
            .unwrap();
        store
            .record_image(OciImageRecord {
                image_ref: "redis:8-alpine".to_owned(),
                block_size: ErofsBlockSize::Kib4,
                layer_diff_ids: vec![base.record.diff_id.clone(), redis.record.diff_id.clone()],
                manifest_digest: None,
                config_digest: None,
                platform: Some("linux/arm64".to_owned()),
                defaults: None,
                created_unix_s: 200,
            })
            .unwrap();
        store
            .record_image(OciImageRecord {
                image_ref: "oven/bun:1.4.4-alpine".to_owned(),
                block_size: ErofsBlockSize::Kib4,
                layer_diff_ids: vec![base.record.diff_id.clone(), bun.record.diff_id.clone()],
                manifest_digest: None,
                config_digest: None,
                platform: Some("linux/arm64".to_owned()),
                defaults: None,
                created_unix_s: 300,
            })
            .unwrap();

        let plan = VmmStackPlanBuilder::new(
            &store,
            vec![
                "postgres:17-alpine".to_owned(),
                "redis:8-alpine".to_owned(),
                "oven/bun:1.4.4-alpine".to_owned(),
            ],
            ErofsBlockSize::Kib4,
        )
        .verify_erofs(true)
        .build()
        .expect("build multi-image stack plan");

        assert_eq!(plan.unique_layer_count, 4);
        assert_eq!(plan.total_layer_references, 6);
        assert_eq!(plan.deduplicated_layers_saved, 2);
        assert_eq!(
            plan.total_erofs_bytes,
            base.record.erofs_bytes
                + pg.record.erofs_bytes
                + redis.record.erofs_bytes
                + bun.record.erofs_bytes
        );
        assert_eq!(plan.deduplicated_bytes_saved, base.record.erofs_bytes * 2);

        // Shared base layer is attached ONCE at /dev/vda with reference_count == 3.
        assert_eq!(plan.disks.len(), 4);
        assert_eq!(plan.disks[0].guest_device, "/dev/vda");
        assert_eq!(plan.disks[0].diff_id, base.record.diff_id);
        assert_eq!(plan.disks[0].reference_count, 3);
        assert_eq!(plan.disks[1].guest_device, "/dev/vdb");
        assert_eq!(plan.disks[1].diff_id, pg.record.diff_id);
        assert_eq!(plan.disks[1].reference_count, 1);
        assert_eq!(plan.disks[2].guest_device, "/dev/vdc");
        assert_eq!(plan.disks[2].diff_id, redis.record.diff_id);
        assert_eq!(plan.disks[3].guest_device, "/dev/vdd");
        assert_eq!(plan.disks[3].diff_id, bun.record.diff_id);

        // Each image lists its OverlayFS devices topmost-first, sharing /dev/vda as base.
        assert_eq!(plan.images.len(), 3);
        assert_eq!(plan.images[0].image_ref, "postgres:17-alpine");
        assert_eq!(
            plan.images[0].erofs_devices,
            vec!["/dev/vdb".to_owned(), "/dev/vda".to_owned()]
        );
        assert_eq!(plan.images[1].image_ref, "redis:8-alpine");
        assert_eq!(
            plan.images[1].erofs_devices,
            vec!["/dev/vdc".to_owned(), "/dev/vda".to_owned()]
        );
        assert_eq!(plan.images[2].image_ref, "oven/bun:1.4.4-alpine");
        assert_eq!(
            plan.images[2].erofs_devices,
            vec!["/dev/vdd".to_owned(), "/dev/vda".to_owned()]
        );

        // Custom start_device_index shifts all guest devices cleanly.
        let shifted = VmmStackPlan::from_store_refs(
            &store,
            vec!["postgres:17-alpine".to_owned(), "redis:8-alpine".to_owned()],
            ErofsBlockSize::Kib4,
            2,
            false,
        )
        .expect("shifted stack plan");
        assert_eq!(shifted.disks[0].guest_device, "/dev/vdc");
        assert_eq!(
            shifted.images[0].erofs_devices,
            vec!["/dev/vdd".to_owned(), "/dev/vdc".to_owned()]
        );
        assert_eq!(
            shifted.images[1].erofs_devices,
            vec!["/dev/vde".to_owned(), "/dev/vdc".to_owned()]
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stack_plan_refuses_empty_duplicate_unknown_and_out_of_bounds_refs() {
        let root = temp_dir("stack-errors");
        let store = ErofsLayerStore::open(&root).expect("open store");

        let layer_a = build_tar(&[("a.txt", b"a")]);
        let layer_b = build_tar(&[("b.txt", b"b")]);
        let a = store
            .ingest_layer_stream(
                &layer_a[..],
                &IngestLayerRequest::with_block_size("svc:a", ErofsBlockSize::Kib4),
            )
            .unwrap();
        let b = store
            .ingest_layer_stream(
                &layer_b[..],
                &IngestLayerRequest::with_block_size("svc:b", ErofsBlockSize::Kib4),
            )
            .unwrap();
        store
            .record_image(OciImageRecord {
                image_ref: "svc:a".to_owned(),
                block_size: ErofsBlockSize::Kib4,
                layer_diff_ids: vec![a.record.diff_id],
                manifest_digest: None,
                config_digest: None,
                platform: None,
                defaults: None,
                created_unix_s: 1,
            })
            .unwrap();
        store
            .record_image(OciImageRecord {
                image_ref: "svc:b".to_owned(),
                block_size: ErofsBlockSize::Kib4,
                layer_diff_ids: vec![b.record.diff_id],
                manifest_digest: None,
                config_digest: None,
                platform: None,
                defaults: None,
                created_unix_s: 2,
            })
            .unwrap();

        // 1. Empty list.
        let err_empty = VmmStackPlanBuilder::new(&store, vec![], ErofsBlockSize::Kib4)
            .build()
            .unwrap_err();
        assert!(matches!(err_empty, StoreError::InvalidPlan { .. }));

        // 2. Empty image ref string.
        let err_blank = VmmStackPlanBuilder::new(&store, vec!["".to_owned()], ErofsBlockSize::Kib4)
            .build()
            .unwrap_err();
        assert!(matches!(err_blank, StoreError::InvalidOwnerRef { .. }));

        // 3. Duplicate image ref.
        let err_dup = VmmStackPlanBuilder::new(
            &store,
            vec!["svc:a".to_owned(), "svc:a".to_owned()],
            ErofsBlockSize::Kib4,
        )
        .build()
        .unwrap_err();
        assert!(matches!(err_dup, StoreError::InvalidPlan { .. }));

        // 4. Unknown image ref.
        let err_missing = VmmStackPlanBuilder::new(
            &store,
            vec!["svc:a".to_owned(), "svc:nonexistent".to_owned()],
            ErofsBlockSize::Kib4,
        )
        .build()
        .unwrap_err();
        assert!(matches!(err_missing, StoreError::ImageNotFound { .. }));

        // 5. Device index bounds exceeded (start=25 with 2 unique layers -> /dev/vdz + overflow).
        let err_bounds = VmmStackPlanBuilder::new(
            &store,
            vec!["svc:a".to_owned(), "svc:b".to_owned()],
            ErofsBlockSize::Kib4,
        )
        .start_device_index(25)
        .build()
        .unwrap_err();
        assert!(matches!(
            err_bounds,
            StoreError::LimitExceeded {
                limit: "max_vmm_virtio_blk_index",
                ..
            }
        ));

        let _ = fs::remove_dir_all(&root);
    }
}
