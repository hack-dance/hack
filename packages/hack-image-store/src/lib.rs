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
//!   `(diff_id, block_size)`, reference counting, read-only inspection, and crash-safe GC.
//! - [`containerd`]: Deterministic `containerd 2.2+` EROFS snapshotter + `crun` OCI 1.1
//!   `config.json` planner producing read-only `virtio-blk` / fscache mounts, topmost-first
//!   `overlayfs` mount specs, and least-privilege non-root container specs.
//! - [`runtime`]: Typed `ContainerRuntime` trait decoupling container orchestration from
//!   `dockerd`, plus a deterministic [`runtime::MockContainerRuntime`] for contract testing.
//! - [`error`]: Contextual, inspectable [`error::StoreError`] and [`error::RuntimeError`] types.

pub mod containerd;
pub mod erofs;
pub mod error;
pub mod index;
pub mod runtime;
pub mod store;

pub use containerd::{
    ContainerdErofsPlan, ContainerdPlanOptions, DEFAULT_CONTAINER_PATH, DEFAULT_CPU_PERIOD_MICROS,
    DEFAULT_GUEST_BUNDLE_ROOT, DEFAULT_GUEST_EROFS_ROOT, DEFAULT_GUEST_OVERLAY_ROOT,
    DEFAULT_NON_ROOT_GID, DEFAULT_NON_ROOT_UID, ErofsMountMode, ErofsMountSource, GuestErofsMount,
    MAX_PLAN_ARGS, MAX_PLAN_ENV, MAX_PLAN_LAYERS, MAX_PLAN_MOUNTS, MAX_PLAN_RLIMITS,
    OCI_RUNTIME_SPEC_VERSION, OciCapabilities, OciCpuResources, OciLinux, OciLinuxResources,
    OciMemoryResources, OciMount, OciNamespace, OciProcess, OciRlimit, OciRoot, OciRuntimeSpec,
    OciUser, OverlayfsMountSpec, VirtioBlkAttachment, virtio_blk_device_path,
};
pub use erofs::{
    EROFS_BLKSZBITS_4K, EROFS_BLKSZBITS_16K, EROFS_BLOCK_SIZE, EROFS_BLOCK_SIZE_4K,
    EROFS_BLOCK_SIZE_16K, EROFS_FEATURE_COMPAT_SB_CHKSUM, EROFS_SUPER_MAGIC_V1, EROFS_SUPER_OFFSET,
    EROFS_SUPER_SIZE, ErofsBlockSize, ErofsBuildLimits, ErofsBuildOptions, ErofsBuildReport,
    ErofsDirEntry, ErofsHeaderInfo, ErofsStreamWriter, ErofsSummary, ErofsTreeBuilder,
    WhiteoutMode, build_erofs_from_tar_reader, erofs_crc32c, format_erofs_uuid, list_erofs_dir,
    read_erofs_file, sanitize_tar_path, verify_erofs_header, verify_erofs_header_with_block_size,
    verify_erofs_image,
};
pub use error::{RuntimeError, StoreError};
pub use index::{
    LAYER_INDEX_SCHEMA_VERSION, LAYER_INDEX_SCHEMA_VERSION_V1, LayerIndex, LayerRecord,
    format_sha256_digest, is_valid_sha256_hex, layer_index_key, parse_blob_filename,
    validate_owner_ref, validate_sha256_digest,
};
pub use runtime::{
    BuildSpec, ContainerId, ContainerInspection, ContainerRuntime, ContainerSpec, ContainerState,
    ContainerStats, ErofsLayerInput, ExecResult, ExecSpec, ImageDigest, ImageLayerSpec,
    MockContainerRuntime, MountSpec, PreparedImage, RuntimeKind,
};
pub use store::{
    ErofsLayerStore, GcReport, IngestLayerRequest, IngestLayerResult, InspectedLayer,
    LayerCompression, StoreInspection,
};
