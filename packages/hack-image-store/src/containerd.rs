//! Deterministic `containerd 2.2+` EROFS snapshotter + `crun` OCI 1.1 mount planner.
//!
//! Translates a [`PreparedImage`] (ordered base-to-top shared host EROFS layers) and a
//! [`ContainerSpec`] into a validated, deterministic host+guest execution plan:
//!
//! 1. [`VirtioBlkAttachment`]: read-only `virtio-blk` disk specifications (`erofs-0`,
//!    `erofs-1`, ...) matching `hack-vmm`'s `DiskSpec` contract.
//! 2. [`GuestErofsMount`]: read-only guest `erofs` mount instructions
//!    (`/run/hack-erofs/<layer_id>`) via `virtio-blk` or fscache `fsid=`.
//! 3. [`OverlayfsMountSpec`]: Linux `overlayfs` mount spec with `lowerdir=` ordered
//!    **topmost-first** (reverse of OCI base-to-top order) and writable `upperdir`/`workdir`
//!    under `/storage/overlay/<container_id>`.
//! 4. [`OciRuntimeSpec`]: minimal, validated OCI Runtime Spec `1.1.0` `config.json`
//!    targeting `crun` with non-root least-privilege defaults (`uid=1000`, `gid=1000`,
//!    `noNewPrivileges=true`, empty capabilities, bounded rlimits, masked/readonly kernel
//!    paths, and cgroup v2 CPU/memory limits).
//!
//! ## Kernel Page-Size Compatibility
//! [`ContainerdErofsPlan::plan_verified`] verifies each on-disk EROFS layer header and
//! checks [`ErofsBlockSize::is_compatible_with_guest_page_size`] against the target guest
//! kernel page size (`4 KiB` for Hack's current Linux `6.18.60` guest kernel or `16 KiB`
//! for Wave 3's custom arm64 kernel), rejecting incompatible 16 KiB layers on 4 KiB guests
//! before VM boot.

use crate::erofs::{ErofsBlockSize, verify_erofs_header};
use crate::error::RuntimeError;
use crate::index::{format_sha256_digest, parse_blob_filename};
use crate::runtime::{ContainerId, ContainerSpec, ImageDigest, PreparedImage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// OCI Runtime Specification version emitted in `config.json`.
pub const OCI_RUNTIME_SPEC_VERSION: &str = "1.1.0";
/// Default guest directory where read-only EROFS layers are mounted.
pub const DEFAULT_GUEST_EROFS_ROOT: &str = "/run/hack-erofs";
/// Default guest directory for writable per-container overlayfs upper/work/merged dirs.
pub const DEFAULT_GUEST_OVERLAY_ROOT: &str = "/storage/overlay";
/// Default guest directory for `crun` OCI bundle directories (`config.json`).
pub const DEFAULT_GUEST_BUNDLE_ROOT: &str = "/run/hack-containers";
/// Default non-root container UID enforced by [`OciRuntimeSpec`].
pub const DEFAULT_NON_ROOT_UID: u32 = 1000;
/// Default non-root container GID enforced by [`OciRuntimeSpec`].
pub const DEFAULT_NON_ROOT_GID: u32 = 1000;
/// Default Linux CFS period in microseconds (`100ms`).
pub const DEFAULT_CPU_PERIOD_MICROS: u64 = 100_000;
/// Default `PATH` environment variable injected when `ContainerSpec::env` omits `PATH`.
pub const DEFAULT_CONTAINER_PATH: &str =
    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Maximum EROFS layers permitted in a single container plan (aligns with `hack-vmm` disk ceiling).
pub const MAX_PLAN_LAYERS: usize = 32;
/// Maximum combined `command + args` entries permitted in [`OciProcess::args`].
pub const MAX_PLAN_ARGS: usize = 256;
/// Maximum environment variables permitted in [`OciProcess::env`].
pub const MAX_PLAN_ENV: usize = 256;
/// Maximum user bind mounts permitted in [`ContainerSpec::mounts`].
pub const MAX_PLAN_MOUNTS: usize = 64;
/// Maximum POSIX rlimits permitted in [`OciProcess::rlimits`].
pub const MAX_PLAN_RLIMITS: usize = 32;

/// How shared immutable EROFS layers are attached and mounted inside the guest VM.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ErofsMountMode {
    /// Attach each `.erofs` blob as a read-only `virtio-blk` disk (`erofs-0`, `erofs-1`, ...)
    /// and mount `/dev/vd*` inside the guest (`mount -t erofs -o ro <dev> <mount_point>`).
    #[default]
    VirtioBlk,
    /// Mount EROFS layers via Linux fscache / share-domain (`mount -t erofs -o ro,fsid=<id> none <mount_point>`).
    Fscache {
        /// Optional prefix prepended to each layer's `fsid` option value.
        #[serde(default)]
        fsid_prefix: String,
    },
}

/// Container process user identity for [`OciProcess`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OciUser {
    /// Container user ID (defaults to non-root [`DEFAULT_NON_ROOT_UID`] = `1000`).
    pub uid: u32,
    /// Container group ID (defaults to non-root [`DEFAULT_NON_ROOT_GID`] = `1000`).
    pub gid: u32,
    /// Optional supplementary group IDs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_gids: Vec<u32>,
}

impl Default for OciUser {
    fn default() -> Self {
        Self {
            uid: DEFAULT_NON_ROOT_UID,
            gid: DEFAULT_NON_ROOT_GID,
            additional_gids: Vec::new(),
        }
    }
}

/// POSIX resource limit entry inside OCI `process.rlimits`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OciRlimit {
    /// POSIX rlimit name (e.g. `"RLIMIT_NOFILE"`).
    #[serde(rename = "type")]
    pub rlimit_type: String,
    /// Hard limit ceiling.
    pub hard: u64,
    /// Soft limit value (`soft <= hard`).
    pub soft: u64,
}

/// Configuration options for [`ContainerdErofsPlan::plan`] and [`ContainerdErofsPlan::plan_verified`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerdPlanOptions {
    /// Target guest kernel page size used for EROFS compatibility validation
    /// (`block_size <= guest_page_size`). Defaults to [`ErofsBlockSize::Kib16`].
    pub guest_page_size: ErofsBlockSize,
    /// EROFS guest mount strategy (`VirtioBlk` or `Fscache`).
    pub mount_mode: ErofsMountMode,
    /// Starting guest `virtio-blk` index (`0` => `/dev/vda`, `1` => `/dev/vdb`).
    /// Defaults to `1`, reserving `/dev/vda` for the guest's writable storage/root disk.
    pub guest_blk_start_index: usize,
    /// Base directory inside the guest where EROFS layers are mounted.
    pub guest_erofs_root: String,
    /// Base directory inside the guest for container overlayfs `upper`/`work`/`merged`.
    pub guest_overlay_root: String,
    /// Base directory inside the guest for `crun` OCI bundle directories.
    pub guest_bundle_root: String,
    /// Process UID/GID (defaults to non-root `1000:1000`).
    pub user: OciUser,
    /// Enforce `noNewPrivileges: true` (default `true`).
    pub no_new_privileges: bool,
    /// Optional explicit rlimit overrides (defaults to bounded `RLIMIT_NOFILE` + `RLIMIT_NPROC`).
    pub rlimits: Vec<OciRlimit>,
}

impl Default for ContainerdPlanOptions {
    fn default() -> Self {
        Self {
            guest_page_size: ErofsBlockSize::Kib16,
            mount_mode: ErofsMountMode::VirtioBlk,
            guest_blk_start_index: 1,
            guest_erofs_root: DEFAULT_GUEST_EROFS_ROOT.to_owned(),
            guest_overlay_root: DEFAULT_GUEST_OVERLAY_ROOT.to_owned(),
            guest_bundle_root: DEFAULT_GUEST_BUNDLE_ROOT.to_owned(),
            user: OciUser::default(),
            no_new_privileges: true,
            rlimits: default_rlimits(),
        }
    }
}

impl ContainerdPlanOptions {
    /// Preset options targeting Hack's current 4 KiB-page Linux guest kernel (`PAGESIZE = 4096`).
    pub fn guest_4k() -> Self {
        Self {
            guest_page_size: ErofsBlockSize::Kib4,
            ..Self::default()
        }
    }

    /// Preset options targeting Wave 3's 16 KiB-page Apple Silicon Linux guest kernel (`PAGESIZE = 16384`).
    pub fn guest_16k() -> Self {
        Self {
            guest_page_size: ErofsBlockSize::Kib16,
            ..Self::default()
        }
    }
}

/// Read-only `virtio-blk` disk attachment matching `hack-vmm`'s `DiskSpec` contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtioBlkAttachment {
    /// Deterministic block device identifier (`"erofs-0"`, `"erofs-1"`, ...).
    pub id: String,
    /// Host path to the immutable `.erofs` image blob.
    pub path: PathBuf,
    /// Always `true` for shared immutable EROFS layer blobs.
    pub read_only: bool,
    /// Expected Linux guest block device path (e.g. `"/dev/vdb"`, `"/dev/vdc"`).
    pub guest_device: String,
    /// Safe 64-char hex layer identifier corresponding to this attachment.
    pub layer_id: String,
}

/// Mount source for a read-only EROFS layer inside the guest VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ErofsMountSource {
    /// Mount directly from a read-only `virtio-blk` device.
    BlockDevice {
        /// Deterministic virtio-blk device ID (`"erofs-0"`, ...).
        device_id: String,
        /// Guest block device path (e.g. `"/dev/vdb"`).
        device_path: String,
    },
    /// Mount via Linux `erofs` fscache (`mount -t erofs -o ro,fsid=...`).
    Fscache {
        /// Deterministic `fsid` value passed to `-o ro,fsid=<fsid>`.
        fsid: String,
    },
}

/// Guest mount specification for a single immutable EROFS layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestErofsMount {
    /// Zero-based index in OCI base-to-top layer order.
    pub layer_index: usize,
    /// Safe 64-char hex layer identifier (no colons, commas, or slashes).
    pub layer_id: String,
    /// Mount source (`BlockDevice` or `Fscache`).
    pub source: ErofsMountSource,
    /// Guest mountpoint (`/run/hack-erofs/<layer_id>`).
    pub mount_point: String,
    /// Filesystem type (`"erofs"`).
    pub fs_type: String,
    /// Mount option flags (e.g. `["ro"]` or `["ro", "fsid=..."]`).
    pub options: Vec<String>,
    /// Ready-to-execute `mount` argv vector for the guest agent / snapshotter.
    pub mount_argv: Vec<String>,
}

/// Linux `overlayfs` mount specification combining immutable EROFS lower layers with
/// a per-container writable upper layer on guest storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayfsMountSpec {
    /// Ordered read-only lower directories, **topmost layer first** (`[top, ..., base]`).
    pub lowerdirs: Vec<String>,
    /// Writable upper directory on guest storage (`/storage/overlay/<container_id>/upper`).
    pub upperdir: String,
    /// Overlayfs work directory on the same filesystem (`/storage/overlay/<container_id>/work`).
    pub workdir: String,
    /// Merged container rootfs mountpoint (`/storage/overlay/<container_id>/merged`).
    pub merged_dir: String,
    /// Linux `overlay` mount options string (`lowerdir=...,upperdir=...,workdir=...`).
    pub mount_options: String,
    /// Ready-to-execute `mount` argv vector for mounting the overlay rootfs.
    pub mount_argv: Vec<String>,
}

/// OCI 1.1 `root` filesystem object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OciRoot {
    /// Absolute path to the merged container rootfs.
    pub path: String,
    /// Whether the root filesystem is mounted read-only.
    pub readonly: bool,
}

/// OCI 1.1 Linux process capability sets.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OciCapabilities {
    /// Bounding capability set.
    pub bounding: Vec<String>,
    /// Effective capability set.
    pub effective: Vec<String>,
    /// Inheritable capability set.
    pub inheritable: Vec<String>,
    /// Permitted capability set.
    pub permitted: Vec<String>,
    /// Ambient capability set.
    pub ambient: Vec<String>,
}

/// OCI 1.1 `process` object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OciProcess {
    /// Whether a PTY terminal is attached.
    pub terminal: bool,
    /// Container process UID/GID identity.
    pub user: OciUser,
    /// Combined entrypoint + arguments vector.
    pub args: Vec<String>,
    /// Deterministic sorted `KEY=VALUE` environment list.
    pub env: Vec<String>,
    /// Absolute working directory inside the container.
    pub cwd: String,
    /// Linux capability sets.
    pub capabilities: OciCapabilities,
    /// Bounded POSIX resource limits.
    pub rlimits: Vec<OciRlimit>,
    /// Prevent privilege escalation via `execve` (setuid/file caps).
    pub no_new_privileges: bool,
}

/// OCI 1.1 filesystem mount entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OciMount {
    /// Absolute target path inside the container.
    pub destination: String,
    /// Filesystem type (`"proc"`, `"tmpfs"`, `"bind"`, etc.).
    #[serde(rename = "type")]
    pub mount_type: String,
    /// Source path or pseudo-filesystem name.
    pub source: String,
    /// Mount options.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

/// OCI 1.1 Linux namespace entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OciNamespace {
    /// Namespace kind (`"pid"`, `"network"`, `"ipc"`, `"uts"`, `"mount"`, `"cgroup"`).
    #[serde(rename = "type")]
    pub ns_type: String,
}

/// OCI 1.1 Linux cgroup memory limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OciMemoryResources {
    /// Hard memory limit in bytes.
    pub limit: i64,
}

/// OCI 1.1 Linux cgroup CPU quota limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OciCpuResources {
    /// CPU quota in microseconds per `period`.
    pub quota: i64,
    /// CFS period in microseconds (`100_000`).
    pub period: u64,
}

/// OCI 1.1 Linux cgroup resources block.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OciLinuxResources {
    /// Optional memory hard limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<OciMemoryResources>,
    /// Optional CPU CFS quota/period limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu: Option<OciCpuResources>,
}

/// OCI 1.1 `linux` platform configuration block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OciLinux {
    /// Linux namespaces isolated for the container.
    pub namespaces: Vec<OciNamespace>,
    /// Optional cgroup v2 CPU/memory resource limits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resources: Option<OciLinuxResources>,
    /// Kernel procfs/sysfs paths masked from the container.
    pub masked_paths: Vec<String>,
    /// Kernel procfs/sysfs paths remounted read-only inside the container.
    pub readonly_paths: Vec<String>,
}

/// Minimal, validated OCI Runtime Specification `1.1.0` (`config.json`) targeting `crun`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OciRuntimeSpec {
    /// OCI runtime specification version (`"1.1.0"`).
    pub oci_version: String,
    /// Merged overlayfs container rootfs.
    pub root: OciRoot,
    /// Sanitized container hostname.
    pub hostname: String,
    /// Container process definition (non-root default, least-privilege caps, rlimits).
    pub process: OciProcess,
    /// Standard OCI pseudo-filesystems plus validated user bind mounts.
    pub mounts: Vec<OciMount>,
    /// Linux namespaces, cgroup limits, and procfs/sysfs hardening.
    pub linux: OciLinux,
    /// Deterministic metadata annotations.
    pub annotations: BTreeMap<String, String>,
}

impl OciRuntimeSpec {
    /// Serialize this OCI 1.1 runtime spec as pretty-printed `config.json`.
    pub fn to_json_pretty(&self) -> Result<String, RuntimeError> {
        serde_json::to_string_pretty(self).map_err(|err| RuntimeError::Backend {
            operation: "serialize_oci_spec",
            detail: err.to_string(),
        })
    }
}

/// Complete deterministic `containerd 2.2+` EROFS snapshotter + `crun` execution plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerdErofsPlan {
    /// Validated container identifier.
    pub container_id: ContainerId,
    /// Container name from [`ContainerSpec::name`].
    pub container_name: String,
    /// Backing prepared image digest.
    pub image_digest: ImageDigest,
    /// Human-readable image reference.
    pub image_ref: String,
    /// Deterministic snapshot key from [`PreparedImage::snapshot_key`].
    pub snapshot_key: String,
    /// Guest OCI bundle directory where `config.json` is written for `crun`.
    pub bundle_dir: String,
    /// Read-only `virtio-blk` attachments (`erofs-0`, `erofs-1`, ...); empty in `Fscache` mode.
    pub virtio_blk_attachments: Vec<VirtioBlkAttachment>,
    /// Ordered base-to-top guest `erofs` layer mounts (`/run/hack-erofs/<layer_id>`).
    pub guest_erofs_mounts: Vec<GuestErofsMount>,
    /// Overlayfs mount combining topmost-first EROFS lowerdirs with writable guest upperdir.
    pub overlayfs_mount: OverlayfsMountSpec,
    /// Validated OCI 1.1 `config.json` spec for `crun`.
    pub oci_spec: OciRuntimeSpec,
}

impl ContainerdErofsPlan {
    /// Build a deterministic `containerd` EROFS + `crun` plan without reading layer files on disk.
    ///
    /// Validates all container/image/path/mount/rlimit bounds and constructs:
    /// - deterministic read-only `virtio-blk` device attachments (`erofs-0`, ...)
    /// - guest EROFS mounts (`/run/hack-erofs/<layer_id>`)
    /// - overlayfs mount with `lowerdirs` ordered **topmost-first**
    /// - OCI 1.1 `config.json` with non-root defaults for `crun`.
    pub fn plan(
        prepared: &PreparedImage,
        container_id: &ContainerId,
        spec: &ContainerSpec,
        options: &ContainerdPlanOptions,
    ) -> Result<Self, RuntimeError> {
        validate_plan_inputs(prepared, container_id, spec, options)?;

        let mut virtio_blk_attachments = Vec::new();
        let mut guest_erofs_mounts = Vec::with_capacity(prepared.erofs_layers.len());

        for (idx, layer_path) in prepared.erofs_layers.iter().enumerate() {
            let layer_id = derive_safe_layer_id(layer_path, idx);
            let mount_point = format!(
                "{}/{}",
                options.guest_erofs_root.trim_end_matches('/'),
                layer_id
            );
            validate_overlay_safe_path(&mount_point, "erofs mount_point")?;

            let (source, mount_options, mount_argv) = match &options.mount_mode {
                ErofsMountMode::VirtioBlk => {
                    let device_id = format!("erofs-{idx}");
                    let guest_device = virtio_blk_device_path(
                        options
                            .guest_blk_start_index
                            .checked_add(idx)
                            .ok_or_else(|| RuntimeError::InvalidSpec {
                                detail: "guest_blk_start_index overflowed".to_owned(),
                            })?,
                    );
                    virtio_blk_attachments.push(VirtioBlkAttachment {
                        id: device_id.clone(),
                        path: layer_path.clone(),
                        read_only: true,
                        guest_device: guest_device.clone(),
                        layer_id: layer_id.clone(),
                    });
                    let opts = vec!["ro".to_owned()];
                    let argv = vec![
                        "mount".to_owned(),
                        "-t".to_owned(),
                        "erofs".to_owned(),
                        "-o".to_owned(),
                        opts.join(","),
                        guest_device.clone(),
                        mount_point.clone(),
                    ];
                    (
                        ErofsMountSource::BlockDevice {
                            device_id,
                            device_path: guest_device,
                        },
                        opts,
                        argv,
                    )
                }
                ErofsMountMode::Fscache { fsid_prefix } => {
                    let fsid = if fsid_prefix.is_empty() {
                        layer_id.clone()
                    } else {
                        format!("{fsid_prefix}{layer_id}")
                    };
                    validate_mount_option_token(&fsid, "erofs fsid")?;
                    let opts = vec!["ro".to_owned(), format!("fsid={fsid}")];
                    let argv = vec![
                        "mount".to_owned(),
                        "-t".to_owned(),
                        "erofs".to_owned(),
                        "-o".to_owned(),
                        opts.join(","),
                        "none".to_owned(),
                        mount_point.clone(),
                    ];
                    (ErofsMountSource::Fscache { fsid }, opts, argv)
                }
            };

            guest_erofs_mounts.push(GuestErofsMount {
                layer_index: idx,
                layer_id,
                source,
                mount_point,
                fs_type: "erofs".to_owned(),
                options: mount_options,
                mount_argv,
            });
        }

        // Linux overlayfs evaluates lowerdir left-to-right (topmost layer first).
        let lowerdirs: Vec<String> = guest_erofs_mounts
            .iter()
            .rev()
            .map(|m| m.mount_point.clone())
            .collect();

        let overlay_base = format!(
            "{}/{}",
            options.guest_overlay_root.trim_end_matches('/'),
            container_id.as_str()
        );
        let upperdir = format!("{overlay_base}/upper");
        let workdir = format!("{overlay_base}/work");
        let merged_dir = format!("{overlay_base}/merged");
        validate_overlay_safe_path(&upperdir, "overlayfs upperdir")?;
        validate_overlay_safe_path(&workdir, "overlayfs workdir")?;
        validate_overlay_safe_path(&merged_dir, "overlayfs merged_dir")?;

        let mount_options = format!(
            "lowerdir={},upperdir={},workdir={}",
            lowerdirs.join(":"),
            upperdir,
            workdir
        );
        let overlay_argv = vec![
            "mount".to_owned(),
            "-t".to_owned(),
            "overlay".to_owned(),
            "overlay".to_owned(),
            "-o".to_owned(),
            mount_options.clone(),
            merged_dir.clone(),
        ];
        let overlayfs_mount = OverlayfsMountSpec {
            lowerdirs,
            upperdir,
            workdir,
            merged_dir: merged_dir.clone(),
            mount_options,
            mount_argv: overlay_argv,
        };

        let bundle_dir = format!(
            "{}/{}",
            options.guest_bundle_root.trim_end_matches('/'),
            container_id.as_str()
        );
        let oci_spec = build_oci_runtime_spec(prepared, spec, options, &merged_dir)?;

        Ok(Self {
            container_id: container_id.clone(),
            container_name: spec.name.clone(),
            image_digest: prepared.image_digest.clone(),
            image_ref: prepared.image_ref.clone(),
            snapshot_key: prepared.snapshot_key.clone(),
            bundle_dir,
            virtio_blk_attachments,
            guest_erofs_mounts,
            overlayfs_mount,
            oci_spec,
        })
    }

    /// Build a plan AND verify every on-disk EROFS layer header against
    /// `options.guest_page_size` (enforcing Linux `erofs`'s `block_size <= PAGE_SIZE` rule).
    pub fn plan_verified(
        prepared: &PreparedImage,
        container_id: &ContainerId,
        spec: &ContainerSpec,
        options: &ContainerdPlanOptions,
    ) -> Result<Self, RuntimeError> {
        let plan = Self::plan(prepared, container_id, spec, options)?;
        for layer_path in &prepared.erofs_layers {
            let header =
                verify_erofs_header(layer_path).map_err(|source| RuntimeError::InvalidLayer {
                    path: layer_path.clone(),
                    source,
                })?;
            let Some(layer_block_size) = header.block_size_enum() else {
                return Err(RuntimeError::InvalidSpec {
                    detail: format!(
                        "unsupported EROFS block size {} bytes in {}",
                        header.block_size,
                        layer_path.display()
                    ),
                });
            };
            if !layer_block_size.is_compatible_with_guest_page_size(options.guest_page_size) {
                return Err(RuntimeError::InvalidSpec {
                    detail: format!(
                        "EROFS layer {} has {} blocks, which exceeds guest kernel page size {} (Linux erofs requires block_size <= PAGE_SIZE)",
                        layer_path.display(),
                        layer_block_size.human_label(),
                        options.guest_page_size.human_label()
                    ),
                });
            }
        }
        Ok(plan)
    }

    /// Deterministic `crun create` argv vector for launching this bundle inside the guest.
    pub fn crun_create_argv(&self) -> Vec<String> {
        vec![
            "crun".to_owned(),
            "create".to_owned(),
            "--bundle".to_owned(),
            self.bundle_dir.clone(),
            self.container_id.as_str().to_owned(),
        ]
    }

    /// Deterministic `crun start` argv vector for starting the created container.
    pub fn crun_start_argv(&self) -> Vec<String> {
        vec![
            "crun".to_owned(),
            "start".to_owned(),
            self.container_id.as_str().to_owned(),
        ]
    }

    /// Serialize the full plan as pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, RuntimeError> {
        serde_json::to_string_pretty(self).map_err(|err| RuntimeError::Backend {
            operation: "serialize_containerd_plan",
            detail: err.to_string(),
        })
    }
}

fn validate_plan_inputs(
    prepared: &PreparedImage,
    container_id: &ContainerId,
    spec: &ContainerSpec,
    options: &ContainerdPlanOptions,
) -> Result<(), RuntimeError> {
    if spec.image_digest != prepared.image_digest {
        return Err(RuntimeError::InvalidSpec {
            detail: format!(
                "container spec image_digest '{}' does not match prepared image '{}'",
                spec.image_digest, prepared.image_digest
            ),
        });
    }
    if spec.name.trim().is_empty() || spec.name.len() > 128 {
        return Err(RuntimeError::InvalidSpec {
            detail: "container name must be non-empty and at most 128 bytes".to_owned(),
        });
    }
    if spec.name.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return Err(RuntimeError::InvalidSpec {
            detail: "container name contains control characters".to_owned(),
        });
    }
    validate_safe_single_component(container_id.as_str(), "container_id")?;

    if prepared.erofs_layers.is_empty() {
        return Err(RuntimeError::InvalidSpec {
            detail: "prepared image must contain at least one EROFS layer".to_owned(),
        });
    }
    if prepared.erofs_layers.len() > MAX_PLAN_LAYERS {
        return Err(RuntimeError::InvalidSpec {
            detail: format!(
                "prepared image has {} layers, exceeding max {MAX_PLAN_LAYERS}",
                prepared.erofs_layers.len()
            ),
        });
    }
    for layer in &prepared.erofs_layers {
        if layer.as_os_str().is_empty() {
            return Err(RuntimeError::InvalidSpec {
                detail: "EROFS layer path must not be empty".to_owned(),
            });
        }
    }

    validate_overlay_safe_path(&options.guest_erofs_root, "guest_erofs_root")?;
    validate_overlay_safe_path(&options.guest_overlay_root, "guest_overlay_root")?;
    validate_absolute_clean_path(&options.guest_bundle_root, "guest_bundle_root")?;

    if let ErofsMountMode::Fscache { fsid_prefix } = &options.mount_mode
        && !fsid_prefix.is_empty()
    {
        validate_mount_option_token(fsid_prefix, "fsid_prefix")?;
    }

    if spec.command.is_empty() {
        return Err(RuntimeError::InvalidSpec {
            detail: "container command must not be empty".to_owned(),
        });
    }
    let total_args = spec.command.len().saturating_add(spec.args.len());
    if total_args > MAX_PLAN_ARGS {
        return Err(RuntimeError::InvalidSpec {
            detail: format!("command + args length {total_args} exceeds max {MAX_PLAN_ARGS}"),
        });
    }
    for arg in spec.command.iter().chain(spec.args.iter()) {
        if arg.contains('\0') {
            return Err(RuntimeError::InvalidSpec {
                detail: "container process arg contains NUL byte".to_owned(),
            });
        }
    }

    if spec.env.len() > MAX_PLAN_ENV {
        return Err(RuntimeError::InvalidSpec {
            detail: format!("env count {} exceeds max {MAX_PLAN_ENV}", spec.env.len()),
        });
    }
    for (k, v) in &spec.env {
        if k.is_empty() || k.contains('=') || k.bytes().any(|b| b < 0x20 || b == 0x7F) {
            return Err(RuntimeError::InvalidSpec {
                detail: format!("invalid environment variable key '{k}'"),
            });
        }
        if v.contains('\0') {
            return Err(RuntimeError::InvalidSpec {
                detail: format!("environment variable '{k}' value contains NUL byte"),
            });
        }
    }

    if let Some(cwd) = &spec.working_dir {
        validate_absolute_clean_path(cwd, "working_dir")?;
    }

    if spec.mounts.len() > MAX_PLAN_MOUNTS {
        return Err(RuntimeError::InvalidSpec {
            detail: format!(
                "mount count {} exceeds max {MAX_PLAN_MOUNTS}",
                spec.mounts.len()
            ),
        });
    }
    for m in &spec.mounts {
        if m.source.as_os_str().is_empty() {
            return Err(RuntimeError::InvalidSpec {
                detail: "mount source path must not be empty".to_owned(),
            });
        }
        let source_str = m.source.to_string_lossy();
        if source_str.contains('\0') {
            return Err(RuntimeError::InvalidSpec {
                detail: "mount source path contains NUL byte".to_owned(),
            });
        }
        validate_absolute_clean_path(&m.target, "mount target")?;
    }

    if options.rlimits.len() > MAX_PLAN_RLIMITS {
        return Err(RuntimeError::InvalidSpec {
            detail: format!(
                "rlimit count {} exceeds max {MAX_PLAN_RLIMITS}",
                options.rlimits.len()
            ),
        });
    }
    for rlimit in &options.rlimits {
        if !rlimit.rlimit_type.starts_with("RLIMIT_")
            || rlimit
                .rlimit_type
                .bytes()
                .any(|b| !(b.is_ascii_uppercase() || b == b'_'))
        {
            return Err(RuntimeError::InvalidSpec {
                detail: format!("invalid rlimit type '{}'", rlimit.rlimit_type),
            });
        }
        if rlimit.soft == 0 || rlimit.hard == 0 || rlimit.soft > rlimit.hard {
            return Err(RuntimeError::InvalidSpec {
                detail: format!(
                    "invalid rlimit '{}' bounds: soft={}, hard={}",
                    rlimit.rlimit_type, rlimit.soft, rlimit.hard
                ),
            });
        }
    }

    if let Some(mem) = spec.memory_limit_bytes
        && (mem == 0 || mem > i64::MAX as u64)
    {
        return Err(RuntimeError::InvalidSpec {
            detail: format!("invalid memory_limit_bytes {mem}"),
        });
    }
    if let Some(cpu) = spec.cpu_quota_micros
        && (cpu == 0 || cpu > i64::MAX as u64)
    {
        return Err(RuntimeError::InvalidSpec {
            detail: format!("invalid cpu_quota_micros {cpu}"),
        });
    }

    Ok(())
}

fn build_oci_runtime_spec(
    prepared: &PreparedImage,
    spec: &ContainerSpec,
    options: &ContainerdPlanOptions,
    merged_dir: &str,
) -> Result<OciRuntimeSpec, RuntimeError> {
    let mut args = Vec::with_capacity(spec.command.len() + spec.args.len());
    args.extend(spec.command.iter().cloned());
    args.extend(spec.args.iter().cloned());

    let mut env_map = spec.env.clone();
    env_map
        .entry("PATH".to_owned())
        .or_insert_with(|| DEFAULT_CONTAINER_PATH.to_owned());
    let env: Vec<String> = env_map
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();

    let cwd = spec.working_dir.clone().unwrap_or_else(|| "/".to_owned());

    // Least-privilege capabilities: non-root users receive empty capability sets by default.
    let capabilities = if options.user.uid == 0 {
        minimal_root_capabilities()
    } else {
        OciCapabilities::default()
    };

    let mut mounts = default_oci_mounts();
    for m in &spec.mounts {
        let rw_opt = if m.read_only { "ro" } else { "rw" };
        mounts.push(OciMount {
            destination: m.target.clone(),
            mount_type: "bind".to_owned(),
            source: m.source.to_string_lossy().into_owned(),
            options: vec!["rbind".to_owned(), rw_opt.to_owned()],
        });
    }

    let resources = if spec.memory_limit_bytes.is_some() || spec.cpu_quota_micros.is_some() {
        Some(OciLinuxResources {
            memory: spec.memory_limit_bytes.map(|limit| OciMemoryResources {
                limit: limit as i64,
            }),
            cpu: spec.cpu_quota_micros.map(|quota| OciCpuResources {
                quota: quota as i64,
                period: DEFAULT_CPU_PERIOD_MICROS,
            }),
        })
    } else {
        None
    };

    let mut annotations = spec.labels.clone();
    annotations.insert(
        "io.hack-local.image.digest".to_owned(),
        prepared.image_digest.as_str().to_owned(),
    );
    annotations.insert(
        "io.hack-local.image.ref".to_owned(),
        prepared.image_ref.clone(),
    );
    annotations.insert(
        "io.hack-local.snapshot.key".to_owned(),
        prepared.snapshot_key.clone(),
    );
    annotations.insert("io.hack-local.runtime".to_owned(), "crun".to_owned());

    Ok(OciRuntimeSpec {
        oci_version: OCI_RUNTIME_SPEC_VERSION.to_owned(),
        root: OciRoot {
            path: merged_dir.to_owned(),
            readonly: false,
        },
        hostname: sanitize_hostname(&spec.name),
        process: OciProcess {
            terminal: false,
            user: options.user.clone(),
            args,
            env,
            cwd,
            capabilities,
            rlimits: options.rlimits.clone(),
            no_new_privileges: options.no_new_privileges,
        },
        mounts,
        linux: OciLinux {
            namespaces: default_oci_namespaces(),
            resources,
            masked_paths: default_masked_paths(),
            readonly_paths: default_readonly_paths(),
        },
        annotations,
    })
}

fn default_rlimits() -> Vec<OciRlimit> {
    vec![
        OciRlimit {
            rlimit_type: "RLIMIT_NOFILE".to_owned(),
            hard: 65_536,
            soft: 65_536,
        },
        OciRlimit {
            rlimit_type: "RLIMIT_NPROC".to_owned(),
            hard: 4_096,
            soft: 4_096,
        },
    ]
}

fn minimal_root_capabilities() -> OciCapabilities {
    let caps = vec![
        "CAP_CHOWN".to_owned(),
        "CAP_DAC_OVERRIDE".to_owned(),
        "CAP_FSETID".to_owned(),
        "CAP_FOWNER".to_owned(),
        "CAP_NET_BIND_SERVICE".to_owned(),
        "CAP_SETGID".to_owned(),
        "CAP_SETUID".to_owned(),
        "CAP_KILL".to_owned(),
    ];
    OciCapabilities {
        bounding: caps.clone(),
        effective: caps.clone(),
        inheritable: Vec::new(),
        permitted: caps,
        ambient: Vec::new(),
    }
}

fn default_oci_mounts() -> Vec<OciMount> {
    vec![
        OciMount {
            destination: "/proc".to_owned(),
            mount_type: "proc".to_owned(),
            source: "proc".to_owned(),
            options: vec!["nosuid".to_owned(), "noexec".to_owned(), "nodev".to_owned()],
        },
        OciMount {
            destination: "/dev".to_owned(),
            mount_type: "tmpfs".to_owned(),
            source: "tmpfs".to_owned(),
            options: vec![
                "nosuid".to_owned(),
                "strictatime".to_owned(),
                "mode=755".to_owned(),
                "size=65536k".to_owned(),
            ],
        },
        OciMount {
            destination: "/dev/pts".to_owned(),
            mount_type: "devpts".to_owned(),
            source: "devpts".to_owned(),
            options: vec![
                "nosuid".to_owned(),
                "noexec".to_owned(),
                "newinstance".to_owned(),
                "ptmxmode=0666".to_owned(),
                "mode=0620".to_owned(),
            ],
        },
        OciMount {
            destination: "/dev/shm".to_owned(),
            mount_type: "tmpfs".to_owned(),
            source: "shm".to_owned(),
            options: vec![
                "nosuid".to_owned(),
                "noexec".to_owned(),
                "nodev".to_owned(),
                "mode=1777".to_owned(),
                "size=65536k".to_owned(),
            ],
        },
        OciMount {
            destination: "/dev/mqueue".to_owned(),
            mount_type: "mqueue".to_owned(),
            source: "mqueue".to_owned(),
            options: vec!["nosuid".to_owned(), "noexec".to_owned(), "nodev".to_owned()],
        },
        OciMount {
            destination: "/sys".to_owned(),
            mount_type: "sysfs".to_owned(),
            source: "sysfs".to_owned(),
            options: vec![
                "nosuid".to_owned(),
                "noexec".to_owned(),
                "nodev".to_owned(),
                "ro".to_owned(),
            ],
        },
    ]
}

fn default_oci_namespaces() -> Vec<OciNamespace> {
    ["pid", "network", "ipc", "uts", "mount", "cgroup"]
        .into_iter()
        .map(|ns| OciNamespace {
            ns_type: ns.to_owned(),
        })
        .collect()
}

fn default_masked_paths() -> Vec<String> {
    [
        "/proc/acpi",
        "/proc/asound",
        "/proc/kcore",
        "/proc/keys",
        "/proc/latency_stats",
        "/proc/timer_list",
        "/proc/timer_stats",
        "/proc/sched_debug",
        "/proc/scsi",
        "/sys/firmware",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn default_readonly_paths() -> Vec<String> {
    [
        "/proc/bus",
        "/proc/fs",
        "/proc/irq",
        "/proc/sys",
        "/proc/sysrq-trigger",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// Extract a deterministic, colon-free layer ID from a blob path, preserving block size.
///
/// If the filename is `<64hex>.<4k|16k>.erofs` or `<64hex>.erofs`, returns `<64hex>-<4k|16k>`
/// so 4 KiB and 16 KiB EROFS artifacts of the same `diff_id` always receive distinct mountpoints
/// and guest attachment identities. Otherwise hashes the path deterministically with SHA-256 so
/// mountpoints never contain colons, commas, slashes, or traversal segments.
fn derive_safe_layer_id(layer_path: &Path, idx: usize) -> String {
    if let Some(file_name) = layer_path.file_name().and_then(|n| n.to_str())
        && let Some((diff_id, block_size)) = parse_blob_filename(file_name)
        && let Some(hex) = diff_id.strip_prefix("sha256:")
    {
        return match block_size {
            Some(bs) => format!("{hex}-{}", bs.label()),
            None => format!("{hex}-legacy"),
        };
    }
    let mut hasher = Sha256::new();
    hasher.update(b"hack-erofs-layer:");
    hasher.update((idx as u64).to_le_bytes());
    hasher.update(layer_path.to_string_lossy().as_bytes());
    let formatted = format_sha256_digest(&hasher.finalize());
    formatted
        .strip_prefix("sha256:")
        .unwrap_or(&formatted)
        .to_owned()
}

/// Convert a zero-based Linux `virtio-blk` disk index to its canonical device path
/// (`0 => "/dev/vda"`, `1 => "/dev/vdb"`, ..., `26 => "/dev/vdaa"`).
pub fn virtio_blk_device_path(index: usize) -> String {
    let mut n = index;
    let mut letters = Vec::new();
    loop {
        letters.push((b'a' + (n % 26) as u8) as char);
        if n < 26 {
            break;
        }
        n = n / 26 - 1;
    }
    letters.reverse();
    let suffix: String = letters.into_iter().collect();
    format!("/dev/vd{suffix}")
}

fn sanitize_hostname(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if out.len() >= 63 {
            break;
        }
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '-' {
            out.push(lower);
        } else if lower == '_' || lower == '.' || lower == ' ' {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "hack-container".to_owned()
    } else {
        trimmed
    }
}

fn validate_safe_single_component(value: &str, field: &str) -> Result<(), RuntimeError> {
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.contains('/')
        || value.contains(':')
        || value.contains(',')
        || value.bytes().any(|b| b < 0x20 || b == 0x7F)
    {
        return Err(RuntimeError::InvalidSpec {
            detail: format!(
                "{field} '{value}' must be a safe single path component without '/', ':', or ','"
            ),
        });
    }
    Ok(())
}

fn validate_absolute_clean_path(path: &str, field: &str) -> Result<(), RuntimeError> {
    if !path.starts_with('/')
        || path.len() > 1024
        || path.bytes().any(|b| b < 0x20 || b == 0x7F)
        || path.split('/').any(|seg| seg == "..")
    {
        return Err(RuntimeError::InvalidSpec {
            detail: format!(
                "{field} '{path}' must be an absolute path without '..' or control characters"
            ),
        });
    }
    Ok(())
}

fn validate_overlay_safe_path(path: &str, field: &str) -> Result<(), RuntimeError> {
    validate_absolute_clean_path(path, field)?;
    if path.contains(':') || path.contains(',') {
        return Err(RuntimeError::InvalidSpec {
            detail: format!(
                "{field} '{path}' must not contain ':' or ',' (reserved by Linux overlayfs mount options)"
            ),
        });
    }
    Ok(())
}

fn validate_mount_option_token(token: &str, field: &str) -> Result<(), RuntimeError> {
    if token.is_empty()
        || token.len() > 128
        || token.contains(',')
        || token.contains(':')
        || token.contains('/')
        || token.bytes().any(|b| b < 0x20 || b == 0x7F || b == b' ')
    {
        return Err(RuntimeError::InvalidSpec {
            detail: format!("{field} '{token}' contains disallowed mount option characters"),
        });
    }
    Ok(())
}
