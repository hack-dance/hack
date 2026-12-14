//! `ContainerdErofsRuntime` implementing [`ContainerRuntime`] over [`ErofsLayerStore`],
//! [`ContainerdErofsPlan`], and an injectable [`GuestRuntimeTransport`].
//!
//! This module completes the host-to-guest container execution seam so Wave 4b can wire
//! either `hack-vm-agent` v2 (`vsock`) or `containerd 2.2+` gRPC into
//! [`GuestRuntimeTransport`] without rewriting EROFS verification, store reference
//! pinning, overlayfs lowerdir ordering, or OCI 1.1 `crun` spec generation.
//!
//! ## Store Reference Pinning & Cleanup
//! - [`ContainerdErofsRuntime::prepare_image`] verifies every layer's on-disk EROFS header
//!   and checks `block_size <= plan_options.guest_page_size` before pinning
//!   `runtime:image:<image_digest>` in [`ErofsLayerStore`].
//! - [`ContainerdErofsRuntime::create_container`] pins `runtime:container:<container_id>`
//!   in [`ErofsLayerStore`], builds a verified [`ContainerdErofsPlan`], and executes
//!   `mount_erofs_layers` -> `setup_overlay` -> `create_crun_container` on the transport,
//!   rolling back overlay and store pins on any failure.
//! - [`ContainerdErofsRuntime::remove_container`] removes the `crun` container, tears down
//!   the per-container `overlayfs`, and releases `runtime:container:<container_id>`.
//! - [`ContainerdErofsRuntime::release_image`] unpins `runtime:image:<image_digest>` once
//!   no active containers reference that image so [`ErofsLayerStore::gc_unreferenced`] can
//!   reclaim unreferenced EROFS blobs cleanly.

use crate::containerd::{
    ContainerdErofsPlan, ContainerdPlanOptions, ErofsMountSource, GuestErofsMount, MAX_PLAN_LAYERS,
    OverlayfsMountSpec, VirtioBlkAttachment, virtio_blk_device_path,
};
use crate::erofs::ErofsBlockSize;
use crate::error::{RuntimeError, StoreError};
use crate::index::{format_sha256_digest, validate_sha256_digest};
use crate::runtime::{
    BuildSpec, ContainerId, ContainerInspection, ContainerRuntime, ContainerSpec, ContainerState,
    ContainerStats, ErofsLayerInput, ExecResult, ExecSpec, ImageDigest, ImageLayerSpec,
    PreparedImage, RuntimeKind, compute_snapshot_key,
};
use crate::store::ErofsLayerStore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Live guest container process state reported by [`GuestRuntimeTransport::inspect_crun_container`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestContainerStatus {
    /// Current container lifecycle state observed inside the guest.
    pub state: ContainerState,
    /// Guest PID of the container init process when running.
    pub pid: Option<u32>,
}

/// Injectable guest transport bridging [`ContainerdErofsRuntime`] to `hack-vm-agent` v2
/// (`vsock`) or `containerd 2.2+` gRPC.
pub trait GuestRuntimeTransport: Send + Sync {
    /// Attach/mount immutable read-only EROFS layers inside the guest VM.
    fn mount_erofs_layers(
        &self,
        attachments: &[VirtioBlkAttachment],
        mounts: &[GuestErofsMount],
    ) -> Result<(), RuntimeError>;

    /// Unmount read-only EROFS layers and detach their `virtio-blk` devices inside the guest VM.
    ///
    /// Implementations should treat already-unmounted or already-detached layers as a no-op
    /// so partial cleanup can be retried idempotently.
    fn unmount_erofs_layers(
        &self,
        attachments: &[VirtioBlkAttachment],
        mounts: &[GuestErofsMount],
    ) -> Result<(), RuntimeError>;

    /// Create writable `upper`/`work`/`merged` directories and mount `overlayfs` inside the guest.
    fn setup_overlay(
        &self,
        container_id: &ContainerId,
        overlay: &OverlayfsMountSpec,
    ) -> Result<(), RuntimeError>;

    /// Materialize the OCI 1.1 `config.json` bundle and execute `crun create`.
    fn create_crun_container(&self, plan: &ContainerdErofsPlan) -> Result<(), RuntimeError>;

    /// Execute `crun start` for `container_id` and return the guest container PID.
    fn start_crun_container(&self, container_id: &ContainerId) -> Result<u32, RuntimeError>;

    /// Stop a running `crun` container within `timeout_secs` and return its exit code.
    fn stop_crun_container(
        &self,
        container_id: &ContainerId,
        timeout_secs: u32,
    ) -> Result<i32, RuntimeError>;

    /// Remove the `crun` container state and bundle directory (`crun delete [--force]`).
    fn remove_crun_container(
        &self,
        container_id: &ContainerId,
        force: bool,
    ) -> Result<(), RuntimeError>;

    /// Query live `crun` container state and guest PID.
    fn inspect_crun_container(
        &self,
        container_id: &ContainerId,
    ) -> Result<GuestContainerStatus, RuntimeError>;

    /// Execute a command inside a running `crun` container (`crun exec`).
    fn exec_crun_container(
        &self,
        container_id: &ContainerId,
        spec: &ExecSpec,
    ) -> Result<ExecResult, RuntimeError>;

    /// Read cgroup v2 CPU/memory/PID statistics for `container_id`.
    fn stats_crun_container(
        &self,
        container_id: &ContainerId,
    ) -> Result<ContainerStats, RuntimeError>;

    /// Unmount `overlayfs` and remove the per-container writable upper/work directories.
    ///
    /// Implementations should treat an already-torn-down overlay as a no-op so partial
    /// cleanup can be retried idempotently.
    fn teardown_overlay(
        &self,
        container_id: &ContainerId,
        overlay: &OverlayfsMountSpec,
    ) -> Result<(), RuntimeError>;

    /// Invoke on-demand `buildkitd` to build an OCI image and return its content digest.
    fn run_buildkit(&self, spec: &BuildSpec) -> Result<ImageDigest, RuntimeError>;
}

/// Native `containerd 2.2+` EROFS + `crun` implementation of [`ContainerRuntime`].
///
/// Enforces Linux `erofs` page-size compatibility (`block_size <= guest_page_size`),
/// resolves and cryptographically verifies canonical layer blobs directly from
/// [`ErofsLayerStore`], tracks guest lower-layer mount ownership and unique `virtio-blk`
/// device slots, serializes image prepare/release and per-container lifecycle transitions,
/// and delegates guest operations to `T`.
pub struct ContainerdErofsRuntime<T: GuestRuntimeTransport> {
    store: Arc<ErofsLayerStore>,
    transport: T,
    plan_options: ContainerdPlanOptions,
    /// Serializes `prepare_image` and `release_image` operations.
    /// Lock ordering: `image_ops_lock` -> `per-container lifecycle_lock` -> `layer_ops_lock` -> `state`.
    image_ops_lock: Mutex<()>,
    /// Serializes guest lower-layer mount/unmount operations against `active_layer_mounts`.
    layer_ops_lock: Mutex<()>,
    state: Mutex<RuntimeRegistry>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct LayerMountKey {
    mount_point: String,
    erofs_sha256: String,
    block_size: ErofsBlockSize,
}

#[derive(Debug, Clone)]
struct ActiveLayerMount {
    slot_index: Option<usize>,
    attachment: Option<VirtioBlkAttachment>,
    mount: GuestErofsMount,
    holders: BTreeSet<ContainerId>,
    /// False when mount/unmount rollback failed and the guest mount state is unverified;
    /// reserves the mountpoint and `virtio-blk` slot until cleanup succeeds without allowing reuse.
    reusable: bool,
}

#[derive(Debug, Default)]
struct RuntimeRegistry {
    next_container_seq: u64,
    next_image_gen: u64,
    images: BTreeMap<ImageDigest, PreparedImageRecord>,
    /// Count of in-flight `create_container` calls referencing each image digest
    /// before their container record is committed into `containers`.
    in_flight_image_creates: BTreeMap<ImageDigest, usize>,
    containers: BTreeMap<ContainerId, ManagedContainer>,
    names: BTreeMap<String, ContainerId>,
    reserved_names: BTreeSet<String>,
    /// Active guest EROFS lowerdir mounts keyed by exact `(mount_point, erofs_sha256, block_size)`.
    active_layer_mounts: BTreeMap<LayerMountKey, ActiveLayerMount>,
    /// Guest `virtio-blk` slot indices currently assigned to mounted EROFS lower layers.
    used_blk_slots: BTreeSet<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreparedImageLayer {
    diff_id: String,
    block_size: ErofsBlockSize,
    erofs_sha256: String,
    erofs_bytes: u64,
}

#[derive(Debug, Clone)]
struct PreparedImageRecord {
    prepared: PreparedImage,
    layers: Vec<PreparedImageLayer>,
    image_owner_ref: String,
    releasing: bool,
}

#[derive(Debug, Clone, Default)]
struct ContainerCleanupProgress {
    removing: bool,
    crun_deleted: bool,
    overlay_torn_down: bool,
    layers_unmounted: bool,
    store_refs_released: bool,
}

#[derive(Debug, Clone)]
struct ManagedContainer {
    id: ContainerId,
    name: String,
    image_digest: ImageDigest,
    state: ContainerState,
    pid: Option<u32>,
    labels: BTreeMap<String, String>,
    plan: ContainerdErofsPlan,
    layer_keys: Vec<LayerMountKey>,
    container_owner_ref: String,
    lifecycle_lock: Arc<Mutex<()>>,
    cleanup: ContainerCleanupProgress,
}

struct InFlightCreateGuard<'a> {
    state: &'a Mutex<RuntimeRegistry>,
    image_digest: ImageDigest,
}

impl Drop for InFlightCreateGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.lock()
            && let Some(count) = guard.in_flight_image_creates.get_mut(&self.image_digest)
        {
            *count = count.saturating_sub(1);
            if *count == 0 {
                guard.in_flight_image_creates.remove(&self.image_digest);
            }
        }
    }
}

impl<T: GuestRuntimeTransport> ContainerdErofsRuntime<T> {
    /// Create a new [`ContainerdErofsRuntime`] bound to `store`, `transport`, and `plan_options`.
    pub fn new(
        store: Arc<ErofsLayerStore>,
        transport: T,
        plan_options: ContainerdPlanOptions,
    ) -> Self {
        Self {
            store,
            transport,
            plan_options,
            image_ops_lock: Mutex::new(()),
            layer_ops_lock: Mutex::new(()),
            state: Mutex::new(RuntimeRegistry {
                next_container_seq: 1,
                next_image_gen: 1,
                ..RuntimeRegistry::default()
            }),
        }
    }

    /// Borrow the underlying shared [`ErofsLayerStore`].
    pub fn store(&self) -> &Arc<ErofsLayerStore> {
        &self.store
    }

    /// Borrow the underlying [`GuestRuntimeTransport`].
    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Borrow the configured [`ContainerdPlanOptions`] (including `guest_page_size`).
    pub fn plan_options(&self) -> &ContainerdPlanOptions {
        &self.plan_options
    }

    /// Return the verified [`ContainerdErofsPlan`] generated for an active container.
    pub fn container_plan(&self, id: &ContainerId) -> Result<ContainerdErofsPlan, RuntimeError> {
        let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "container_plan",
            detail: "containerd runtime state lock poisoned".to_owned(),
        })?;
        guard
            .containers
            .get(id)
            .map(|c| c.plan.clone())
            .ok_or_else(|| RuntimeError::ContainerNotFound {
                container_id: id.to_string(),
            })
    }

    /// List container IDs currently awaiting retryable cleanup (for example after a partial
    /// creation rollback or failed `remove_container` teardown).
    ///
    /// Callers can retry teardown on each returned ID via [`ContainerRuntime::remove_container`].
    pub fn pending_cleanup_containers(&self) -> Result<Vec<ContainerId>, RuntimeError> {
        let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "pending_cleanup_containers",
            detail: "containerd runtime state lock poisoned".to_owned(),
        })?;
        Ok(guard
            .containers
            .values()
            .filter(|c| c.cleanup.removing)
            .map(|c| c.id.clone())
            .collect())
    }

    /// Release a previously prepared image from this runtime and unpin its
    /// generation-scoped `runtime:image:<digest>:g<gen>` references in [`ErofsLayerStore`].
    ///
    /// Fails closed with [`RuntimeError::InvalidState`] if any container (including pending
    /// cleanup records) or in-flight `create_container` call still references `image_digest`.
    /// If store ref release fails, the prepared image remains registered in a releasing state
    /// so `release_image` can be retried without leaking store pins.
    pub fn release_image(&self, image_digest: &ImageDigest) -> Result<(), RuntimeError> {
        let _image_guard = self
            .image_ops_lock
            .lock()
            .map_err(|_| RuntimeError::Backend {
                operation: "release_image",
                detail: "containerd runtime image ops lock poisoned".to_owned(),
            })?;

        let image_owner_ref = {
            let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
                operation: "release_image",
                detail: "containerd runtime state lock poisoned".to_owned(),
            })?;
            if let Some(active) = guard
                .containers
                .values()
                .find(|ctr| &ctr.image_digest == image_digest)
            {
                return Err(RuntimeError::InvalidState {
                    container_id: active.id.to_string(),
                    detail: format!(
                        "cannot release prepared image '{image_digest}' while container '{}' still references it",
                        active.id
                    ),
                });
            }
            if guard
                .in_flight_image_creates
                .get(image_digest)
                .copied()
                .unwrap_or(0)
                > 0
            {
                return Err(RuntimeError::InvalidState {
                    container_id: image_digest.to_string(),
                    detail: format!(
                        "cannot release prepared image '{image_digest}' while container creation is in flight"
                    ),
                });
            }
            let Some(record) = guard.images.get_mut(image_digest) else {
                return Err(RuntimeError::ImageNotFound {
                    image_digest: image_digest.to_string(),
                });
            };
            record.releasing = true;
            record.image_owner_ref.clone()
        };

        self.store
            .release_owner_refs(&image_owner_ref)
            .map_err(|e| RuntimeError::Backend {
                operation: "release_image",
                detail: format!("failed to release store refs for '{image_owner_ref}': {e}"),
            })?;

        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "release_image",
            detail: "containerd runtime state lock poisoned".to_owned(),
        })?;
        guard.images.remove(image_digest);
        Ok(())
    }

    fn rollback_layer_refs(&self, layers: &[(String, ErofsBlockSize)], owner_ref: &str) -> bool {
        let mut all_ok = true;
        for (diff_id, block_size) in layers {
            if self
                .store
                .release_ref_with_block_size(diff_id, *block_size, owner_ref)
                .is_err()
            {
                all_ok = false;
            }
        }
        all_ok
    }

    fn get_lifecycle_lock(
        &self,
        id: &ContainerId,
        operation: &'static str,
    ) -> Result<Arc<Mutex<()>>, RuntimeError> {
        let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation,
            detail: "containerd runtime state lock poisoned".to_owned(),
        })?;
        guard
            .containers
            .get(id)
            .map(|c| Arc::clone(&c.lifecycle_lock))
            .ok_or_else(|| RuntimeError::ContainerNotFound {
                container_id: id.to_string(),
            })
    }

    /// Resolve a caller-supplied [`ErofsLayerInput`] directly against the canonical
    /// [`ErofsLayerStore`] entry, validating exact `erofs_sha256`, `erofs_bytes`, guest
    /// `PAGE_SIZE` compatibility, and rejecting any spoofed or external `erofs_path`.
    fn resolve_canonical_layer(
        &self,
        layer: &ErofsLayerInput,
    ) -> Result<(PreparedImageLayer, PathBuf), RuntimeError> {
        validate_sha256_digest(&layer.diff_id).map_err(|e| RuntimeError::InvalidSpec {
            detail: format!("invalid layer diff_id: {e}"),
        })?;
        validate_sha256_digest(&layer.compressed_digest).map_err(|e| {
            RuntimeError::InvalidSpec {
                detail: format!("invalid layer compressed_digest: {e}"),
            }
        })?;
        validate_sha256_digest(&layer.erofs_sha256).map_err(|e| RuntimeError::InvalidSpec {
            detail: format!("invalid layer erofs_sha256: {e}"),
        })?;

        let mut candidates = Vec::new();
        for block_size in [ErofsBlockSize::Kib4, ErofsBlockSize::Kib16] {
            if let Some((record, path)) = self
                .store
                .get_layer_with_block_size(&layer.diff_id, block_size)
                .map_err(|source| RuntimeError::InvalidLayer {
                    path: layer.erofs_path.clone(),
                    source,
                })?
            {
                candidates.push((record, path));
            }
        }

        if candidates.is_empty() {
            return Err(RuntimeError::InvalidLayer {
                path: layer.erofs_path.clone(),
                source: StoreError::LayerNotFound {
                    diff_id: layer.diff_id.clone(),
                },
            });
        }

        let matched = candidates
            .iter()
            .find(|(rec, _)| rec.erofs_sha256 == layer.erofs_sha256)
            .cloned();

        let (record, canonical_path) = match matched {
            Some(found) => found,
            None => {
                // Report exact SHA-256 mismatch against the canonical store record.
                let (first_rec, first_path) = &candidates[0];
                return Err(RuntimeError::InvalidLayer {
                    path: first_path.clone(),
                    source: StoreError::DigestMismatch {
                        kind: "erofs_sha256",
                        expected: layer.erofs_sha256.clone(),
                        actual: first_rec.erofs_sha256.clone(),
                    },
                });
            }
        };

        if record.erofs_bytes != layer.erofs_bytes {
            return Err(RuntimeError::InvalidSpec {
                detail: format!(
                    "layer {} erofs_bytes mismatch: spec={}, store={}",
                    layer.diff_id, layer.erofs_bytes, record.erofs_bytes
                ),
            });
        }

        if !record
            .block_size
            .is_compatible_with_guest_page_size(self.plan_options.guest_page_size)
        {
            return Err(RuntimeError::InvalidSpec {
                detail: format!(
                    "EROFS layer {} has {} blocks, incompatible with guest kernel page size {} (Linux erofs requires block_size <= PAGE_SIZE)",
                    canonical_path.display(),
                    record.block_size.human_label(),
                    self.plan_options.guest_page_size.human_label()
                ),
            });
        }

        let canonical_store_path =
            fs::canonicalize(&canonical_path).map_err(|e| RuntimeError::InvalidLayer {
                path: canonical_path.clone(),
                source: StoreError::io(
                    "failed to canonicalize stored EROFS blob path",
                    Some(canonical_path.clone()),
                    e,
                ),
            })?;
        let caller_canonical_path =
            fs::canonicalize(&layer.erofs_path).map_err(|_| RuntimeError::InvalidSpec {
                detail: format!(
                    "layer {} erofs_path '{}' does not match canonical store blob '{}'",
                    layer.diff_id,
                    layer.erofs_path.display(),
                    canonical_path.display()
                ),
            })?;
        if caller_canonical_path != canonical_store_path {
            return Err(RuntimeError::InvalidSpec {
                detail: format!(
                    "layer {} erofs_path '{}' does not match canonical store blob '{}'",
                    layer.diff_id,
                    layer.erofs_path.display(),
                    canonical_path.display()
                ),
            });
        }

        Ok((
            PreparedImageLayer {
                diff_id: record.diff_id,
                block_size: record.block_size,
                erofs_sha256: record.erofs_sha256,
                erofs_bytes: record.erofs_bytes,
            },
            canonical_path,
        ))
    }

    /// Compute the unshared subset of `layer_keys` owned exclusively by `container_id`,
    /// unmount/detach them via the transport, and release `container_id`'s mount claims and
    /// `virtio-blk` device slots ONLY AFTER the transport succeeds.
    ///
    /// Caller MUST hold `self.layer_ops_lock`.
    fn unmount_and_unclaim_unused_layers(
        &self,
        container_id: &ContainerId,
        layer_keys: &[LayerMountKey],
    ) -> Result<(), RuntimeError> {
        let mut unique_keys = Vec::with_capacity(layer_keys.len());
        let mut seen = BTreeSet::new();
        for key in layer_keys {
            if seen.insert(key.clone()) {
                unique_keys.push(key.clone());
            }
        }

        let (unshared_keys, unshared_attachments, unshared_mounts) = {
            let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
                operation: "unmount_erofs_layers",
                detail: "containerd runtime state lock poisoned".to_owned(),
            })?;
            let mut keys = Vec::new();
            let mut mounts = Vec::new();
            let mut attachments = Vec::new();
            for key in &unique_keys {
                if let Some(entry) = guard.active_layer_mounts.get(key) {
                    let is_unshared = entry.holders.is_empty()
                        || (entry.holders.len() == 1 && entry.holders.contains(container_id));
                    if is_unshared {
                        keys.push(key.clone());
                        mounts.push(entry.mount.clone());
                        if let Some(att) = &entry.attachment {
                            attachments.push(att.clone());
                        }
                    }
                }
            }
            (keys, attachments, mounts)
        };

        if (!unshared_mounts.is_empty() || !unshared_attachments.is_empty())
            && let Err(err) = self
                .transport
                .unmount_erofs_layers(&unshared_attachments, &unshared_mounts)
        {
            // A failed unmount may have partially unmounted/detached some of `unshared_keys`.
            // Keep their reservations and holders intact for retry, but forbid reusing them.
            if let Ok(mut guard) = self.state.lock() {
                for key in &unshared_keys {
                    if let Some(entry) = guard.active_layer_mounts.get_mut(key) {
                        entry.reusable = false;
                    }
                }
            }
            return Err(err);
        }

        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "unmount_erofs_layers",
            detail: "containerd runtime state lock poisoned".to_owned(),
        })?;
        for key in &unique_keys {
            let mut empty_slot = None;
            let mut remove_entry = false;
            if let Some(entry) = guard.active_layer_mounts.get_mut(key) {
                entry.holders.remove(container_id);
                if entry.holders.is_empty() {
                    empty_slot = entry.slot_index;
                    remove_entry = true;
                }
            }
            if remove_entry {
                guard.active_layer_mounts.remove(key);
                if let Some(slot) = empty_slot {
                    guard.used_blk_slots.remove(&slot);
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn record_pending_cleanup_container(
        &self,
        container_id: ContainerId,
        spec: &ContainerSpec,
        plan: ContainerdErofsPlan,
        layer_keys: Vec<LayerMountKey>,
        container_owner_ref: String,
        cleanup: ContainerCleanupProgress,
    ) {
        if let Ok(mut guard) = self.state.lock() {
            guard.reserved_names.remove(&spec.name);
            guard.names.insert(spec.name.clone(), container_id.clone());
            guard.containers.insert(
                container_id.clone(),
                ManagedContainer {
                    id: container_id,
                    name: spec.name.clone(),
                    image_digest: spec.image_digest.clone(),
                    state: ContainerState::Stopped { exit_code: 0 },
                    pid: None,
                    labels: spec.labels.clone(),
                    plan,
                    layer_keys,
                    container_owner_ref,
                    lifecycle_lock: Arc::new(Mutex::new(())),
                    cleanup,
                },
            );
        }
    }
}

impl<T: GuestRuntimeTransport> ContainerRuntime for ContainerdErofsRuntime<T> {
    fn runtime_kind(&self) -> RuntimeKind {
        RuntimeKind::ContainerdErofs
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
        if spec.layers.len() > MAX_PLAN_LAYERS {
            return Err(RuntimeError::InvalidSpec {
                detail: format!(
                    "prepare_image has {} layers, exceeding max {MAX_PLAN_LAYERS}",
                    spec.layers.len()
                ),
            });
        }

        let _image_guard = self
            .image_ops_lock
            .lock()
            .map_err(|_| RuntimeError::Backend {
                operation: "prepare_image",
                detail: "containerd runtime image ops lock poisoned".to_owned(),
            })?;

        // Allocate a unique generation-scoped owner ref so a failed re-prepare can roll
        // back only its own pins without ever unpinning an already-prepared image.
        let image_owner_ref = {
            let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
                operation: "prepare_image",
                detail: "containerd runtime state lock poisoned".to_owned(),
            })?;
            let generation = guard.next_image_gen;
            guard.next_image_gen = guard.next_image_gen.saturating_add(1);
            format!("runtime:image:{}:g{generation}", spec.image_digest)
        };

        // Resolve every layer directly against canonical `ErofsLayerStore` metadata,
        // checking exact `erofs_sha256`, `erofs_bytes`, guest `PAGE_SIZE` compatibility,
        // and rejecting spoofed external `erofs_path`s BEFORE pinning any store refs.
        let mut resolved_layers: Vec<(PreparedImageLayer, PathBuf, String)> =
            Vec::with_capacity(spec.layers.len());
        for layer in &spec.layers {
            let (resolved, canonical_path) = self.resolve_canonical_layer(layer)?;
            resolved_layers.push((resolved, canonical_path, layer.compressed_digest.clone()));
        }

        // Verify on-disk canonical blob SHA-256 + header under the store lock and pin
        // `runtime:image:<digest>:g<gen>` in `ErofsLayerStore`.
        let mut pinned_keys: Vec<(String, ErofsBlockSize)> =
            Vec::with_capacity(resolved_layers.len());
        let mut pinned_layers: Vec<PreparedImageLayer> = Vec::with_capacity(resolved_layers.len());
        let mut erofs_layers: Vec<PathBuf> = Vec::with_capacity(resolved_layers.len());
        let mut canonical_inputs: Vec<ErofsLayerInput> = Vec::with_capacity(resolved_layers.len());

        for (layer, canonical_path, compressed_digest) in resolved_layers {
            let (_, verified_path) = match self.store.pin_verified_layer(
                &layer.diff_id,
                layer.block_size,
                &layer.erofs_sha256,
                layer.erofs_bytes,
                &image_owner_ref,
            ) {
                Ok(pair) => pair,
                Err(source) => {
                    let _ = self.rollback_layer_refs(&pinned_keys, &image_owner_ref);
                    return Err(RuntimeError::InvalidLayer {
                        path: canonical_path,
                        source,
                    });
                }
            };
            pinned_keys.push((layer.diff_id.clone(), layer.block_size));
            canonical_inputs.push(ErofsLayerInput {
                diff_id: layer.diff_id.clone(),
                compressed_digest,
                erofs_path: verified_path.clone(),
                erofs_sha256: layer.erofs_sha256.clone(),
                erofs_bytes: layer.erofs_bytes,
            });
            erofs_layers.push(verified_path);
            pinned_layers.push(layer);
        }

        let snapshot_key = compute_snapshot_key(&spec.platform, &canonical_inputs);
        let prepared = PreparedImage {
            image_digest: spec.image_digest.clone(),
            image_ref: spec.image_ref.clone(),
            runtime_kind: RuntimeKind::ContainerdErofs,
            snapshot_key,
            erofs_layers,
        };

        let superseded_owner_ref = {
            let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
                operation: "prepare_image",
                detail: "containerd runtime state lock poisoned".to_owned(),
            })?;
            if let Some(existing) = guard.images.get(&spec.image_digest)
                && guard
                    .in_flight_image_creates
                    .get(&spec.image_digest)
                    .copied()
                    .unwrap_or(0)
                    > 0
                && existing.layers != pinned_layers
            {
                drop(guard);
                let _ = self.rollback_layer_refs(&pinned_keys, &image_owner_ref);
                return Err(RuntimeError::InvalidState {
                    container_id: spec.image_digest.to_string(),
                    detail: format!(
                        "cannot replace prepared image '{}' with different layers while container creation is in flight",
                        spec.image_digest
                    ),
                });
            }
            guard
                .images
                .insert(
                    spec.image_digest.clone(),
                    PreparedImageRecord {
                        prepared: prepared.clone(),
                        layers: pinned_layers,
                        image_owner_ref,
                        releasing: false,
                    },
                )
                .map(|old| old.image_owner_ref)
        };

        if let Some(old_owner_ref) = superseded_owner_ref {
            let _ = self.store.release_owner_refs(&old_owner_ref);
        }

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

        // Phase 1: check name uniqueness, resolve prepared image (rejecting releasing images),
        // register an in-flight create guard, and reserve name & container ID.
        let (container_id, image_record) = {
            let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
                operation: "create_container",
                detail: "containerd runtime state lock poisoned".to_owned(),
            })?;
            if guard.names.contains_key(&spec.name) || guard.reserved_names.contains(&spec.name) {
                return Err(RuntimeError::ContainerAlreadyExists {
                    name: spec.name.clone(),
                });
            }
            let Some(image_record) = guard.images.get(&spec.image_digest).cloned() else {
                return Err(RuntimeError::ImageNotFound {
                    image_digest: spec.image_digest.to_string(),
                });
            };
            if image_record.releasing {
                return Err(RuntimeError::InvalidState {
                    container_id: spec.image_digest.to_string(),
                    detail: format!(
                        "cannot create container while prepared image '{}' is releasing",
                        spec.image_digest
                    ),
                });
            }
            let seq = guard.next_container_seq;
            guard.next_container_seq = guard.next_container_seq.saturating_add(1);
            let id = ContainerId::new(format!("ctr-{seq:06}"))?;
            guard.reserved_names.insert(spec.name.clone());
            *guard
                .in_flight_image_creates
                .entry(spec.image_digest.clone())
                .or_insert(0) += 1;
            (id, image_record)
        };

        let _in_flight_guard = InFlightCreateGuard {
            state: &self.state,
            image_digest: spec.image_digest.clone(),
        };

        let release_reservation = |state: &Mutex<RuntimeRegistry>, name: &str| {
            if let Ok(mut guard) = state.lock() {
                guard.reserved_names.remove(name);
            }
        };

        // Phase 2: pin verified canonical layer blobs in `ErofsLayerStore` under this container's
        // ownership claim and collect their canonical paths before planning mounts.
        let container_owner_ref = format!("runtime:container:{container_id}");
        let mut pinned_container_layers: Vec<(String, ErofsBlockSize)> =
            Vec::with_capacity(image_record.layers.len());
        let mut canonical_erofs_paths: Vec<PathBuf> = Vec::with_capacity(image_record.layers.len());
        for (layer, fallback_path) in image_record
            .layers
            .iter()
            .zip(image_record.prepared.erofs_layers.iter())
        {
            let (_, verified_path) = match self.store.pin_verified_layer(
                &layer.diff_id,
                layer.block_size,
                &layer.erofs_sha256,
                layer.erofs_bytes,
                &container_owner_ref,
            ) {
                Ok(pair) => pair,
                Err(source) => {
                    let _ =
                        self.rollback_layer_refs(&pinned_container_layers, &container_owner_ref);
                    release_reservation(&self.state, &spec.name);
                    return Err(RuntimeError::InvalidLayer {
                        path: fallback_path.clone(),
                        source,
                    });
                }
            };
            pinned_container_layers.push((layer.diff_id.clone(), layer.block_size));
            canonical_erofs_paths.push(verified_path);
        }

        // Phase 3: build verified `ContainerdErofsPlan` using ONLY the verified canonical paths.
        let mut canonical_prepared = image_record.prepared.clone();
        canonical_prepared.erofs_layers = canonical_erofs_paths;
        let mut plan = match ContainerdErofsPlan::plan_verified(
            &canonical_prepared,
            &container_id,
            spec,
            &self.plan_options,
        ) {
            Ok(plan) => plan,
            Err(err) => {
                let _ = self.rollback_layer_refs(&pinned_container_layers, &container_owner_ref);
                release_reservation(&self.state, &spec.name);
                return Err(err);
            }
        };

        // Phase 4a: allocate collision-free guest `virtio-blk` slots, mount only unmounted
        // EROFS lower layers keyed by exact `(mount_point, erofs_sha256, block_size)`, and
        // record mount ownership claims under `layer_ops_lock`.
        let mut layer_keys: Vec<LayerMountKey> = Vec::with_capacity(plan.guest_erofs_mounts.len());
        {
            let _layer_guard = self.layer_ops_lock.lock().map_err(|_| {
                let _ = self.rollback_layer_refs(&pinned_container_layers, &container_owner_ref);
                release_reservation(&self.state, &spec.name);
                RuntimeError::Backend {
                    operation: "create_container",
                    detail: "containerd runtime layer ops lock poisoned".to_owned(),
                }
            })?;

            struct PendingNewMount {
                key: LayerMountKey,
                slot_index: Option<usize>,
                attachment: Option<VirtioBlkAttachment>,
                mount: GuestErofsMount,
            }

            let mut pending_new: Vec<PendingNewMount> = Vec::new();
            let mut pending_by_key: BTreeMap<LayerMountKey, usize> = BTreeMap::new();
            let mut reused_keys: Vec<LayerMountKey> = Vec::new();
            let mut batch_slots: BTreeSet<usize> = BTreeSet::new();

            {
                let guard = self.state.lock().map_err(|_| {
                    let _ =
                        self.rollback_layer_refs(&pinned_container_layers, &container_owner_ref);
                    release_reservation(&self.state, &spec.name);
                    RuntimeError::Backend {
                        operation: "create_container",
                        detail: "containerd runtime state lock poisoned".to_owned(),
                    }
                })?;

                let has_blk_attachments =
                    plan.virtio_blk_attachments.len() == plan.guest_erofs_mounts.len();

                for (idx, layer) in image_record.layers.iter().enumerate() {
                    let mount_point = plan.guest_erofs_mounts[idx].mount_point.clone();
                    let key = LayerMountKey {
                        mount_point: mount_point.clone(),
                        erofs_sha256: layer.erofs_sha256.clone(),
                        block_size: layer.block_size,
                    };

                    if let Some(conflict_key) = guard
                        .active_layer_mounts
                        .keys()
                        .find(|k| k.mount_point == mount_point && *k != &key)
                        .cloned()
                    {
                        drop(guard);
                        let _ = self
                            .rollback_layer_refs(&pinned_container_layers, &container_owner_ref);
                        release_reservation(&self.state, &spec.name);
                        return Err(RuntimeError::InvalidState {
                            container_id: container_id.to_string(),
                            detail: format!(
                                "guest mountpoint '{}' is already mounted for ({}, {}), conflicting with ({}, {})",
                                mount_point,
                                conflict_key.erofs_sha256,
                                conflict_key.block_size.human_label(),
                                key.erofs_sha256,
                                key.block_size.human_label()
                            ),
                        });
                    }

                    if let Some(existing) = guard.active_layer_mounts.get(&key) {
                        if !existing.reusable {
                            drop(guard);
                            let _ = self.rollback_layer_refs(
                                &pinned_container_layers,
                                &container_owner_ref,
                            );
                            release_reservation(&self.state, &spec.name);
                            return Err(RuntimeError::InvalidState {
                                container_id: container_id.to_string(),
                                detail: format!(
                                    "guest mountpoint '{}' for ({}, {}) is awaiting rollback cleanup and cannot be reused until reconciled",
                                    mount_point,
                                    key.erofs_sha256,
                                    key.block_size.human_label()
                                ),
                            });
                        }
                        plan.guest_erofs_mounts[idx].source = existing.mount.source.clone();
                        plan.guest_erofs_mounts[idx].options = existing.mount.options.clone();
                        plan.guest_erofs_mounts[idx].mount_argv = existing.mount.mount_argv.clone();
                        if has_blk_attachments && let Some(att) = &existing.attachment {
                            plan.virtio_blk_attachments[idx] = att.clone();
                        }
                        reused_keys.push(key.clone());
                        layer_keys.push(key);
                        continue;
                    }

                    if let Some(&pending_idx) = pending_by_key.get(&key) {
                        let existing = &pending_new[pending_idx];
                        plan.guest_erofs_mounts[idx].source = existing.mount.source.clone();
                        plan.guest_erofs_mounts[idx].options = existing.mount.options.clone();
                        plan.guest_erofs_mounts[idx].mount_argv = existing.mount.mount_argv.clone();
                        if has_blk_attachments && let Some(att) = &existing.attachment {
                            plan.virtio_blk_attachments[idx] = att.clone();
                        }
                        layer_keys.push(key);
                        continue;
                    }

                    let (slot_index, attachment) = if has_blk_attachments {
                        let mut slot = self.plan_options.guest_blk_start_index;
                        while guard.used_blk_slots.contains(&slot) || batch_slots.contains(&slot) {
                            slot =
                                slot.checked_add(1)
                                    .ok_or_else(|| RuntimeError::InvalidSpec {
                                        detail: "guest virtio-blk device slot space exhausted"
                                            .to_owned(),
                                    })?;
                        }
                        batch_slots.insert(slot);
                        let device_id = format!("erofs-{slot}");
                        let guest_device = virtio_blk_device_path(slot);
                        plan.virtio_blk_attachments[idx].id = device_id.clone();
                        plan.virtio_blk_attachments[idx].guest_device = guest_device.clone();
                        plan.guest_erofs_mounts[idx].source = ErofsMountSource::BlockDevice {
                            device_id,
                            device_path: guest_device.clone(),
                        };
                        let opts_joined = plan.guest_erofs_mounts[idx].options.join(",");
                        plan.guest_erofs_mounts[idx].mount_argv = vec![
                            "mount".to_owned(),
                            "-t".to_owned(),
                            "erofs".to_owned(),
                            "-o".to_owned(),
                            opts_joined,
                            guest_device,
                            mount_point,
                        ];
                        (Some(slot), Some(plan.virtio_blk_attachments[idx].clone()))
                    } else {
                        (None, None)
                    };

                    let pending_idx = pending_new.len();
                    pending_new.push(PendingNewMount {
                        key: key.clone(),
                        slot_index,
                        attachment,
                        mount: plan.guest_erofs_mounts[idx].clone(),
                    });
                    pending_by_key.insert(key.clone(), pending_idx);
                    layer_keys.push(key);
                }
            }

            let new_attachments: Vec<VirtioBlkAttachment> = pending_new
                .iter()
                .filter_map(|p| p.attachment.clone())
                .collect();
            let new_mounts: Vec<GuestErofsMount> =
                pending_new.iter().map(|p| p.mount.clone()).collect();

            if !new_mounts.is_empty()
                && let Err(err) = self
                    .transport
                    .mount_erofs_layers(&new_attachments, &new_mounts)
            {
                // A partial mount failure may have attached/mounted a prefix of `new_mounts`.
                // Roll them back immediately; if rollback fails, retain non-reusable claims,
                // device slots, store pins, and a retryable cleanup record so GC cannot unlink
                // in-use blobs and later creates cannot falsely reuse unmounted layers.
                let rollback_ok = self
                    .transport
                    .unmount_erofs_layers(&new_attachments, &new_mounts)
                    .is_ok();
                if rollback_ok {
                    let refs_ok =
                        self.rollback_layer_refs(&pinned_container_layers, &container_owner_ref);
                    if refs_ok {
                        release_reservation(&self.state, &spec.name);
                    } else {
                        self.record_pending_cleanup_container(
                            container_id,
                            spec,
                            plan,
                            Vec::new(),
                            container_owner_ref,
                            ContainerCleanupProgress {
                                removing: true,
                                crun_deleted: true,
                                overlay_torn_down: true,
                                layers_unmounted: true,
                                store_refs_released: false,
                            },
                        );
                    }
                } else {
                    if let Ok(mut guard) = self.state.lock() {
                        for item in pending_new {
                            if let Some(slot) = item.slot_index {
                                guard.used_blk_slots.insert(slot);
                            }
                            let mut holders = BTreeSet::new();
                            holders.insert(container_id.clone());
                            guard.active_layer_mounts.insert(
                                item.key,
                                ActiveLayerMount {
                                    slot_index: item.slot_index,
                                    attachment: item.attachment,
                                    mount: item.mount,
                                    holders,
                                    reusable: false,
                                },
                            );
                        }
                        for key in &reused_keys {
                            if let Some(entry) = guard.active_layer_mounts.get_mut(key) {
                                entry.holders.insert(container_id.clone());
                            }
                        }
                    }
                    self.record_pending_cleanup_container(
                        container_id,
                        spec,
                        plan,
                        layer_keys,
                        container_owner_ref,
                        ContainerCleanupProgress {
                            removing: true,
                            crun_deleted: true,
                            overlay_torn_down: true,
                            layers_unmounted: false,
                            store_refs_released: false,
                        },
                    );
                }
                return Err(err);
            }

            let mut guard = self.state.lock().map_err(|_| {
                let _ = self
                    .transport
                    .unmount_erofs_layers(&new_attachments, &new_mounts);
                let _ = self.rollback_layer_refs(&pinned_container_layers, &container_owner_ref);
                release_reservation(&self.state, &spec.name);
                RuntimeError::Backend {
                    operation: "create_container",
                    detail: "containerd runtime state lock poisoned".to_owned(),
                }
            })?;
            for item in pending_new {
                if let Some(slot) = item.slot_index {
                    guard.used_blk_slots.insert(slot);
                }
                let mut holders = BTreeSet::new();
                holders.insert(container_id.clone());
                guard.active_layer_mounts.insert(
                    item.key,
                    ActiveLayerMount {
                        slot_index: item.slot_index,
                        attachment: item.attachment,
                        mount: item.mount,
                        holders,
                        reusable: true,
                    },
                );
            }
            for key in reused_keys {
                if let Some(entry) = guard.active_layer_mounts.get_mut(&key) {
                    entry.holders.insert(container_id.clone());
                }
            }
        }

        // Phase 4b: setup per-container overlayfs and `crun create`.
        if let Err(err) = self
            .transport
            .setup_overlay(&container_id, &plan.overlayfs_mount)
        {
            // A failed `setup_overlay` call (for example a lost reply or timeout) may still have
            // mounted the overlay in the guest. Reconcile via `teardown_overlay` before touching
            // lower-layer mounts, and retain pending cleanup + store pins if teardown fails.
            let overlay_ok = match self
                .transport
                .teardown_overlay(&container_id, &plan.overlayfs_mount)
            {
                Ok(()) | Err(RuntimeError::ContainerNotFound { .. }) => true,
                Err(_) => false,
            };
            let layers_ok = if overlay_ok {
                self.layer_ops_lock
                    .lock()
                    .ok()
                    .map(|_layer_guard| {
                        self.unmount_and_unclaim_unused_layers(&container_id, &layer_keys)
                            .is_ok()
                    })
                    .unwrap_or(false)
            } else {
                false
            };
            if overlay_ok && layers_ok {
                let refs_ok =
                    self.rollback_layer_refs(&pinned_container_layers, &container_owner_ref);
                if refs_ok {
                    release_reservation(&self.state, &spec.name);
                } else {
                    self.record_pending_cleanup_container(
                        container_id,
                        spec,
                        plan,
                        layer_keys,
                        container_owner_ref,
                        ContainerCleanupProgress {
                            removing: true,
                            crun_deleted: true,
                            overlay_torn_down: true,
                            layers_unmounted: true,
                            store_refs_released: false,
                        },
                    );
                }
            } else {
                self.record_pending_cleanup_container(
                    container_id,
                    spec,
                    plan,
                    layer_keys,
                    container_owner_ref,
                    ContainerCleanupProgress {
                        removing: true,
                        crun_deleted: true,
                        overlay_torn_down: overlay_ok,
                        layers_unmounted: layers_ok,
                        store_refs_released: false,
                    },
                );
            }
            return Err(err);
        }

        if let Err(err) = self.transport.create_crun_container(&plan) {
            // A failed `create_crun_container` call (for example a lost reply or timeout) may
            // still have created the guest `crun` container. Reconcile `remove_crun_container`
            // first, then `teardown_overlay`, then lower-layer unmount, retaining pending cleanup
            // and store pins whenever any step fails.
            let crun_ok = match self.transport.remove_crun_container(&container_id, true) {
                Ok(()) | Err(RuntimeError::ContainerNotFound { .. }) => true,
                Err(_) => false,
            };
            let overlay_ok = if crun_ok {
                match self
                    .transport
                    .teardown_overlay(&container_id, &plan.overlayfs_mount)
                {
                    Ok(()) | Err(RuntimeError::ContainerNotFound { .. }) => true,
                    Err(_) => false,
                }
            } else {
                false
            };
            let layers_ok = if crun_ok && overlay_ok {
                self.layer_ops_lock
                    .lock()
                    .ok()
                    .map(|_layer_guard| {
                        self.unmount_and_unclaim_unused_layers(&container_id, &layer_keys)
                            .is_ok()
                    })
                    .unwrap_or(false)
            } else {
                false
            };

            if crun_ok && overlay_ok && layers_ok {
                let refs_ok =
                    self.rollback_layer_refs(&pinned_container_layers, &container_owner_ref);
                if refs_ok {
                    release_reservation(&self.state, &spec.name);
                } else {
                    self.record_pending_cleanup_container(
                        container_id,
                        spec,
                        plan,
                        layer_keys,
                        container_owner_ref,
                        ContainerCleanupProgress {
                            removing: true,
                            crun_deleted: true,
                            overlay_torn_down: true,
                            layers_unmounted: true,
                            store_refs_released: false,
                        },
                    );
                }
            } else {
                self.record_pending_cleanup_container(
                    container_id,
                    spec,
                    plan,
                    layer_keys,
                    container_owner_ref,
                    ContainerCleanupProgress {
                        removing: true,
                        crun_deleted: crun_ok,
                        overlay_torn_down: overlay_ok,
                        layers_unmounted: layers_ok,
                        store_refs_released: false,
                    },
                );
            }
            return Err(err);
        }

        // Phase 5: commit container entry in runtime registry before `_in_flight_guard` drops.
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "create_container",
            detail: "containerd runtime state lock poisoned".to_owned(),
        })?;
        guard.reserved_names.remove(&spec.name);
        guard.names.insert(spec.name.clone(), container_id.clone());
        guard.containers.insert(
            container_id.clone(),
            ManagedContainer {
                id: container_id.clone(),
                name: spec.name.clone(),
                image_digest: spec.image_digest.clone(),
                state: ContainerState::Created,
                pid: None,
                labels: spec.labels.clone(),
                plan,
                layer_keys,
                container_owner_ref,
                lifecycle_lock: Arc::new(Mutex::new(())),
                cleanup: ContainerCleanupProgress::default(),
            },
        );
        Ok(container_id)
    }

    fn start_container(&self, id: &ContainerId) -> Result<(), RuntimeError> {
        let lifecycle_lock = self.get_lifecycle_lock(id, "start_container")?;
        let _lifecycle_guard = lifecycle_lock.lock().map_err(|_| RuntimeError::Backend {
            operation: "start_container",
            detail: "container lifecycle lock poisoned".to_owned(),
        })?;

        {
            let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
                operation: "start_container",
                detail: "containerd runtime state lock poisoned".to_owned(),
            })?;
            let Some(ctr) = guard.containers.get(id) else {
                return Err(RuntimeError::ContainerNotFound {
                    container_id: id.to_string(),
                });
            };
            if ctr.cleanup.removing {
                return Err(RuntimeError::InvalidState {
                    container_id: id.to_string(),
                    detail: "cannot start a container while removal is in progress".to_owned(),
                });
            }
            if ctr.state == ContainerState::Running {
                return Err(RuntimeError::InvalidState {
                    container_id: id.to_string(),
                    detail: "container is already running".to_owned(),
                });
            }
        }

        let pid = self.transport.start_crun_container(id)?;

        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "start_container",
            detail: "containerd runtime state lock poisoned".to_owned(),
        })?;
        let Some(ctr) = guard.containers.get_mut(id) else {
            return Err(RuntimeError::ContainerNotFound {
                container_id: id.to_string(),
            });
        };
        ctr.state = ContainerState::Running;
        ctr.pid = Some(pid);
        Ok(())
    }

    fn stop_container(&self, id: &ContainerId, timeout_secs: u32) -> Result<(), RuntimeError> {
        let lifecycle_lock = self.get_lifecycle_lock(id, "stop_container")?;
        let _lifecycle_guard = lifecycle_lock.lock().map_err(|_| RuntimeError::Backend {
            operation: "stop_container",
            detail: "container lifecycle lock poisoned".to_owned(),
        })?;

        {
            let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
                operation: "stop_container",
                detail: "containerd runtime state lock poisoned".to_owned(),
            })?;
            let Some(ctr) = guard.containers.get(id) else {
                return Err(RuntimeError::ContainerNotFound {
                    container_id: id.to_string(),
                });
            };
            if ctr.cleanup.removing {
                return Err(RuntimeError::InvalidState {
                    container_id: id.to_string(),
                    detail: "cannot stop a container while removal is in progress".to_owned(),
                });
            }
            if ctr.state != ContainerState::Running {
                return Err(RuntimeError::InvalidState {
                    container_id: id.to_string(),
                    detail: "cannot stop a container that is not running".to_owned(),
                });
            }
        }

        let exit_code = self.transport.stop_crun_container(id, timeout_secs)?;

        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "stop_container",
            detail: "containerd runtime state lock poisoned".to_owned(),
        })?;
        let Some(ctr) = guard.containers.get_mut(id) else {
            return Err(RuntimeError::ContainerNotFound {
                container_id: id.to_string(),
            });
        };
        ctr.state = ContainerState::Stopped { exit_code };
        ctr.pid = None;
        Ok(())
    }

    fn remove_container(&self, id: &ContainerId, force: bool) -> Result<(), RuntimeError> {
        let lifecycle_lock = self.get_lifecycle_lock(id, "remove_container")?;
        let _lifecycle_guard = lifecycle_lock.lock().map_err(|_| RuntimeError::Backend {
            operation: "remove_container",
            detail: "container lifecycle lock poisoned".to_owned(),
        })?;

        let (plan, layer_keys, container_owner_ref, container_name, mut progress, was_removing) = {
            let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
                operation: "remove_container",
                detail: "containerd runtime state lock poisoned".to_owned(),
            })?;
            let Some(ctr) = guard.containers.get_mut(id) else {
                return Err(RuntimeError::ContainerNotFound {
                    container_id: id.to_string(),
                });
            };
            if !ctr.cleanup.crun_deleted
                && !ctr.cleanup.removing
                && ctr.state == ContainerState::Running
                && !force
            {
                return Err(RuntimeError::InvalidState {
                    container_id: id.to_string(),
                    detail: "cannot remove running container without force=true".to_owned(),
                });
            }
            let was_removing = ctr.cleanup.removing;
            ctr.cleanup.removing = true;
            (
                ctr.plan.clone(),
                ctr.layer_keys.clone(),
                ctr.container_owner_ref.clone(),
                ctr.name.clone(),
                ctr.cleanup.clone(),
                was_removing,
            )
        };

        // Step 1: delete the `crun` container (treating `ContainerNotFound` as already deleted
        // so partial cleanup retries never deadlock on a missing guest container).
        if !progress.crun_deleted {
            match self.transport.remove_crun_container(id, force) {
                Ok(()) | Err(RuntimeError::ContainerNotFound { .. }) => {
                    progress.crun_deleted = true;
                    let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
                        operation: "remove_container",
                        detail: "containerd runtime state lock poisoned".to_owned(),
                    })?;
                    if let Some(ctr) = guard.containers.get_mut(id) {
                        ctr.cleanup.crun_deleted = true;
                        ctr.state = ContainerState::Stopped { exit_code: 0 };
                        ctr.pid = None;
                    }
                }
                Err(err) => {
                    if let Ok(mut guard) = self.state.lock()
                        && let Some(ctr) = guard.containers.get_mut(id)
                        && !ctr.cleanup.crun_deleted
                    {
                        ctr.cleanup.removing = was_removing;
                    }
                    return Err(err);
                }
            }
        }

        // Step 2: tear down per-container `overlayfs` (idempotent on retries).
        if !progress.overlay_torn_down {
            match self.transport.teardown_overlay(id, &plan.overlayfs_mount) {
                Ok(()) | Err(RuntimeError::ContainerNotFound { .. }) => {
                    progress.overlay_torn_down = true;
                    let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
                        operation: "remove_container",
                        detail: "containerd runtime state lock poisoned".to_owned(),
                    })?;
                    if let Some(ctr) = guard.containers.get_mut(id) {
                        ctr.cleanup.overlay_torn_down = true;
                    }
                }
                Err(err) => return Err(err),
            }
        }

        // Step 3: unmount & detach any unshared lower-layer EROFS mounts owned by this container.
        if !progress.layers_unmounted {
            let _layer_guard = self
                .layer_ops_lock
                .lock()
                .map_err(|_| RuntimeError::Backend {
                    operation: "remove_container",
                    detail: "containerd runtime layer ops lock poisoned".to_owned(),
                })?;
            self.unmount_and_unclaim_unused_layers(id, &layer_keys)?;
            progress.layers_unmounted = true;
            let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
                operation: "remove_container",
                detail: "containerd runtime state lock poisoned".to_owned(),
            })?;
            if let Some(ctr) = guard.containers.get_mut(id) {
                ctr.cleanup.layers_unmounted = true;
            }
        }

        // Step 4: release per-container layer refs in the shared EROFS store.
        if !progress.store_refs_released {
            self.store
                .release_owner_refs(&container_owner_ref)
                .map_err(|e| RuntimeError::Backend {
                    operation: "remove_container",
                    detail: format!(
                        "failed to release store refs for '{container_owner_ref}': {e}"
                    ),
                })?;
            let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
                operation: "remove_container",
                detail: "containerd runtime state lock poisoned".to_owned(),
            })?;
            if let Some(ctr) = guard.containers.get_mut(id) {
                ctr.cleanup.store_refs_released = true;
            }
        }

        // Step 5: remove container and name binding from runtime registry.
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "remove_container",
            detail: "containerd runtime state lock poisoned".to_owned(),
        })?;
        guard.containers.remove(id);
        guard.names.remove(&container_name);
        Ok(())
    }

    fn inspect_container(&self, id: &ContainerId) -> Result<ContainerInspection, RuntimeError> {
        {
            let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
                operation: "inspect_container",
                detail: "containerd runtime state lock poisoned".to_owned(),
            })?;
            if !guard.containers.contains_key(id) {
                return Err(RuntimeError::ContainerNotFound {
                    container_id: id.to_string(),
                });
            }
        }

        let live = self.transport.inspect_crun_container(id)?;

        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "inspect_container",
            detail: "containerd runtime state lock poisoned".to_owned(),
        })?;
        let (ctr_id, name, image_digest, state, pid, labels, fallback_layers) = {
            let Some(ctr) = guard.containers.get_mut(id) else {
                return Err(RuntimeError::ContainerNotFound {
                    container_id: id.to_string(),
                });
            };
            ctr.state = live.state;
            ctr.pid = live.pid;
            let fallback: Vec<PathBuf> = ctr
                .plan
                .virtio_blk_attachments
                .iter()
                .map(|att| att.path.clone())
                .collect();
            (
                ctr.id.clone(),
                ctr.name.clone(),
                ctr.image_digest.clone(),
                ctr.state,
                ctr.pid,
                ctr.labels.clone(),
                fallback,
            )
        };

        let erofs_layers = guard
            .images
            .get(&image_digest)
            .map(|img| img.prepared.erofs_layers.clone())
            .unwrap_or(fallback_layers);

        Ok(ContainerInspection {
            id: ctr_id,
            name,
            image_digest,
            runtime_kind: RuntimeKind::ContainerdErofs,
            state,
            pid,
            labels,
            erofs_layers,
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
        {
            let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
                operation: "exec_container",
                detail: "containerd runtime state lock poisoned".to_owned(),
            })?;
            let Some(ctr) = guard.containers.get(id) else {
                return Err(RuntimeError::ContainerNotFound {
                    container_id: id.to_string(),
                });
            };
            if ctr.cleanup.removing {
                return Err(RuntimeError::InvalidState {
                    container_id: id.to_string(),
                    detail: "cannot exec in a container while removal is in progress".to_owned(),
                });
            }
            if ctr.state != ContainerState::Running {
                return Err(RuntimeError::InvalidState {
                    container_id: id.to_string(),
                    detail: "cannot exec in a container that is not running".to_owned(),
                });
            }
        }
        self.transport.exec_crun_container(id, spec)
    }

    fn container_stats(&self, id: &ContainerId) -> Result<ContainerStats, RuntimeError> {
        {
            let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
                operation: "container_stats",
                detail: "containerd runtime state lock poisoned".to_owned(),
            })?;
            if !guard.containers.contains_key(id) {
                return Err(RuntimeError::ContainerNotFound {
                    container_id: id.to_string(),
                });
            }
        }
        self.transport.stats_crun_container(id)
    }

    fn build_image(&self, spec: &BuildSpec) -> Result<ImageDigest, RuntimeError> {
        if spec.dockerfile.trim().is_empty() {
            return Err(RuntimeError::InvalidSpec {
                detail: "dockerfile path must not be empty".to_owned(),
            });
        }
        self.transport.run_buildkit(spec)
    }
}

/// Deterministic in-memory [`GuestRuntimeTransport`] for contract and lifecycle testing.
///
/// Enforces mount/overlay/crun preconditions, tracks active guest mounts and overlays,
/// supports deterministic `exec` stubs and fault injection, and records an ordered audit
/// log of all guest operations.
#[derive(Debug, Default)]
pub struct InMemoryGuestTransport {
    state: Mutex<InMemoryGuestState>,
}

#[derive(Debug)]
struct InMemoryGuestState {
    next_pid: u32,
    attachments: BTreeMap<String, VirtioBlkAttachment>,
    mounted_erofs: BTreeMap<String, GuestErofsMount>,
    active_overlays: BTreeMap<ContainerId, OverlayfsMountSpec>,
    containers: BTreeMap<ContainerId, InMemoryCrunContainer>,
    exec_stubs: BTreeMap<Vec<String>, ExecResult>,
    injected_failures: BTreeMap<String, String>,
    operations: Vec<String>,
}

impl Default for InMemoryGuestState {
    fn default() -> Self {
        Self {
            next_pid: 2000,
            attachments: BTreeMap::new(),
            mounted_erofs: BTreeMap::new(),
            active_overlays: BTreeMap::new(),
            containers: BTreeMap::new(),
            exec_stubs: BTreeMap::new(),
            injected_failures: BTreeMap::new(),
            operations: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
struct InMemoryCrunContainer {
    plan: ContainerdErofsPlan,
    state: ContainerState,
    pid: Option<u32>,
    stats: ContainerStats,
}

impl InMemoryGuestTransport {
    /// Construct a fresh deterministic in-memory guest transport.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a deterministic stub result for a specific `exec_crun_container` command vector.
    pub fn stub_exec(&self, command: Vec<String>, result: ExecResult) -> Result<(), RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "stub_exec",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        guard.exec_stubs.insert(command, result);
        Ok(())
    }

    /// Inject a one-shot backend failure on the next call to `operation` (e.g. `"create_crun_container"`).
    pub fn fail_next_operation(
        &self,
        operation: impl Into<String>,
        detail: impl Into<String>,
    ) -> Result<(), RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "fail_next_operation",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        guard
            .injected_failures
            .insert(operation.into(), detail.into());
        Ok(())
    }

    /// Return a snapshot of all recorded guest transport operations in call order.
    pub fn operations(&self) -> Result<Vec<String>, RuntimeError> {
        let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "operations",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Ok(guard.operations.clone())
    }

    /// Return a snapshot of currently attached read-only `virtio-blk` EROFS devices.
    pub fn attached_virtio_blk(&self) -> Result<Vec<VirtioBlkAttachment>, RuntimeError> {
        let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "attached_virtio_blk",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Ok(guard.attachments.values().cloned().collect())
    }

    /// Return a snapshot of currently mounted guest EROFS mountpoints.
    pub fn mounted_erofs_mounts(&self) -> Result<Vec<GuestErofsMount>, RuntimeError> {
        let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "mounted_erofs_mounts",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Ok(guard.mounted_erofs.values().cloned().collect())
    }

    /// Return a snapshot of active per-container overlayfs mounts.
    pub fn active_overlays(
        &self,
    ) -> Result<BTreeMap<ContainerId, OverlayfsMountSpec>, RuntimeError> {
        let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "active_overlays",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Ok(guard.active_overlays.clone())
    }

    /// Inspect the exact [`ContainerdErofsPlan`] submitted to `create_crun_container`.
    pub fn submitted_plan(
        &self,
        container_id: &ContainerId,
    ) -> Result<Option<ContainerdErofsPlan>, RuntimeError> {
        let guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "submitted_plan",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Ok(guard.containers.get(container_id).map(|c| c.plan.clone()))
    }

    fn take_injected_failure(
        guard: &mut InMemoryGuestState,
        operation: &'static str,
    ) -> Result<(), RuntimeError> {
        if let Some(detail) = guard.injected_failures.remove(operation) {
            return Err(RuntimeError::Backend { operation, detail });
        }
        Ok(())
    }
}

impl GuestRuntimeTransport for InMemoryGuestTransport {
    fn mount_erofs_layers(
        &self,
        attachments: &[VirtioBlkAttachment],
        mounts: &[GuestErofsMount],
    ) -> Result<(), RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "mount_erofs_layers",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Self::take_injected_failure(&mut guard, "mount_erofs_layers")?;

        for att in attachments {
            if !att.read_only {
                return Err(RuntimeError::InvalidSpec {
                    detail: format!("virtio-blk attachment '{}' must be read-only", att.id),
                });
            }
            if let Some(existing) = guard.attachments.values().find(|other| {
                other.layer_id != att.layer_id
                    && (other.guest_device == att.guest_device || other.id == att.id)
            }) {
                return Err(RuntimeError::Backend {
                    operation: "mount_erofs_layers",
                    detail: format!(
                        "virtio-blk slot collision: device '{}' ({}) is already attached to layer '{}'",
                        att.id, att.guest_device, existing.layer_id
                    ),
                });
            }
            guard.attachments.insert(att.layer_id.clone(), att.clone());
        }
        for mount in mounts {
            guard
                .mounted_erofs
                .insert(mount.mount_point.clone(), mount.clone());
        }
        guard
            .operations
            .push(format!("mount_erofs_layers:{}", mounts.len()));
        Ok(())
    }

    fn unmount_erofs_layers(
        &self,
        attachments: &[VirtioBlkAttachment],
        mounts: &[GuestErofsMount],
    ) -> Result<(), RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "unmount_erofs_layers",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Self::take_injected_failure(&mut guard, "unmount_erofs_layers")?;

        for mount in mounts {
            if let Some((active_cid, _)) = guard
                .active_overlays
                .iter()
                .find(|(_, overlay)| overlay.lowerdirs.iter().any(|l| l == &mount.mount_point))
            {
                return Err(RuntimeError::Backend {
                    operation: "unmount_erofs_layers",
                    detail: format!(
                        "cannot unmount EROFS lowerdir '{}' while overlay for '{}' is still active",
                        mount.mount_point, active_cid
                    ),
                });
            }
        }

        for mount in mounts {
            guard.mounted_erofs.remove(&mount.mount_point);
        }
        for att in attachments {
            guard.attachments.remove(&att.layer_id);
        }
        guard
            .operations
            .push(format!("unmount_erofs_layers:{}", mounts.len()));
        Ok(())
    }

    fn setup_overlay(
        &self,
        container_id: &ContainerId,
        overlay: &OverlayfsMountSpec,
    ) -> Result<(), RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "setup_overlay",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Self::take_injected_failure(&mut guard, "setup_overlay")?;

        for lower in &overlay.lowerdirs {
            if !guard.mounted_erofs.contains_key(lower) {
                return Err(RuntimeError::Backend {
                    operation: "setup_overlay",
                    detail: format!("EROFS lowerdir '{lower}' is not mounted in guest"),
                });
            }
        }
        guard
            .active_overlays
            .insert(container_id.clone(), overlay.clone());
        guard
            .operations
            .push(format!("setup_overlay:{container_id}"));
        Ok(())
    }

    fn create_crun_container(&self, plan: &ContainerdErofsPlan) -> Result<(), RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "create_crun_container",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Self::take_injected_failure(&mut guard, "create_crun_container")?;

        if !guard.active_overlays.contains_key(&plan.container_id) {
            return Err(RuntimeError::Backend {
                operation: "create_crun_container",
                detail: format!(
                    "overlayfs not mounted for container '{}'",
                    plan.container_id
                ),
            });
        }
        if guard.containers.contains_key(&plan.container_id) {
            return Err(RuntimeError::ContainerAlreadyExists {
                name: plan.container_id.to_string(),
            });
        }

        guard.containers.insert(
            plan.container_id.clone(),
            InMemoryCrunContainer {
                plan: plan.clone(),
                state: ContainerState::Created,
                pid: None,
                stats: ContainerStats::default(),
            },
        );
        guard
            .operations
            .push(format!("create_crun_container:{}", plan.container_id));
        Ok(())
    }

    fn start_crun_container(&self, container_id: &ContainerId) -> Result<u32, RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "start_crun_container",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Self::take_injected_failure(&mut guard, "start_crun_container")?;

        let pid = guard.next_pid;
        let Some(ctr) = guard.containers.get_mut(container_id) else {
            return Err(RuntimeError::ContainerNotFound {
                container_id: container_id.to_string(),
            });
        };
        if ctr.state == ContainerState::Running {
            return Err(RuntimeError::InvalidState {
                container_id: container_id.to_string(),
                detail: "crun container is already running".to_owned(),
            });
        }
        ctr.state = ContainerState::Running;
        ctr.pid = Some(pid);
        ctr.stats = ContainerStats {
            cpu_usage_usec: 2_000,
            memory_current_bytes: 12 * 1024 * 1024,
            memory_peak_bytes: 12 * 1024 * 1024,
            pids_current: 1,
        };
        guard.next_pid = pid.saturating_add(1);
        guard
            .operations
            .push(format!("start_crun_container:{container_id}"));
        Ok(pid)
    }

    fn stop_crun_container(
        &self,
        container_id: &ContainerId,
        _timeout_secs: u32,
    ) -> Result<i32, RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "stop_crun_container",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Self::take_injected_failure(&mut guard, "stop_crun_container")?;

        let Some(ctr) = guard.containers.get_mut(container_id) else {
            return Err(RuntimeError::ContainerNotFound {
                container_id: container_id.to_string(),
            });
        };
        if ctr.state != ContainerState::Running {
            return Err(RuntimeError::InvalidState {
                container_id: container_id.to_string(),
                detail: "crun container is not running".to_owned(),
            });
        }
        ctr.state = ContainerState::Stopped { exit_code: 0 };
        ctr.pid = None;
        ctr.stats.pids_current = 0;
        ctr.stats.memory_current_bytes = 0;
        guard
            .operations
            .push(format!("stop_crun_container:{container_id}"));
        Ok(0)
    }

    fn remove_crun_container(
        &self,
        container_id: &ContainerId,
        force: bool,
    ) -> Result<(), RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "remove_crun_container",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Self::take_injected_failure(&mut guard, "remove_crun_container")?;

        let Some(ctr) = guard.containers.get(container_id) else {
            return Err(RuntimeError::ContainerNotFound {
                container_id: container_id.to_string(),
            });
        };
        if ctr.state == ContainerState::Running && !force {
            return Err(RuntimeError::InvalidState {
                container_id: container_id.to_string(),
                detail: "cannot remove running crun container without force=true".to_owned(),
            });
        }
        guard.containers.remove(container_id);
        guard
            .operations
            .push(format!("remove_crun_container:{container_id}"));
        Ok(())
    }

    fn inspect_crun_container(
        &self,
        container_id: &ContainerId,
    ) -> Result<GuestContainerStatus, RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "inspect_crun_container",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Self::take_injected_failure(&mut guard, "inspect_crun_container")?;

        let Some(ctr) = guard.containers.get(container_id) else {
            return Err(RuntimeError::ContainerNotFound {
                container_id: container_id.to_string(),
            });
        };
        let status = GuestContainerStatus {
            state: ctr.state,
            pid: ctr.pid,
        };
        guard
            .operations
            .push(format!("inspect_crun_container:{container_id}"));
        Ok(status)
    }

    fn exec_crun_container(
        &self,
        container_id: &ContainerId,
        spec: &ExecSpec,
    ) -> Result<ExecResult, RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "exec_crun_container",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Self::take_injected_failure(&mut guard, "exec_crun_container")?;

        let Some(ctr) = guard.containers.get_mut(container_id) else {
            return Err(RuntimeError::ContainerNotFound {
                container_id: container_id.to_string(),
            });
        };
        if ctr.state != ContainerState::Running {
            return Err(RuntimeError::InvalidState {
                container_id: container_id.to_string(),
                detail: "cannot exec in non-running crun container".to_owned(),
            });
        }
        ctr.stats.cpu_usage_usec = ctr.stats.cpu_usage_usec.saturating_add(750);

        let result = guard
            .exec_stubs
            .get(&spec.command)
            .cloned()
            .unwrap_or_else(|| ExecResult {
                exit_code: 0,
                stdout: format!("crun-exec:{}\n", spec.command.join(" ")).into_bytes(),
                stderr: Vec::new(),
            });
        guard.operations.push(format!(
            "exec_crun_container:{container_id}:{}",
            spec.command.join(" ")
        ));
        Ok(result)
    }

    fn stats_crun_container(
        &self,
        container_id: &ContainerId,
    ) -> Result<ContainerStats, RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "stats_crun_container",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Self::take_injected_failure(&mut guard, "stats_crun_container")?;

        let Some(ctr) = guard.containers.get(container_id) else {
            return Err(RuntimeError::ContainerNotFound {
                container_id: container_id.to_string(),
            });
        };
        let stats = ctr.stats;
        guard
            .operations
            .push(format!("stats_crun_container:{container_id}"));
        Ok(stats)
    }

    fn teardown_overlay(
        &self,
        container_id: &ContainerId,
        _overlay: &OverlayfsMountSpec,
    ) -> Result<(), RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "teardown_overlay",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Self::take_injected_failure(&mut guard, "teardown_overlay")?;

        guard.active_overlays.remove(container_id);
        guard
            .operations
            .push(format!("teardown_overlay:{container_id}"));
        Ok(())
    }

    fn run_buildkit(&self, spec: &BuildSpec) -> Result<ImageDigest, RuntimeError> {
        let mut guard = self.state.lock().map_err(|_| RuntimeError::Backend {
            operation: "run_buildkit",
            detail: "in-memory transport lock poisoned".to_owned(),
        })?;
        Self::take_injected_failure(&mut guard, "run_buildkit")?;

        let mut hasher = Sha256::new();
        hasher.update(b"hack-containerd-buildkit-v1:");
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
        guard.operations.push(format!("run_buildkit:{digest}"));
        Ok(digest)
    }
}
