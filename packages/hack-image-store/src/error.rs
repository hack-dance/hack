//! Structured, inspectable error types for the EROFS builder, layer store, and container runtime.

use std::fmt;
use std::io;
use std::path::PathBuf;

/// Errors produced by EROFS image construction, verification, and the content-addressed store.
#[derive(Debug)]
pub enum StoreError {
    /// An underlying filesystem or stream I/O failure with operation context.
    Io {
        /// Human-readable description of the operation that failed.
        context: String,
        /// Optional path associated with the failure.
        path: Option<PathBuf>,
        /// Underlying OS/stream error.
        source: io::Error,
    },
    /// A digest string did not match `"sha256:<64 lowercase hex chars>"`.
    InvalidDigest {
        /// The offending digest value.
        value: String,
    },
    /// An owner reference identifier was empty or contained disallowed control characters.
    InvalidOwnerRef {
        /// The offending reference value.
        value: String,
    },
    /// A tar entry path or hardlink target failed strict sanitization.
    UnsafeTarPath {
        /// Raw path string from the tar entry.
        raw_path: String,
        /// Specific reason the path was rejected.
        reason: String,
    },
    /// Input stream or filesystem tree exceeded a configured safety bound.
    LimitExceeded {
        /// Name of the exceeded limit (e.g. `max_entries`, `max_total_unpacked_bytes`).
        limit: &'static str,
        /// Configured ceiling.
        max: u64,
        /// Observed value that breached the ceiling.
        actual: u64,
    },
    /// A compressed or uncompressed stream failed to decode.
    Decompression {
        /// Compression codec name (`gzip`, `zstd`, or `tar`).
        codec: &'static str,
        /// Contextual failure detail.
        detail: String,
    },
    /// Expected digest did not match the digest computed during single-pass streaming.
    DigestMismatch {
        /// Which digest mismatched (`compressed_digest` or `diff_id`).
        kind: &'static str,
        /// Expected `"sha256:..."` digest.
        expected: String,
        /// Computed `"sha256:..."` digest.
        actual: String,
    },
    /// An EROFS image failed structural, alignment, checksum, or directory traversal validation.
    InvalidErofs {
        /// Optional image path.
        path: Option<PathBuf>,
        /// Specific integrity failure description.
        detail: String,
    },
    /// Persisted store index could not be parsed or failed schema validation.
    CorruptIndex {
        /// Path to the index file.
        path: PathBuf,
        /// Validation or deserialization detail.
        detail: String,
    },
    /// Requested layer `diff_id` does not exist in the store.
    LayerNotFound {
        /// Missing `diff_id`.
        diff_id: String,
    },
    /// Requested image reference does not exist in the store for the target block size.
    ImageNotFound {
        /// Missing image reference.
        image_ref: String,
        /// Target EROFS block size label (`"4k"` or `"16k"`).
        block_size: &'static str,
    },
    /// Requested VMM rootfs plan failed validation (e.g. empty layers, ambiguous ref, bounds).
    InvalidPlan {
        /// Specific plan validation failure detail.
        detail: String,
    },
    /// Requested path inside an EROFS image was not found or had an unexpected entry type.
    EntryNotFound {
        /// Normalized path inside the EROFS image.
        entry_path: String,
    },
    /// An OCI image layout, manifest, or image config failed validation or parsing.
    InvalidManifest {
        /// Optional path to the offending layout/manifest/config file.
        path: Option<PathBuf>,
        /// Specific validation or parse failure detail.
        detail: String,
    },
    /// Internal mutex was poisoned by a panic on another thread.
    LockPoisoned,
}

impl StoreError {
    /// Construct a contextual I/O error.
    pub(crate) fn io(context: impl Into<String>, path: Option<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            context: context.into(),
            path,
            source,
        }
    }

    /// Construct a structural EROFS validation error.
    pub(crate) fn invalid_erofs(path: Option<PathBuf>, detail: impl Into<String>) -> Self {
        Self::InvalidErofs {
            path,
            detail: detail.into(),
        }
    }

    /// Construct an OCI layout/manifest/config validation error.
    pub(crate) fn invalid_manifest(path: Option<PathBuf>, detail: impl Into<String>) -> Self {
        Self::InvalidManifest {
            path,
            detail: detail.into(),
        }
    }

    /// Construct a VMM rootfs plan validation error.
    pub(crate) fn invalid_plan(detail: impl Into<String>) -> Self {
        Self::InvalidPlan {
            detail: detail.into(),
        }
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io {
                context,
                path: Some(path),
                source,
            } => write!(f, "{context} ({}): {source}", path.display()),
            Self::Io {
                context,
                path: None,
                source,
            } => write!(f, "{context}: {source}"),
            Self::InvalidDigest { value } => {
                write!(
                    f,
                    "invalid sha256 digest '{value}': expected 'sha256:<64 lowercase hex chars>'"
                )
            }
            Self::InvalidOwnerRef { value } => {
                write!(f, "invalid owner reference '{value}'")
            }
            Self::UnsafeTarPath { raw_path, reason } => {
                write!(f, "rejected tar path '{raw_path}': {reason}")
            }
            Self::LimitExceeded { limit, max, actual } => {
                write!(f, "limit '{limit}' exceeded: observed {actual}, max {max}")
            }
            Self::Decompression { codec, detail } => {
                write!(f, "{codec} decompression failed: {detail}")
            }
            Self::DigestMismatch {
                kind,
                expected,
                actual,
            } => write!(f, "{kind} mismatch: expected {expected}, computed {actual}"),
            Self::InvalidErofs {
                path: Some(path),
                detail,
            } => write!(f, "invalid EROFS image ({}): {detail}", path.display()),
            Self::InvalidErofs { path: None, detail } => {
                write!(f, "invalid EROFS image: {detail}")
            }
            Self::CorruptIndex { path, detail } => {
                write!(f, "corrupt layer index ({}): {detail}", path.display())
            }
            Self::LayerNotFound { diff_id } => {
                write!(f, "layer '{diff_id}' not found in EROFS store")
            }
            Self::ImageNotFound {
                image_ref,
                block_size,
            } => {
                write!(
                    f,
                    "image '{image_ref}' (block_size={block_size}) not found in EROFS store"
                )
            }
            Self::InvalidPlan { detail } => {
                write!(f, "invalid VMM rootfs plan: {detail}")
            }
            Self::EntryNotFound { entry_path } => {
                write!(f, "entry '{entry_path}' not found in EROFS image")
            }
            Self::InvalidManifest {
                path: Some(path),
                detail,
            } => write!(f, "invalid OCI manifest ({}): {detail}", path.display()),
            Self::InvalidManifest { path: None, detail } => {
                write!(f, "invalid OCI manifest: {detail}")
            }
            Self::LockPoisoned => write!(f, "store internal lock poisoned"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Errors produced by [`crate::runtime::ContainerRuntime`] implementations.
#[derive(Debug)]
pub enum RuntimeError {
    /// Invalid specification supplied by the caller.
    InvalidSpec {
        /// Field or constraint that failed validation.
        detail: String,
    },
    /// Referenced image digest has not been prepared in the runtime.
    ImageNotFound {
        /// Missing image digest.
        image_digest: String,
    },
    /// Referenced container ID does not exist.
    ContainerNotFound {
        /// Missing container identifier.
        container_id: String,
    },
    /// A container with the requested name already exists.
    ContainerAlreadyExists {
        /// Conflicting container name.
        name: String,
    },
    /// Requested lifecycle transition is illegal for the container's current state.
    InvalidState {
        /// Container identifier.
        container_id: String,
        /// Explanation of the invalid transition.
        detail: String,
    },
    /// An EROFS layer supplied to `prepare_image` failed validation.
    InvalidLayer {
        /// Path to the invalid EROFS layer.
        path: PathBuf,
        /// Underlying store error.
        source: StoreError,
    },
    /// Underlying runtime backend failure.
    Backend {
        /// Operation name.
        operation: &'static str,
        /// Contextual failure detail.
        detail: String,
    },
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec { detail } => write!(f, "invalid runtime spec: {detail}"),
            Self::ImageNotFound { image_digest } => {
                write!(f, "prepared image '{image_digest}' not found")
            }
            Self::ContainerNotFound { container_id } => {
                write!(f, "container '{container_id}' not found")
            }
            Self::ContainerAlreadyExists { name } => {
                write!(f, "container named '{name}' already exists")
            }
            Self::InvalidState {
                container_id,
                detail,
            } => write!(f, "container '{container_id}' invalid state: {detail}"),
            Self::InvalidLayer { path, source } => {
                write!(f, "invalid EROFS layer ({}): {source}", path.display())
            }
            Self::Backend { operation, detail } => {
                write!(f, "runtime backend '{operation}' failed: {detail}")
            }
        }
    }
}

impl std::error::Error for RuntimeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidLayer { source, .. } => Some(source),
            _ => None,
        }
    }
}
