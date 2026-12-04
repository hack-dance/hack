//! `ContainerRuntime` trait decoupling container lifecycle from Docker Engine HTTP.
//!
//! This seam enables Wave 4b to transition cleanly from `dockerd` to `containerd 2.2+`
//! with the native `erofs` snapshotter, `crun`, and on-demand `buildkitd` without
//! changing upstream orchestration or the shared host EROFS layer store.

use crate::erofs::verify_erofs_header;
use crate::error::RuntimeError;
use crate::index::{format_sha256_digest, validate_sha256_digest};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Mutex;

/// Concrete container runtime implementation backing [`ContainerRuntime`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeKind {
    /// Legacy Docker Engine HTTP daemon (`dockerd`).
    Dockerd,
    /// Native `containerd 2.2+` with 16 KiB EROFS snapshotter and `crun`.
    ContainerdErofs,
}

/// Validated OCI content digest (`"sha256:<64 lowercase hex chars>"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ImageDigest(String);

impl ImageDigest {
    /// Parse and validate an OCI `"sha256:..."` image digest.
    pub fn parse(value: impl Into<String>) -> Result<Self, RuntimeError> {
        let value = value.into();
        validate_sha256_digest(&value).map_err(|e| RuntimeError::InvalidSpec {
            detail: e.to_string(),
        })?;
        Ok(Self(value))
    }

    /// Borrow the underlying `"sha256:..."` string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ImageDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ImageDigest {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Opaque runtime-assigned container identifier.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ContainerId(String);

impl ContainerId {
    /// Construct a validated non-empty container identifier.
    pub fn new(value: impl Into<String>) -> Result<Self, RuntimeError> {
        let value = value.into();
        if value.is_empty() || value.len() > 128 || value.bytes().any(|b| b < 0x20 || b == 0x7F) {
            return Err(RuntimeError::InvalidSpec {
                detail: format!("invalid container id '{value}'"),
            });
        }
        Ok(Self(value))
    }

    /// Borrow the container identifier string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ContainerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ContainerId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// A single pre-built 16 KiB-aligned EROFS layer supplied to [`ContainerRuntime::prepare_image`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErofsLayerInput {
    /// Uncompressed OCI layer `diff_id` (`"sha256:..."`).
    pub diff_id: String,
    /// Compressed OCI blob digest (`"sha256:..."`).
    pub compressed_digest: String,
    /// Absolute host path to the immutable `.erofs` image file in the shared layer store.
    pub erofs_path: PathBuf,
    /// SHA-256 digest of the `.erofs` image file.
    pub erofs_sha256: String,
    /// Exact byte size of the `.erofs` image file (16 KiB aligned).
    pub erofs_bytes: u64,
}

/// Image layer specification passed to [`ContainerRuntime::prepare_image`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageLayerSpec {
    /// Human-readable OCI image reference (e.g. `"ghcr.io/hack/node:22"`).
    pub image_ref: String,
    /// Content-addressed OCI manifest/config digest.
    pub image_digest: ImageDigest,
    /// Target OCI platform string (e.g. `"linux/arm64"`).
    pub platform: String,
    /// Ordered base-to-top pre-built EROFS layers.
    pub layers: Vec<ErofsLayerInput>,
}

/// Result of registering/preparing an image's EROFS layers with a container runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparedImage {
    /// Content-addressed OCI image digest.
    pub image_digest: ImageDigest,
    /// Image reference registered by the caller.
    pub image_ref: String,
    /// Runtime backend that prepared this image.
    pub runtime_kind: RuntimeKind,
    /// Deterministic snapshot / chain identifier derived from ordered layer `diff_id`s.
    pub snapshot_key: String,
    /// Ordered EROFS layer paths attached to this prepared image.
    pub erofs_layers: Vec<PathBuf>,
}

/// Bind or volume mount specification for a container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountSpec {
    /// Host or guest-shared source path.
    pub source: PathBuf,
    /// Absolute mount destination inside the container.
    pub target: String,
    /// Mount read-only when `true`.
    pub read_only: bool,
}

/// Container creation specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerSpec {
    /// Unique container name within the runtime scope.
    pub name: String,
    /// Digest of a previously prepared image.
    pub image_digest: ImageDigest,
    /// Entrypoint / executable command vector.
    pub command: Vec<String>,
    /// Optional command arguments.
    pub args: Vec<String>,
    /// Deterministic environment key-value map.
    pub env: BTreeMap<String, String>,
    /// Optional working directory inside the container.
    pub working_dir: Option<String>,
    /// Container filesystem mounts.
    pub mounts: Vec<MountSpec>,
    /// Arbitrary metadata labels.
    pub labels: BTreeMap<String, String>,
    /// Optional cgroup memory hard limit in bytes.
    pub memory_limit_bytes: Option<u64>,
    /// Optional cgroup CPU quota in microseconds per 100ms period.
    pub cpu_quota_micros: Option<u64>,
}

/// Observed container lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ContainerState {
    /// Created and snapshot mounted, not yet started.
    Created,
    /// Process is actively running.
    Running,
    /// Process has exited or been stopped.
    Stopped {
        /// Exit status code.
        exit_code: i32,
    },
}

/// Snapshot of container state and metadata returned by [`ContainerRuntime::inspect_container`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerInspection {
    /// Runtime-assigned container ID.
    pub id: ContainerId,
    /// Container name.
    pub name: String,
    /// Prepared image digest backing this container.
    pub image_digest: ImageDigest,
    /// Runtime backend kind.
    pub runtime_kind: RuntimeKind,
    /// Current lifecycle state.
    pub state: ContainerState,
    /// Guest PID when running.
    pub pid: Option<u32>,
    /// Container labels.
    pub labels: BTreeMap<String, String>,
    /// Ordered pre-built EROFS layer paths mounted beneath the container's overlay upperdir.
    pub erofs_layers: Vec<PathBuf>,
}

/// Command execution specification for [`ContainerRuntime::exec_container`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecSpec {
    /// Command and arguments to execute inside the running container.
    pub command: Vec<String>,
    /// Extra environment variables for the exec process.
    pub env: BTreeMap<String, String>,
    /// Optional working directory override.
    pub working_dir: Option<String>,
    /// Optional execution timeout in milliseconds.
    pub timeout_ms: Option<u64>,
}

/// Captured result of [`ContainerRuntime::exec_container`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecResult {
    /// Process exit code.
    pub exit_code: i32,
    /// Captured standard output bytes.
    pub stdout: Vec<u8>,
    /// Captured standard error bytes.
    pub stderr: Vec<u8>,
}

/// Resource utilization counters returned by [`ContainerRuntime::container_stats`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ContainerStats {
    /// Cumulative CPU time consumed in microseconds.
    pub cpu_usage_usec: u64,
    /// Current resident + page-cache memory usage in bytes.
    pub memory_current_bytes: u64,
    /// Peak observed memory usage in bytes.
    pub memory_peak_bytes: u64,
    /// Current number of active processes/threads in the container cgroup.
    pub pids_current: u64,
}

/// On-demand image build specification (targeting `buildkitd` or Docker buildx).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildSpec {
    /// Build context directory on the host.
    pub context_dir: PathBuf,
    /// Relative path to Dockerfile inside `context_dir`.
    pub dockerfile: String,
    /// Optional multi-stage build target.
    pub target: Option<String>,
    /// Output OCI image tags.
    pub tags: Vec<String>,
    /// Build arguments (`--build-arg`).
    pub build_args: BTreeMap<String, String>,
    /// Target OCI platform (e.g. `"linux/arm64"`).
    pub platform: Option<String>,
    /// Optional cache source references.
    pub cache_from: Vec<String>,
}

/// Trait decoupling container lifecycle operations from Docker Engine HTTP so Wave 4b
/// can swap in `containerd 2.2+` (`erofs` snapshotter + `crun`) and on-demand `buildkitd`.
pub trait ContainerRuntime: Send + Sync {
    /// Return which concrete runtime architecture backs this implementation.
    fn runtime_kind(&self) -> RuntimeKind;

    /// Prepare an image from pre-built 16 KiB-aligned EROFS layers.
    fn prepare_image(&self, spec: &ImageLayerSpec) -> Result<PreparedImage, RuntimeError>;

    /// Create a new container from a previously prepared image.
    fn create_container(&self, spec: &ContainerSpec) -> Result<ContainerId, RuntimeError>;

    /// Start a created or stopped container.
    fn start_container(&self, id: &ContainerId) -> Result<(), RuntimeError>;

    /// Gracefully stop a running container within `timeout_secs`.
    fn stop_container(&self, id: &ContainerId, timeout_secs: u32) -> Result<(), RuntimeError>;

    /// Remove a container. Running containers require `force == true`.
    fn remove_container(&self, id: &ContainerId, force: bool) -> Result<(), RuntimeError>;

    /// Inspect current container state, PID, labels, and attached EROFS layers.
    fn inspect_container(&self, id: &ContainerId) -> Result<ContainerInspection, RuntimeError>;

    /// Execute a command inside a running container.
    fn exec_container(&self, id: &ContainerId, spec: &ExecSpec)
    -> Result<ExecResult, RuntimeError>;

    /// Query cgroup resource statistics for a container.
    fn container_stats(&self, id: &ContainerId) -> Result<ContainerStats, RuntimeError>;

    /// Build an OCI image on demand (e.g. via `buildkitd`) and return its content digest.
    fn build_image(&self, spec: &BuildSpec) -> Result<ImageDigest, RuntimeError>;
}

/// Deterministic in-memory [`ContainerRuntime`] implementation for contract testing.
///
/// Validates real EROFS headers on [`Self::prepare_image`], enforces container lifecycle
/// invariants, and records an ordered audit log of operations.
pub struct MockContainerRuntime {
    kind: RuntimeKind,
    state: Mutex<MockRuntimeState>,
}

#[derive(Debug, Default)]
struct MockRuntimeState {
    next_container_seq: u64,
    next_pid: u32,
    images: BTreeMap<ImageDigest, PreparedImage>,
    containers: BTreeMap<ContainerId, MockContainer>,
    names: BTreeMap<String, ContainerId>,
    exec_stubs: BTreeMap<Vec<String>, ExecResult>,
    operations: Vec<String>,
}

#[derive(Debug, Clone)]
struct MockContainer {
    id: ContainerId,
    name: String,
    image_digest: ImageDigest,
    state: ContainerState,
    pid: Option<u32>,
    labels: BTreeMap<String, String>,
    erofs_layers: Vec<PathBuf>,
    stats: ContainerStats,
}

impl MockContainerRuntime {
    /// Create a new deterministic mock runtime with the given [`RuntimeKind`].
    pub fn new(kind: RuntimeKind) -> Self {
        Self {
            kind,
            state: Mutex::new(MockRuntimeState {
                next_container_seq: 1,
                next_pid: 1000,
                ..MockRuntimeState::default()
            }),
        }
    }

    /// Create a mock runtime configured as [`RuntimeKind::ContainerdErofs`].
    pub fn containerd_erofs() -> Self {
        Self::new(RuntimeKind::ContainerdErofs)
    }

    /// Register a deterministic stub result for a specific `exec_container` command vector.
    pub fn stub_exec(&self, command: Vec<String>, result: ExecResult) -> Result<(), RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "stub_exec",
            detail: "mock runtime lock poisoned".to_owned(),
        })?;
        guard.exec_stubs.insert(command, result);
        Ok(())
    }

    /// Return a snapshot of the recorded operation audit log.
    pub fn operations(&self) -> Result<Vec<String>, RuntimeError> {
        let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "operations",
            detail: "mock runtime lock poisoned".to_owned(),
        })?;
        Ok(guard.operations.clone())
    }
}

impl ContainerRuntime for MockContainerRuntime {
    fn runtime_kind(&self) -> RuntimeKind {
        self.kind
    }

    fn prepare_image(&self, spec: &ImageLayerSpec) -> Result<PreparedImage, RuntimeError> {
        if spec.image_ref.trim().is_empty() {
            return Err(RuntimeError::InvalidSpec {
                detail: "image_ref must not be empty".to_owned(),
            });
        }
        if spec.layers.is_empty() {
            return Err(RuntimeError::InvalidSpec {
                detail: "prepare_image requires at least one EROFS layer".to_owned(),
            });
        }

        let mut erofs_layers = Vec::with_capacity(spec.layers.len());

        for layer in &spec.layers {
            validate_sha256_digest(&layer.diff_id).map_err(|e| RuntimeError::InvalidSpec {
                detail: format!("invalid layer diff_id: {e}"),
            })?;
            validate_sha256_digest(&layer.erofs_sha256).map_err(|e| RuntimeError::InvalidSpec {
                detail: format!("invalid layer erofs_sha256: {e}"),
            })?;

            // Validate the real EROFS header on disk at the runtime boundary.
            let header = verify_erofs_header(&layer.erofs_path).map_err(|source| {
                RuntimeError::InvalidLayer {
                    path: layer.erofs_path.clone(),
                    source,
                }
            })?;
            if header.image_bytes != layer.erofs_bytes {
                return Err(RuntimeError::InvalidSpec {
                    detail: format!(
                        "layer {} erofs_bytes mismatch: spec={}, disk={}",
                        layer.diff_id, layer.erofs_bytes, header.image_bytes
                    ),
                });
            }

            erofs_layers.push(layer.erofs_path.clone());
        }

        let snapshot_key = compute_snapshot_key(&spec.platform, &spec.layers);

        let prepared = PreparedImage {
            image_digest: spec.image_digest.clone(),
            image_ref: spec.image_ref.clone(),
            runtime_kind: self.kind,
            snapshot_key,
            erofs_layers,
        };

        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "prepare_image",
            detail: "mock runtime lock poisoned".to_owned(),
        })?;
        guard
            .images
            .insert(spec.image_digest.clone(), prepared.clone());
        guard
            .operations
            .push(format!("prepare_image:{}", spec.image_digest));
        Ok(prepared)
    }

    fn create_container(&self, spec: &ContainerSpec) -> Result<ContainerId, RuntimeError> {
        if spec.name.trim().is_empty() {
            return Err(RuntimeError::InvalidSpec {
                detail: "container name must not be empty".to_owned(),
            });
        }
        if spec.command.is_empty() {
            return Err(RuntimeError::InvalidSpec {
                detail: "container command must not be empty".to_owned(),
            });
        }

        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "create_container",
            detail: "mock runtime lock poisoned".to_owned(),
        })?;
        if guard.names.contains_key(&spec.name) {
            return Err(RuntimeError::ContainerAlreadyExists {
                name: spec.name.clone(),
            });
        }
        let Some(prepared) = guard.images.get(&spec.image_digest).cloned() else {
            return Err(RuntimeError::ImageNotFound {
                image_digest: spec.image_digest.to_string(),
            });
        };

        let seq = guard.next_container_seq;
        guard.next_container_seq += 1;
        let id = ContainerId::new(format!("ctr-{seq:06}"))?;

        let container = MockContainer {
            id: id.clone(),
            name: spec.name.clone(),
            image_digest: spec.image_digest.clone(),
            state: ContainerState::Created,
            pid: None,
            labels: spec.labels.clone(),
            erofs_layers: prepared.erofs_layers,
            stats: ContainerStats::default(),
        };
        guard.names.insert(spec.name.clone(), id.clone());
        guard.containers.insert(id.clone(), container);
        guard.operations.push(format!("create_container:{id}"));
        Ok(id)
    }

    fn start_container(&self, id: &ContainerId) -> Result<(), RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "start_container",
            detail: "mock runtime lock poisoned".to_owned(),
        })?;
        let next_pid = guard.next_pid;
        let Some(ctr) = guard.containers.get_mut(id) else {
            return Err(RuntimeError::ContainerNotFound {
                container_id: id.to_string(),
            });
        };
        if ctr.state == ContainerState::Running {
            return Err(RuntimeError::InvalidState {
                container_id: id.to_string(),
                detail: "container is already running".to_owned(),
            });
        }
        ctr.state = ContainerState::Running;
        ctr.pid = Some(next_pid);
        ctr.stats = ContainerStats {
            cpu_usage_usec: 1_500,
            memory_current_bytes: 8 * 1024 * 1024,
            memory_peak_bytes: 8 * 1024 * 1024,
            pids_current: 1,
        };
        guard.next_pid = next_pid.saturating_add(1);
        guard.operations.push(format!("start_container:{id}"));
        Ok(())
    }

    fn stop_container(&self, id: &ContainerId, _timeout_secs: u32) -> Result<(), RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "stop_container",
            detail: "mock runtime lock poisoned".to_owned(),
        })?;
        let Some(ctr) = guard.containers.get_mut(id) else {
            return Err(RuntimeError::ContainerNotFound {
                container_id: id.to_string(),
            });
        };
        if ctr.state != ContainerState::Running {
            return Err(RuntimeError::InvalidState {
                container_id: id.to_string(),
                detail: "cannot stop a container that is not running".to_owned(),
            });
        }
        ctr.state = ContainerState::Stopped { exit_code: 0 };
        ctr.pid = None;
        ctr.stats.pids_current = 0;
        ctr.stats.memory_current_bytes = 0;
        guard.operations.push(format!("stop_container:{id}"));
        Ok(())
    }

    fn remove_container(&self, id: &ContainerId, force: bool) -> Result<(), RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "remove_container",
            detail: "mock runtime lock poisoned".to_owned(),
        })?;
        let Some(ctr) = guard.containers.get(id) else {
            return Err(RuntimeError::ContainerNotFound {
                container_id: id.to_string(),
            });
        };
        if ctr.state == ContainerState::Running && !force {
            return Err(RuntimeError::InvalidState {
                container_id: id.to_string(),
                detail: "cannot remove running container without force=true".to_owned(),
            });
        }
        let name = ctr.name.clone();
        guard.containers.remove(id);
        guard.names.remove(&name);
        guard.operations.push(format!("remove_container:{id}"));
        Ok(())
    }

    fn inspect_container(&self, id: &ContainerId) -> Result<ContainerInspection, RuntimeError> {
        let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "inspect_container",
            detail: "mock runtime lock poisoned".to_owned(),
        })?;
        let Some(ctr) = guard.containers.get(id) else {
            return Err(RuntimeError::ContainerNotFound {
                container_id: id.to_string(),
            });
        };
        Ok(ContainerInspection {
            id: ctr.id.clone(),
            name: ctr.name.clone(),
            image_digest: ctr.image_digest.clone(),
            runtime_kind: self.kind,
            state: ctr.state,
            pid: ctr.pid,
            labels: ctr.labels.clone(),
            erofs_layers: ctr.erofs_layers.clone(),
        })
    }

    fn exec_container(
        &self,
        id: &ContainerId,
        spec: &ExecSpec,
    ) -> Result<ExecResult, RuntimeError> {
        if spec.command.is_empty() {
            return Err(RuntimeError::InvalidSpec {
                detail: "exec command must not be empty".to_owned(),
            });
        }
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "exec_container",
            detail: "mock runtime lock poisoned".to_owned(),
        })?;
        let Some(ctr) = guard.containers.get_mut(id) else {
            return Err(RuntimeError::ContainerNotFound {
                container_id: id.to_string(),
            });
        };
        if ctr.state != ContainerState::Running {
            return Err(RuntimeError::InvalidState {
                container_id: id.to_string(),
                detail: "cannot exec in a container that is not running".to_owned(),
            });
        }
        ctr.stats.cpu_usage_usec = ctr.stats.cpu_usage_usec.saturating_add(500);

        let result = guard
            .exec_stubs
            .get(&spec.command)
            .cloned()
            .unwrap_or_else(|| ExecResult {
                exit_code: 0,
                stdout: format!("exec:{}\n", spec.command.join(" ")).into_bytes(),
                stderr: Vec::new(),
            });
        guard
            .operations
            .push(format!("exec_container:{id}:{}", spec.command.join(" ")));
        Ok(result)
    }

    fn container_stats(&self, id: &ContainerId) -> Result<ContainerStats, RuntimeError> {
        let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "container_stats",
            detail: "mock runtime lock poisoned".to_owned(),
        })?;
        let Some(ctr) = guard.containers.get(id) else {
            return Err(RuntimeError::ContainerNotFound {
                container_id: id.to_string(),
            });
        };
        Ok(ctr.stats)
    }

    fn build_image(&self, spec: &BuildSpec) -> Result<ImageDigest, RuntimeError> {
        if spec.dockerfile.trim().is_empty() {
            return Err(RuntimeError::InvalidSpec {
                detail: "dockerfile path must not be empty".to_owned(),
            });
        }
        let mut hasher = Sha256::new();
        hasher.update(b"hack-buildkitd-v1:");
        hasher.update(spec.context_dir.to_string_lossy().as_bytes());
        hasher.update([0u8]);
        hasher.update(spec.dockerfile.as_bytes());
        hasher.update([0u8]);
        if let Some(target) = &spec.target {
            hasher.update(target.as_bytes());
        }
        hasher.update([0u8]);
        if let Some(platform) = &spec.platform {
            hasher.update(platform.as_bytes());
        }
        for (k, v) in &spec.build_args {
            hasher.update(k.as_bytes());
            hasher.update(b"=");
            hasher.update(v.as_bytes());
            hasher.update([0u8]);
        }
        for tag in &spec.tags {
            hasher.update(tag.as_bytes());
            hasher.update([0u8]);
        }
        let digest = ImageDigest::parse(format_sha256_digest(&hasher.finalize()))?;

        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "build_image",
            detail: "mock runtime lock poisoned".to_owned(),
        })?;
        guard.operations.push(format!("build_image:{digest}"));
        Ok(digest)
    }
}

/// Derive a deterministic EROFS snapshot chain identifier from `(platform, ordered layers)`.
pub(crate) fn compute_snapshot_key(platform: &str, layers: &[ErofsLayerInput]) -> String {
    let mut chain_hasher = Sha256::new();
    chain_hasher.update(platform.as_bytes());
    for layer in layers {
        chain_hasher.update(layer.diff_id.as_bytes());
        chain_hasher.update(layer.erofs_sha256.as_bytes());
    }
    let formatted = format_sha256_digest(&chain_hasher.finalize());
    let short_hex = formatted.get(7..23).unwrap_or(formatted.as_str());
    format!("erofs-snap-{short_hex}")
}
