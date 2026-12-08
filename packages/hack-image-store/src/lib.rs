//! Shared host content-addressed OCI + dual 4 KiB / 16 KiB EROFS layer store,
//! `containerd 2.2+` / `crun` OCI 1.1 mount planner, and [`ContainerRuntime`] lifecycle seam.
//!
//! ## Modules
//! - [`erofs`]: Pure-Rust 4 KiB (`blkszbits = 12`) and 16 KiB (`blkszbits = 14`) EROFS v1
//!   builder, reader, and verifier with Castagnoli CRC32C superblock checksums and overlayfs
//!   whiteout mapping.
//! - [`index`]: Crash-safe atomic `index.json` persistence (schema v2 keyed by
//!   `(diff_id, block_size)` with transparent v1 migration) and digest validation.
//! - [`store`]: Shared host content-addressed store (`$HACK_STATE_ROOT/shared/erofs/`)
//!   featuring single-pass streaming gzip/zstd/plain tar ingestion, deduplication per
//!   `(diff_id, block_size)`, reference counting, and read-only inspection.
//! - [`gc`]: Pinned-safe, crash-safe garbage collection with optional byte budget,
//!   deterministic oldest-first eviction, shared-layer preservation, orphan cleanup, and
//!   dry-run projection.
//! - [`containerd`]: Deterministic `containerd 2.2+` EROFS snapshotter + `crun` OCI 1.1
//!   `config.json` planner producing read-only `virtio-blk` / fscache mounts, topmost-first
//!   `overlayfs` mount specs, and least-privilege non-root container specs.
//! - [`oci_manifest`]: OCI Image Manifest v1 / Docker V2 Schema 2 + OCI Image Config parser
//!   and 4× parallel multi-layer OCI layout & archive tarball ingestion into
//!   [`store::ErofsLayerStore`].
//! - [`containerd_runtime`]: Concrete [`containerd_runtime::ContainerdErofsRuntime`]
//!   implementing [`ContainerRuntime`] over [`store::ErofsLayerStore`],
//!   [`containerd::ContainerdErofsPlan`], and an injectable
//!   [`containerd_runtime::GuestRuntimeTransport`].
//! - [`runtime`]: Typed `ContainerRuntime` trait decoupling container orchestration from
//!   `dockerd`, plus a deterministic [`runtime::MockContainerRuntime`] for contract testing.
//! - [`vmm_plan`]: Deterministic single-image and deduplicated multi-image EROFS rootfs
//!   planners for `hack-vmm` emitting verified read-only `virtio-blk` disk attachments and
//!   topmost-first OverlayFS `lowerdir` device order.
//! - [`error`]: Contextual, inspectable [`error::StoreError`] and [`error::RuntimeError`] types.

pub mod containerd;
pub mod containerd_runtime;
pub mod erofs;
pub mod error;
pub mod gc;
pub mod index;
pub mod oci_manifest;
pub mod runtime;
pub mod store;
pub mod vmm_plan;

pub use containerd::{
    ContainerdErofsPlan, ContainerdPlanOptions, DEFAULT_CONTAINER_PATH, DEFAULT_CPU_PERIOD_MICROS,
    DEFAULT_GUEST_BUNDLE_ROOT, DEFAULT_GUEST_EROFS_ROOT, DEFAULT_GUEST_OVERLAY_ROOT,
    DEFAULT_NON_ROOT_GID, DEFAULT_NON_ROOT_UID, ErofsMountMode, ErofsMountSource, GuestErofsMount,
    MAX_PLAN_ARGS, MAX_PLAN_ENV, MAX_PLAN_LAYERS, MAX_PLAN_MOUNTS, MAX_PLAN_RLIMITS,
    OCI_RUNTIME_SPEC_VERSION, OciCapabilities, OciCpuResources, OciLinux, OciLinuxResources,
    OciMemoryResources, OciMount, OciNamespace, OciProcess, OciRlimit, OciRoot, OciRuntimeSpec,
    OciUser, OverlayfsMountSpec, VirtioBlkAttachment, virtio_blk_device_path,
};
pub use containerd_runtime::{
    ContainerdErofsRuntime, GuestContainerStatus, GuestRuntimeTransport, InMemoryGuestTransport,
};
pub use erofs::{
    DEFAULT_MAX_DECODED_TAR_BYTES, DEFAULT_MAX_EROFS_OUTPUT_BYTES, DEFAULT_MAX_INLINE_XATTR_BYTES,
    DEFAULT_MAX_READ_DIR_BYTES, DEFAULT_MAX_READ_DIR_ENTRIES, DEFAULT_MAX_READ_FILE_BYTES,
    DEFAULT_MAX_TAR_EXTENSION_BYTES, DEFAULT_MAX_VERIFY_DIR_DEPTH, DEFAULT_MAX_VERIFY_INODES,
    EROFS_BLKSZBITS_4K, EROFS_BLKSZBITS_16K, EROFS_BLOCK_SIZE, EROFS_BLOCK_SIZE_4K,
    EROFS_BLOCK_SIZE_16K, EROFS_FEATURE_COMPAT_SB_CHKSUM, EROFS_SUPER_MAGIC_V1, EROFS_SUPER_OFFSET,
    EROFS_SUPER_SIZE, ErofsBlockSize, ErofsBuildLimits, ErofsBuildOptions, ErofsBuildReport,
    ErofsDirEntry, ErofsHeaderInfo, ErofsReadLimits, ErofsStreamWriter, ErofsSummary,
    ErofsTreeBuilder, WhiteoutMode, build_erofs_from_tar_reader, erofs_crc32c, format_erofs_uuid,
    list_erofs_dir, list_erofs_dir_with_limits, read_erofs_file, read_erofs_file_with_limits,
    sanitize_tar_path, verify_erofs_header, verify_erofs_header_with_block_size,
    verify_erofs_image, verify_erofs_image_with_limits,
};
pub use error::{RuntimeError, StoreError};
pub use gc::{GcOptions, GcReport};
pub use index::{
    LAYER_INDEX_SCHEMA_VERSION, LAYER_INDEX_SCHEMA_VERSION_V1, LayerIndex, LayerRecord,
    OciImageRecord, format_sha256_digest, image_index_key, is_valid_sha256_hex, layer_index_key,
    parse_blob_filename, validate_owner_ref, validate_sha256_digest,
};
pub use oci_manifest::{
    DEFAULT_MAX_OCI_ARCHIVE_BYTES, DOCKER_IMAGE_CONFIG_MEDIA_TYPE,
    DOCKER_LAYER_TAR_GZIP_MEDIA_TYPE, DOCKER_MANIFEST_LIST_V2_MEDIA_TYPE,
    DOCKER_MANIFEST_V2_MEDIA_TYPE, IngestedOciImage, IngestedOciLayer, MAX_LAYER_CONCURRENCY,
    MAX_OCI_ARCHIVE_ENTRIES, MAX_OCI_JSON_BYTES, MAX_OCI_LAYERS, MAX_OCI_LAYERS_HARD_CAP,
    OCI_IMAGE_CONFIG_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MANIFEST_MEDIA_TYPE,
    OCI_LAYER_TAR_GZIP_MEDIA_TYPE, OCI_LAYER_TAR_MEDIA_TYPE, OCI_LAYER_TAR_ZSTD_MEDIA_TYPE,
    OciContainerConfig, OciDescriptor, OciImageConfig, OciImageDefaults, OciImageIndex,
    OciImageManifest, OciIngestOptions, OciLayoutMarker, OciPlatform, OciRootfs,
    compression_for_layer_media_type, ingest_oci_archive_tar, ingest_oci_layout,
    parse_oci_image_config, parse_oci_image_index, parse_oci_manifest,
};
pub use runtime::{
    BuildSpec, ContainerId, ContainerInspection, ContainerRuntime, ContainerSpec, ContainerState,
    ContainerStats, ErofsLayerInput, ExecResult, ExecSpec, ImageDigest, ImageLayerSpec,
    MockContainerRuntime, MountSpec, PreparedImage, RuntimeKind,
};
pub use store::{
    ErofsLayerStore, IngestLayerRequest, IngestLayerResult, InspectedLayer, LayerCompression,
    StoreInspection, StoreTransaction,
};
pub use vmm_plan::{
    MAX_VMM_ROOTFS_LAYERS, VMM_DISK_FORMAT_RAW, VmmDiskAttachment, VmmDiskSpec,
    VmmOverlayLayerEntry, VmmRootfsPlan, VmmRootfsPlanBuilder, VmmStackImagePlan, VmmStackPlan,
    VmmStackPlanBuilder, vmm_virtio_blk_device_path,
};
