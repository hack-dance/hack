//! Shared host content-addressed OCI + 16 KiB-aligned EROFS layer store and
//! [`ContainerRuntime`] lifecycle seam.
//!
//! ## Modules
//! - [`erofs`]: Pure-Rust 16 KiB-aligned (`blkszbits = 14`) EROFS v1 builder, reader,
//!   and verifier with Castagnoli CRC32C superblock checksums and overlayfs whiteout mapping.
//! - [`index`]: Crash-safe atomic `index.json` persistence and digest validation.
//! - [`store`]: Shared host content-addressed store (`$HACK_STATE_ROOT/shared/erofs/`)
//!   featuring single-pass streaming gzip/zstd/plain tar ingestion, deduplication by `diff_id`,
//!   reference counting, and crash-safe GC.
//! - [`runtime`]: Typed `ContainerRuntime` trait decoupling container orchestration from
//!   `dockerd` in preparation for `containerd 2.2+` (`erofs` snapshotter + `crun`), plus a
//!   deterministic [`runtime::MockContainerRuntime`] for contract testing.
//! - [`error`]: Contextual, inspectable [`error::StoreError`] and [`error::RuntimeError`] types.

pub mod erofs;
pub mod error;
pub mod index;
pub mod runtime;
pub mod store;

pub use erofs::{
    EROFS_BLKSZBITS_16K, EROFS_BLOCK_SIZE, EROFS_FEATURE_COMPAT_SB_CHKSUM, EROFS_SUPER_MAGIC_V1,
    EROFS_SUPER_OFFSET, EROFS_SUPER_SIZE, ErofsBuildLimits, ErofsBuildOptions, ErofsBuildReport,
    ErofsDirEntry, ErofsHeaderInfo, ErofsStreamWriter, ErofsSummary, ErofsTreeBuilder,
    WhiteoutMode, build_erofs_from_tar_reader, erofs_crc32c, list_erofs_dir, read_erofs_file,
    sanitize_tar_path, verify_erofs_header, verify_erofs_image,
};
pub use error::{RuntimeError, StoreError};
pub use index::{
    LAYER_INDEX_SCHEMA_VERSION, LayerIndex, LayerRecord, format_sha256_digest, validate_owner_ref,
    validate_sha256_digest,
};
pub use runtime::{
    BuildSpec, ContainerId, ContainerInspection, ContainerRuntime, ContainerSpec, ContainerState,
    ContainerStats, ErofsLayerInput, ExecResult, ExecSpec, ImageDigest, ImageLayerSpec,
    MockContainerRuntime, MountSpec, PreparedImage, RuntimeKind,
};
pub use store::{
    ErofsLayerStore, GcReport, IngestLayerRequest, IngestLayerResult, LayerCompression,
};
