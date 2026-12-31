//! Persistent microVM machine lifecycle management (`hack-vmm machine`).
//!
//! Manages named persistent microVMs under `<root>/machines/<name>/` so
//! `packages/runtime-core` can own the full VM lifecycle directly through
//! `hack-vmm` + `hack-vm-protocol` v2 without external VM wrappers:
//!
//! - Atomic persistence of `<machine_dir>/machine.json` (`0o700` dir, `0o600` file),
//!   `<machine_dir>/vm-config.json`, `<machine_dir>/state.json`, plus
//!   `<data_dir>/agent.pid` and `<data_dir>/agent.protocol`.
//! - Deterministic `AF_VSOCK` port allocation:
//!   - `5000`: guest agent control plane (`agent.sock`)
//!   - `5001..=5099`: guest-to-host exposed Unix sockets (`--expose-socket`)
//!   - `5100..=5199`: host-to-guest mounted Unix sockets (`--mount-socket`)
//! - Detached worker execution (`setsid` + stdio redirected to `console.log`) so
//!   running machines outlive the `machine start` CLI process.
//! - Kernel-verified process identity (`pid` + immutable kernel start timestamp)
//!   before ever treating a worker as live, cleaning stale sockets, or sending
//!   `SIGTERM`/`SIGKILL` during `stop`.

use crate::{
    VmmError,
    config::{
        AgentLaunchSpec, DEFAULT_SHARE_UMASK, DiskSpec, EgressPolicySpec, MAX_SHARES,
        MAX_UNIX_SOCKET_PATH_BYTES, MAX_VSOCK_BRIDGES, MIN_MEMORY_MIB, ShareSpec, VmConfig,
        VsockBridge,
    },
    initramfs::INITRAMFS_OWNER_TOKEN_ENTRY,
    krun::{DiskFormat, KRUN_TSI_HIJACK_INET},
    live_boot::{
        DEFAULT_BOOT_TIMEOUT, DEFAULT_CONTROL_VSOCK_PORT, DEFAULT_POLL_INTERVAL,
        DEFAULT_SHUTDOWN_TIMEOUT, GuestFactsSummary, build_library_search_path, run_vmm_worker,
        sample_process_footprint, stage_verified_rootfs,
    },
};
use hack_vm_protocol::{
    CAP_BOOTSTRAP, CAP_MEMORY, CAP_POWER, CAP_SOCKETS, Error as ProtoError, Request, Response,
    client::{GuestClient, Session},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    net::{IpAddr, ToSocketAddrs},
    os::unix::{
        fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
        net::UnixStream,
        process::CommandExt,
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Fixed `AF_VSOCK` port reserved for the `hack-vm-agent` control plane.
pub const AGENT_VSOCK_PORT: u32 = DEFAULT_CONTROL_VSOCK_PORT;
/// Inclusive start of deterministic `AF_VSOCK` port range for exposed guest sockets.
pub const EXPOSE_VSOCK_PORT_START: u32 = 5001;
/// Inclusive end of deterministic `AF_VSOCK` port range for exposed guest sockets.
pub const EXPOSE_VSOCK_PORT_END: u32 = 5099;
/// Inclusive start of deterministic `AF_VSOCK` port range for mounted host sockets.
pub const MOUNT_VSOCK_PORT_START: u32 = 5100;
/// Inclusive end of deterministic `AF_VSOCK` port range for mounted host sockets.
pub const MOUNT_VSOCK_PORT_END: u32 = 5199;
/// Default Rosetta x86_64 ELF interpreter path inside the guest.
pub const DEFAULT_ROSETTA_BINFMT_PATH: &str = "/mnt/rosetta/rosetta";
/// Host directory containing the macOS Rosetta Linux translation runtime.
pub const HOST_ROSETTA_DIR: &str = "/Library/Apple/usr/libexec/oah/RosettaLinux";
/// Trusted upstream DNS resolvers passed to `krun_set_egress_policy` for `approved-hosts`.
const DEFAULT_EGRESS_DNS_RESOLVERS: &[&str] = &["1.1.1.1", "8.8.8.8"];
/// Machine label key carrying the optional guest owner verification token.
pub const OWNER_TOKEN_LABEL: &str = "hack-local.owner";
/// Required Unix permission bits for bridged Unix sockets (`CAP_SOCKETS`).
pub const BRIDGED_SOCKET_MODE: u32 = 0o600;
/// Default guest `RLIMIT_NOFILE` passed to `krun_set_rlimits` (`"<linux_rlimit_id>=<soft>:<hard>"`).
///
/// Linux `RLIMIT_NOFILE` is resource ID `7` (note: distinct from macOS's `8`).
/// Raising the guest soft/hard limit to 65536 prevents `EMFILE` during concurrent
/// `bun install`, build, and dev-server file-descriptor bursts.
pub const DEFAULT_GUEST_NOFILE_RLIMIT: &str = "7=65536:65536";

/// Maximum machine name length in ASCII characters.
pub const MAX_MACHINE_NAME_LEN: usize = 64;
/// Maximum vCPU count allowed for a persistent machine.
pub const MAX_MACHINE_VCPUS: u8 = 64;
/// Maximum memory allocation in MiB allowed for a persistent machine (256 GiB).
pub const MAX_MACHINE_MEMORY_MIB: u32 = 262_144;
/// Default persistent storage disk size in GiB recorded in `machine.json` and `agent.config.json`.
pub const DEFAULT_STORAGE_GIB: u64 = 20;
/// Default overlay disk size in GiB recorded in `machine.json` and `agent.config.json`.
pub const DEFAULT_OVERLAY_GIB: u64 = 4;
/// Maximum disk size in GiB accepted for `--storage-gib` / `--overlay-gib`.
pub const MAX_MACHINE_DISK_GIB: u64 = 65_536;

const fn default_storage_gib() -> u64 {
    DEFAULT_STORAGE_GIB
}

const fn default_overlay_gib() -> u64 {
    DEFAULT_OVERLAY_GIB
}
/// Maximum labels allowed on a machine definition.
pub const MAX_MACHINE_LABELS: usize = 64;
/// Maximum host directory volumes allowed on a machine definition.
pub const MAX_MACHINE_VOLUMES: usize = 48;
/// Maximum total bridged sockets (exposed + mounted) so `VmConfig::vsock_bridges`
/// (including port 5000) stays within [`MAX_VSOCK_BRIDGES`].
pub const MAX_MACHINE_BRIDGED_SOCKETS: usize = MAX_VSOCK_BRIDGES - 1;
/// Maximum allowed hosts in `approved-hosts` egress allowlist.
pub const MAX_ALLOW_HOSTS: usize = 64;
/// Maximum allowed CIDRs in egress allowlist.
pub const MAX_ALLOW_CIDRS: usize = 64;
/// Maximum persisted machine/state JSON file size read from disk (1 MiB).
pub(crate) const MAX_PERSISTED_JSON_BYTES: u64 = 1024 * 1024;
/// Maximum label key length in bytes.
const MAX_LABEL_KEY_LEN: usize = 128;
/// Maximum label value length in bytes.
const MAX_LABEL_VAL_LEN: usize = 512;
/// Maximum hostname length in bytes (RFC 1035).
const MAX_HOSTNAME_LEN: usize = 253;

static ATOMIC_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Guest networking egress policy mode persisted in `machine.json`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkMode {
    /// No external network access.
    #[default]
    Isolated,
    /// Full outbound internet egress.
    Internet,
    /// Outbound access including explicit host-gateway routing.
    HostGateway,
    /// Outbound access restricted to `allow_hosts` and `allow_cidrs`.
    ApprovedHosts,
}

impl NetworkMode {
    /// Parse a CLI `--net-mode` string.
    pub fn parse(raw: &str) -> Result<Self, VmmError> {
        match raw {
            "isolated" => Ok(Self::Isolated),
            "internet" => Ok(Self::Internet),
            "host-gateway" => Ok(Self::HostGateway),
            "approved-hosts" => Ok(Self::ApprovedHosts),
            other => Err(VmmError::invalid_input(
                "net_mode",
                format!(
                    "unsupported network mode '{other}'; expected isolated, internet, host-gateway, or approved-hosts"
                ),
            )),
        }
    }

    /// Return the canonical kebab-case string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Isolated => "isolated",
            Self::Internet => "internet",
            Self::HostGateway => "host-gateway",
            Self::ApprovedHosts => "approved-hosts",
        }
    }
}

/// Host directory mounted into the guest via VirtioFS (`--volume <host>:<guest>[:ro]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeMountSpec {
    /// VirtioFS mount tag assigned deterministically (`share-0`, `share-1`, ...).
    pub tag: String,
    /// Absolute host directory path.
    pub host_path: PathBuf,
    /// Absolute guest mountpoint path.
    pub guest_path: String,
    /// Mount read-only inside the guest when true.
    #[serde(default)]
    pub readonly: bool,
}

/// Guest Unix socket exposed to the host over `AF_VSOCK` (`5001..=5099`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExposedSocketSpec {
    /// Absolute Unix socket path inside the guest.
    pub guest_path: String,
    /// Host Unix socket path bound by `libkrun` (`<= 103` bytes on macOS).
    pub host_socket_path: PathBuf,
    /// Deterministic `AF_VSOCK` port in `5001..=5099`.
    pub vsock_port: u32,
}

/// Host Unix socket mounted into the guest over `AF_VSOCK` (`5100..=5199`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountedSocketSpec {
    /// Already-listening host Unix socket path (`<= 103` bytes on macOS).
    pub host_socket_path: PathBuf,
    /// Absolute Unix socket path created inside the guest.
    pub guest_path: String,
    /// Deterministic `AF_VSOCK` port in `5100..=5199`.
    pub vsock_port: u32,
}

/// Raw `--volume` CLI argument before tag assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeArg {
    pub host_path: PathBuf,
    pub guest_path: String,
    pub readonly: bool,
}

/// Raw `--expose-socket` CLI argument before vsock port allocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExposeSocketArg {
    pub guest_path: String,
    pub host_socket_path: Option<PathBuf>,
}

/// Raw `--mount-socket` CLI argument before vsock port allocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountSocketArg {
    pub host_socket_path: PathBuf,
    pub guest_path: String,
}

/// Validated request to create a new persistent machine via [`create_machine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineCreateRequest {
    pub root: PathBuf,
    pub name: String,
    pub cpus: u8,
    pub memory_mib: u32,
    pub storage_disk: Option<PathBuf>,
    pub overlay_disk: Option<PathBuf>,
    pub storage_gib: u64,
    pub overlay_gib: u64,
    pub rootfs: Option<PathBuf>,
    pub agent: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub labels: BTreeMap<String, String>,
    pub volumes: Vec<VolumeArg>,
    pub expose_sockets: Vec<ExposeSocketArg>,
    pub mount_sockets: Vec<MountSocketArg>,
    pub net_mode: NetworkMode,
    pub allow_hosts: Vec<String>,
    pub allow_cidrs: Vec<String>,
    pub rosetta: bool,
}

/// Persistent machine definition stored atomically at `<root>/machines/<name>/machine.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineSpec {
    /// Schema version for forward compatibility.
    pub schema_version: u32,
    /// Machine name matching `[a-zA-Z0-9._-]+`.
    pub name: String,
    /// vCPU count.
    pub cpus: u8,
    /// Memory allocation in MiB.
    pub memory_mib: u32,
    /// Optional raw ext4 persistent storage disk attached as `/dev/vda` and mounted at `/storage`.
    #[serde(default)]
    pub storage_disk: Option<PathBuf>,
    /// Optional raw overlay disk attached as a virtio-blk device.
    #[serde(default)]
    pub overlay_disk: Option<PathBuf>,
    /// Persistent storage disk size in GiB (defaults to 20).
    #[serde(default = "default_storage_gib")]
    pub storage_gib: u64,
    /// Overlay disk size in GiB (defaults to 4).
    #[serde(default = "default_overlay_gib")]
    pub overlay_gib: u64,
    /// Optional pre-staged guest rootfs directory.
    #[serde(default)]
    pub rootfs: Option<PathBuf>,
    /// Optional static Linux `hack-vm-agent` binary staged into `<machine_dir>/rootfs` when needed.
    #[serde(default)]
    pub agent: Option<PathBuf>,
    /// Optional runtime data directory where `agent.sock`, `agent.pid`, `agent.protocol`,
    /// and default exposed sockets are placed (defaults to `<machine_dir>`).
    #[serde(default)]
    pub data_dir: Option<PathBuf>,
    /// Whether Rosetta x86_64 `binfmt_misc` translation is enabled.
    #[serde(default)]
    pub rosetta: bool,
    /// Deterministic sorted metadata labels (`k=v`).
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// VirtioFS volume mounts (`share-0`, `share-1`, ...).
    #[serde(default)]
    pub volumes: Vec<VolumeMountSpec>,
    /// Guest Unix sockets exposed to host (`5001..=5099`).
    #[serde(default)]
    pub exposed_sockets: Vec<ExposedSocketSpec>,
    /// Host Unix sockets mounted into guest (`5100..=5199`).
    #[serde(default)]
    pub mounted_sockets: Vec<MountedSocketSpec>,
    /// Guest network egress policy mode.
    #[serde(default)]
    pub net_mode: NetworkMode,
    /// Allowed outbound hostnames.
    #[serde(default)]
    pub allow_hosts: Vec<String>,
    /// Allowed outbound CIDRs.
    #[serde(default)]
    pub allow_cidrs: Vec<String>,
    /// Creation timestamp in Unix milliseconds.
    pub created_unix_ms: u64,
}

impl MachineSpec {
    /// Return the effective runtime data directory (`data_dir` if set, else `machine_dir`).
    pub fn effective_data_dir(&self, machine_dir: &Path) -> PathBuf {
        self.data_dir
            .clone()
            .unwrap_or_else(|| machine_dir.to_path_buf())
    }
}

/// Live machine runtime state stored atomically at `<root>/machines/<name>/state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineState {
    /// Detached worker OS process ID.
    pub pid: u32,
    /// Kernel-verified immutable process start token (`pbi_start_tvsec * 1_000_000 + pbi_start_tvusec`
    /// on macOS, `/proc/<pid>/stat` start ticks on Linux) guarding against PID reuse.
    pub worker_start_token: u64,
    /// Guest Linux boot UUID confirmed via `Hello` + `Facts`.
    pub boot_uuid: String,
    /// Guest `hack-vm-agent` incarnation UUID confirmed via `Hello` + `Facts`.
    pub incarnation_uuid: String,
    /// Startup timestamp in Unix milliseconds.
    pub started_unix_ms: u64,
    /// Host Unix socket path bridged to guest `AF_VSOCK` port `5000`.
    pub agent_sock: PathBuf,
    /// Host Unix socket path for `libkrun` runtime control (`PAUSE`/`RESUME`/`STATUS`).
    pub control_sock: PathBuf,
    /// Resolved `libkrun` shared library path used to boot this machine.
    pub libkrun_path: PathBuf,
    /// True while `machine start` is still waiting for readiness/bootstrap;
    /// cleared atomically when startup completes.
    #[serde(default)]
    pub provisional: bool,
}

impl MachineState {
    /// Return true when this persisted state represents an unfinished startup
    /// (either marked `provisional` or written by an older build with an empty
    /// `boot_uuid`).
    pub(crate) fn is_provisional(&self) -> bool {
        self.provisional || self.boot_uuid.is_empty()
    }
}

/// Summary of bootstrap RPCs executed during `machine start`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineBootstrapReport {
    pub owner_verified: bool,
    pub storage_mounted: bool,
    pub overlay_mounted: bool,
    pub volumes_mounted: usize,
    pub rosetta_enabled: bool,
    pub exposed_sockets_ready: usize,
    pub mounted_sockets_ready: usize,
}

/// Mount entry serialized inside `<data_dir>/agent.config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentConfigMount {
    pub source: PathBuf,
    pub target: String,
    pub read_only: bool,
    pub staged: bool,
}

/// Resource descriptor serialized inside `<data_dir>/agent.config.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentConfigResources {
    pub cpus: u8,
    pub memory_mib: u32,
    pub gpu: bool,
    pub cuda: bool,
    pub rosetta: bool,
    pub storage_gib: u64,
    pub overlay_gib: u64,
    pub network: bool,
    pub network_backend: Option<String>,
    pub allowed_cidrs: Option<Vec<String>>,
    pub network_name: Option<String>,
    pub dns: Option<String>,
}

/// Runtime audit config written atomically (`0o600`) to `<data_dir>/agent.config.json`
/// for `runtime-core`'s strict `audit_with` verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentConfigFile {
    pub version: u32,
    pub mounts: Vec<AgentConfigMount>,
    pub ports: Vec<serde_json::Value>,
    pub resources: AgentConfigResources,
    pub forkable: bool,
}

/// A single boot's inputs, pinned by the runtime that audited this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootAgent {
    pub path: PathBuf,
    pub sha256: String,
    pub machine_sha256: String,
}

/// Options for [`start_machine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineStartOptions {
    pub boot_agent: Option<BootAgent>,
    pub root: PathBuf,
    pub name: String,
    pub libkrun_path: PathBuf,
    pub data_dir: Option<PathBuf>,
    pub timeout: Duration,
}

/// Options for [`stop_machine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineStopOptions {
    pub root: PathBuf,
    pub name: String,
    pub timeout: Duration,
}

/// Options for [`delete_machine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineDeleteOptions {
    pub root: PathBuf,
    pub name: String,
    pub force: bool,
    pub timeout: Duration,
}

/// Options for [`update_machine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineUpdateOptions {
    pub root: PathBuf,
    pub name: String,
    pub rosetta: Option<bool>,
}

/// Structured output returned by `hack-vmm machine start --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineStartReport {
    pub name: String,
    pub pid: u32,
    pub boot_uuid: String,
    pub incarnation_uuid: String,
    pub started_unix_ms: u64,
    pub agent_sock: PathBuf,
    pub control_sock: PathBuf,
    pub libkrun_path: PathBuf,
    pub bootstrap: MachineBootstrapReport,
}

/// Structured output returned by `hack-vmm machine stop --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineStopReport {
    pub name: String,
    pub stopped: bool,
    pub was_running: bool,
    pub graceful: bool,
    pub pid: Option<u32>,
}

/// Structured output returned by `hack-vmm machine delete --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineDeleteReport {
    pub name: String,
    pub deleted: bool,
    pub forced_stop: bool,
}

/// Structured output returned by `hack-vmm machine update --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineUpdateReport {
    pub name: String,
    pub rosetta: bool,
    pub running: bool,
    pub live_applied: bool,
}

/// Structured output returned by `hack-vmm machine status --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineStatusReport {
    pub name: String,
    pub running: bool,
    pub pid: Option<u32>,
    pub agent_ready: bool,
    pub boot_uuid: Option<String>,
    pub phys_footprint_kib: Option<u64>,
    pub rss_kib: Option<u64>,
    pub agent_sock: PathBuf,
    pub control_sock: PathBuf,
}

// ============================================================================
// Validation & CLI Argument Parsers
// ============================================================================

/// Validate a persistent machine name (`[a-zA-Z0-9._-]+`, length `1..=64`, not `.` or `..`).
pub fn validate_machine_name(name: &str) -> Result<(), VmmError> {
    if name.is_empty() || name.len() > MAX_MACHINE_NAME_LEN {
        return Err(VmmError::invalid_input(
            "name",
            format!("machine name length must be 1..={MAX_MACHINE_NAME_LEN}"),
        ));
    }
    if name == "." || name == ".." {
        return Err(VmmError::invalid_input(
            "name",
            "machine name must not be '.' or '..'",
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(VmmError::invalid_input(
            "name",
            format!("machine name '{name}' must match [a-zA-Z0-9._-]+"),
        ));
    }
    Ok(())
}

/// Validate an absolute host filesystem path (valid UTF-8, NUL-free, no `..` traversal).
pub(crate) fn validate_absolute_host_path<'a>(
    field: &'static str,
    path: &'a Path,
) -> Result<&'a str, VmmError> {
    let raw = path
        .to_str()
        .ok_or_else(|| VmmError::invalid_input(field, "path must be valid UTF-8"))?;
    if raw.is_empty() || raw.contains('\0') {
        return Err(VmmError::invalid_input(
            field,
            "path must be non-empty and NUL-free",
        ));
    }
    if !path.is_absolute() {
        return Err(VmmError::invalid_input(
            field,
            format!("path '{raw}' must be absolute"),
        ));
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(VmmError::invalid_input(
                field,
                format!("path '{raw}' must not contain '..' traversal segments"),
            ));
        }
    }
    Ok(raw)
}

/// Validate an absolute guest path (non-empty, NUL-free, no control bytes, no `..` segments).
pub(crate) fn validate_absolute_guest_path(
    field: &'static str,
    path: &str,
    allow_root: bool,
) -> Result<(), VmmError> {
    if path.is_empty()
        || !path.starts_with('/')
        || path.contains('\0')
        || path.bytes().any(|b| b.is_ascii_control())
    {
        return Err(VmmError::invalid_input(
            field,
            format!("guest path '{path}' must be an absolute path without control characters"),
        ));
    }
    if !allow_root && path == "/" {
        return Err(VmmError::invalid_input(field, "guest path must not be '/'"));
    }
    if path.split('/').any(|seg| seg == "..") {
        return Err(VmmError::invalid_input(
            field,
            format!("guest path '{path}' must not contain '..' traversal segments"),
        ));
    }
    Ok(())
}

/// Validate an absolute host Unix domain socket path including the macOS 103-byte limit.
pub(crate) fn validate_unix_socket_path(field: &'static str, path: &Path) -> Result<(), VmmError> {
    let raw = validate_absolute_host_path(field, path)?;
    if raw.len() > MAX_UNIX_SOCKET_PATH_BYTES {
        return Err(VmmError::invalid_input(
            field,
            format!(
                "Unix socket path '{}' has length {} exceeding macOS limit of {} bytes",
                raw,
                raw.len(),
                MAX_UNIX_SOCKET_PATH_BYTES
            ),
        ));
    }
    Ok(())
}

/// Parse a `--label <k=v>` argument.
pub fn parse_label_arg(raw: &str) -> Result<(String, String), VmmError> {
    let Some((key, val)) = raw.split_once('=') else {
        return Err(VmmError::invalid_input(
            "label",
            format!("invalid label '{raw}'; expected KEY=VALUE"),
        ));
    };
    if key.is_empty()
        || key.len() > MAX_LABEL_KEY_LEN
        || key.contains('\0')
        || key.bytes().any(|b| b.is_ascii_control())
    {
        return Err(VmmError::invalid_input(
            "label",
            format!("invalid label key in '{raw}'"),
        ));
    }
    if val.len() > MAX_LABEL_VAL_LEN || val.contains('\0') {
        return Err(VmmError::invalid_input(
            "label",
            format!("label value for '{key}' exceeds bounds or contains NUL"),
        ));
    }
    Ok((key.to_owned(), val.to_owned()))
}

/// Parse a `--volume <host>:<guest>[:ro|:rw]` argument.
pub fn parse_volume_arg(raw: &str) -> Result<VolumeArg, VmmError> {
    let parts: Vec<&str> = raw.split(':').collect();
    let (host, guest, readonly) = match parts.as_slice() {
        [host, guest] => (*host, *guest, false),
        [host, guest, "ro"] => (*host, *guest, true),
        [host, guest, "rw"] => (*host, *guest, false),
        _ => {
            return Err(VmmError::invalid_input(
                "volume",
                format!("invalid volume '{raw}'; expected <host>:<guest>[:ro|:rw]"),
            ));
        }
    };
    let host_path = PathBuf::from(host);
    let _ = validate_absolute_host_path("volume.host", &host_path)?;
    validate_absolute_guest_path("volume.guest", guest, false)?;
    Ok(VolumeArg {
        host_path,
        guest_path: guest.to_owned(),
        readonly,
    })
}

/// Parse an `--expose-socket <guest_path>[:<host_sock>]` argument.
pub fn parse_expose_socket_arg(raw: &str) -> Result<ExposeSocketArg, VmmError> {
    let (guest, host_opt) = match raw.split_once(':') {
        Some((g, h)) => {
            if h.contains(':') {
                return Err(VmmError::invalid_input(
                    "expose_socket",
                    format!("invalid expose-socket '{raw}'; expected <guest_path>[:<host_sock>]"),
                ));
            }
            (g, Some(PathBuf::from(h)))
        }
        None => (raw, None),
    };
    validate_absolute_guest_path("expose_socket.guest_path", guest, false)?;
    if let Some(ref host_sock) = host_opt {
        validate_unix_socket_path("expose_socket.host_sock", host_sock)?;
    }
    Ok(ExposeSocketArg {
        guest_path: guest.to_owned(),
        host_socket_path: host_opt,
    })
}

/// Parse a `--mount-socket <host_sock>:<guest_path>` argument.
pub fn parse_mount_socket_arg(raw: &str) -> Result<MountSocketArg, VmmError> {
    let Some((host, guest)) = raw.split_once(':') else {
        return Err(VmmError::invalid_input(
            "mount_socket",
            format!("invalid mount-socket '{raw}'; expected <host_sock>:<guest_path>"),
        ));
    };
    if guest.contains(':') {
        return Err(VmmError::invalid_input(
            "mount_socket",
            format!("invalid mount-socket '{raw}'; expected <host_sock>:<guest_path>"),
        ));
    }
    let host_socket_path = PathBuf::from(host);
    validate_unix_socket_path("mount_socket.host_sock", &host_socket_path)?;
    validate_absolute_guest_path("mount_socket.guest_path", guest, false)?;
    Ok(MountSocketArg {
        host_socket_path,
        guest_path: guest.to_owned(),
    })
}

fn validate_allow_host(host: &str) -> Result<(), VmmError> {
    if host.is_empty() || host.len() > MAX_HOSTNAME_LEN {
        return Err(VmmError::invalid_input(
            "allow_host",
            format!("invalid allow-host '{host}': length must be 1..={MAX_HOSTNAME_LEN}"),
        ));
    }
    let body = host.strip_prefix("*.").unwrap_or(host);
    if body.is_empty()
        || body.starts_with('.')
        || body.ends_with('.')
        || body.contains("..")
        || !body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return Err(VmmError::invalid_input(
            "allow_host",
            format!("invalid allow-host '{host}'"),
        ));
    }
    Ok(())
}

fn validate_allow_cidr(cidr: &str) -> Result<(), VmmError> {
    let Some((addr_str, prefix_str)) = cidr.split_once('/') else {
        return Err(VmmError::invalid_input(
            "allow_cidr",
            format!("invalid allow-cidr '{cidr}'; expected <ip>/<prefix>"),
        ));
    };
    let addr: IpAddr = addr_str.parse().map_err(|_| {
        VmmError::invalid_input("allow_cidr", format!("invalid IP address in CIDR '{cidr}'"))
    })?;
    let prefix: u8 = prefix_str.parse().map_err(|_| {
        VmmError::invalid_input(
            "allow_cidr",
            format!("invalid prefix length in CIDR '{cidr}'"),
        )
    })?;
    let max_prefix = match addr {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    };
    if prefix > max_prefix {
        return Err(VmmError::invalid_input(
            "allow_cidr",
            format!("CIDR prefix {prefix} exceeds maximum {max_prefix} in '{cidr}'"),
        ));
    }
    Ok(())
}

/// Compute `<root>/machines/<name>` after validating both `root` and `name`.
pub fn machine_dir_for(root: &Path, name: &str) -> Result<PathBuf, VmmError> {
    let _ = validate_absolute_host_path("root", root)?;
    validate_machine_name(name)?;
    Ok(root.join("machines").join(name))
}

impl MachineSpec {
    /// Validate all structural, port-range, socket-length, and uniqueness invariants.
    pub fn validate(&self, machine_dir: &Path) -> Result<(), VmmError> {
        validate_machine_name(&self.name)?;
        if self.cpus == 0 || self.cpus > MAX_MACHINE_VCPUS {
            return Err(VmmError::invalid_input(
                "cpus",
                format!("cpus must be in 1..={MAX_MACHINE_VCPUS}"),
            ));
        }
        if self.memory_mib < MIN_MEMORY_MIB || self.memory_mib > MAX_MACHINE_MEMORY_MIB {
            return Err(VmmError::invalid_input(
                "mem",
                format!("memory must be in {MIN_MEMORY_MIB}..={MAX_MACHINE_MEMORY_MIB} MiB"),
            ));
        }
        if let Some(ref disk) = self.storage_disk {
            let _ = validate_absolute_host_path("storage_disk", disk)?;
        }
        if let Some(ref disk) = self.overlay_disk {
            let _ = validate_absolute_host_path("overlay_disk", disk)?;
        }
        if self.storage_gib > MAX_MACHINE_DISK_GIB {
            return Err(VmmError::invalid_input(
                "storage_gib",
                format!("storage_gib must be <= {MAX_MACHINE_DISK_GIB}"),
            ));
        }
        if self.overlay_gib > MAX_MACHINE_DISK_GIB {
            return Err(VmmError::invalid_input(
                "overlay_gib",
                format!("overlay_gib must be <= {MAX_MACHINE_DISK_GIB}"),
            ));
        }
        if let Some(ref rootfs) = self.rootfs {
            let _ = validate_absolute_host_path("rootfs", rootfs)?;
        }
        if let Some(ref agent) = self.agent {
            let _ = validate_absolute_host_path("agent", agent)?;
        }
        if let Some(ref data_dir) = self.data_dir {
            let _ = validate_absolute_host_path("data_dir", data_dir)?;
        }
        if self.labels.len() > MAX_MACHINE_LABELS {
            return Err(VmmError::invalid_input(
                "labels",
                format!("labels count exceeds maximum of {MAX_MACHINE_LABELS}"),
            ));
        }
        for (k, v) in &self.labels {
            if k.is_empty()
                || k.len() > MAX_LABEL_KEY_LEN
                || k.contains('\0')
                || v.len() > MAX_LABEL_VAL_LEN
                || v.contains('\0')
            {
                return Err(VmmError::invalid_input(
                    "labels",
                    format!("invalid label entry '{k}'"),
                ));
            }
        }
        if self.volumes.len() > MAX_MACHINE_VOLUMES || self.volumes.len() > MAX_SHARES {
            return Err(VmmError::invalid_input(
                "volumes",
                format!("volumes count exceeds maximum of {MAX_MACHINE_VOLUMES}"),
            ));
        }
        let mut share_tags = BTreeSet::new();
        let mut volume_guests = BTreeSet::new();
        for vol in &self.volumes {
            let _ = validate_absolute_host_path("volumes.host_path", &vol.host_path)?;
            validate_absolute_guest_path("volumes.guest_path", &vol.guest_path, false)?;
            if vol.tag.is_empty() || !share_tags.insert(vol.tag.as_str()) {
                return Err(VmmError::invalid_input(
                    "volumes.tag",
                    format!("invalid or duplicate volume tag '{}'", vol.tag),
                ));
            }
            if !volume_guests.insert(vol.guest_path.as_str()) {
                return Err(VmmError::invalid_input(
                    "volumes.guest_path",
                    format!("duplicate guest mount path '{}'", vol.guest_path),
                ));
            }
        }

        let data_dir = self.effective_data_dir(machine_dir);
        let agent_sock = data_dir.join("agent.sock");
        let control_sock = data_dir.join("control.sock");
        validate_unix_socket_path("agent_sock", &agent_sock)?;
        validate_unix_socket_path("control_sock", &control_sock)?;

        let total_bridged = self
            .exposed_sockets
            .len()
            .saturating_add(self.mounted_sockets.len());
        if total_bridged > MAX_MACHINE_BRIDGED_SOCKETS {
            return Err(VmmError::invalid_input(
                "sockets",
                format!(
                    "combined exposed + mounted socket count {total_bridged} exceeds maximum of {MAX_MACHINE_BRIDGED_SOCKETS}"
                ),
            ));
        }
        let max_expose = (EXPOSE_VSOCK_PORT_END - EXPOSE_VSOCK_PORT_START + 1) as usize;
        if self.exposed_sockets.len() > max_expose {
            return Err(VmmError::invalid_input(
                "expose_socket",
                format!("at most {max_expose} exposed sockets are supported"),
            ));
        }
        let max_mount = (MOUNT_VSOCK_PORT_END - MOUNT_VSOCK_PORT_START + 1) as usize;
        if self.mounted_sockets.len() > max_mount {
            return Err(VmmError::invalid_input(
                "mount_socket",
                format!("at most {max_mount} mounted sockets are supported"),
            ));
        }

        let mut used_ports = BTreeSet::from([AGENT_VSOCK_PORT]);
        let mut used_host_socks = BTreeSet::from([agent_sock, control_sock]);
        let mut used_guest_socks = BTreeSet::new();

        for exp in &self.exposed_sockets {
            if !(EXPOSE_VSOCK_PORT_START..=EXPOSE_VSOCK_PORT_END).contains(&exp.vsock_port) {
                return Err(VmmError::invalid_input(
                    "expose_socket.vsock_port",
                    format!(
                        "exposed socket vsock port {} outside {EXPOSE_VSOCK_PORT_START}..={EXPOSE_VSOCK_PORT_END}",
                        exp.vsock_port
                    ),
                ));
            }
            if !used_ports.insert(exp.vsock_port) {
                return Err(VmmError::invalid_input(
                    "expose_socket.vsock_port",
                    format!("duplicate vsock port {}", exp.vsock_port),
                ));
            }
            validate_absolute_guest_path("expose_socket.guest_path", &exp.guest_path, false)?;
            if !used_guest_socks.insert(exp.guest_path.as_str()) {
                return Err(VmmError::invalid_input(
                    "expose_socket.guest_path",
                    format!("duplicate guest socket path '{}'", exp.guest_path),
                ));
            }
            validate_unix_socket_path("expose_socket.host_socket_path", &exp.host_socket_path)?;
            if !used_host_socks.insert(exp.host_socket_path.clone()) {
                return Err(VmmError::invalid_input(
                    "expose_socket.host_socket_path",
                    format!(
                        "duplicate host socket path '{}'",
                        exp.host_socket_path.display()
                    ),
                ));
            }
        }

        for mnt in &self.mounted_sockets {
            if !(MOUNT_VSOCK_PORT_START..=MOUNT_VSOCK_PORT_END).contains(&mnt.vsock_port) {
                return Err(VmmError::invalid_input(
                    "mount_socket.vsock_port",
                    format!(
                        "mounted socket vsock port {} outside {MOUNT_VSOCK_PORT_START}..={MOUNT_VSOCK_PORT_END}",
                        mnt.vsock_port
                    ),
                ));
            }
            if !used_ports.insert(mnt.vsock_port) {
                return Err(VmmError::invalid_input(
                    "mount_socket.vsock_port",
                    format!("duplicate vsock port {}", mnt.vsock_port),
                ));
            }
            validate_absolute_guest_path("mount_socket.guest_path", &mnt.guest_path, false)?;
            if !used_guest_socks.insert(mnt.guest_path.as_str()) {
                return Err(VmmError::invalid_input(
                    "mount_socket.guest_path",
                    format!("duplicate guest socket path '{}'", mnt.guest_path),
                ));
            }
            validate_unix_socket_path("mount_socket.host_socket_path", &mnt.host_socket_path)?;
            if !used_host_socks.insert(mnt.host_socket_path.clone()) {
                return Err(VmmError::invalid_input(
                    "mount_socket.host_socket_path",
                    format!(
                        "duplicate host socket path '{}'",
                        mnt.host_socket_path.display()
                    ),
                ));
            }
        }

        if self.allow_hosts.len() > MAX_ALLOW_HOSTS {
            return Err(VmmError::invalid_input(
                "allow_hosts",
                format!("allow_hosts exceeds maximum of {MAX_ALLOW_HOSTS}"),
            ));
        }
        for host in &self.allow_hosts {
            validate_allow_host(host)?;
        }
        if self.allow_cidrs.len() > MAX_ALLOW_CIDRS {
            return Err(VmmError::invalid_input(
                "allow_cidrs",
                format!("allow_cidrs exceeds maximum of {MAX_ALLOW_CIDRS}"),
            ));
        }
        for cidr in &self.allow_cidrs {
            validate_allow_cidr(cidr)?;
        }
        match self.net_mode {
            NetworkMode::Isolated | NetworkMode::Internet => {
                if !self.allow_hosts.is_empty() || !self.allow_cidrs.is_empty() {
                    return Err(VmmError::invalid_input(
                        "net_mode",
                        "allow_hosts and allow_cidrs are only valid for host-gateway or approved-hosts network modes",
                    ));
                }
            }
            NetworkMode::HostGateway => {
                if !self.allow_hosts.is_empty() {
                    return Err(VmmError::invalid_input(
                        "allow_hosts",
                        "host-gateway network mode does not accept allow_hosts; use approved-hosts instead",
                    ));
                }
                if self.allow_cidrs.is_empty() {
                    return Err(VmmError::invalid_input(
                        "allow_cidrs",
                        "host-gateway network mode requires at least one allow_cidr",
                    ));
                }
            }
            NetworkMode::ApprovedHosts => {
                if self.allow_hosts.is_empty() && self.allow_cidrs.is_empty() {
                    return Err(VmmError::invalid_input(
                        "allow_hosts",
                        "approved-hosts network mode requires at least one allow_host or allow_cidr",
                    ));
                }
            }
        }

        Ok(())
    }
}

// ============================================================================
// Shared OS, Locking, Atomic Persistence, and Verified Process Identity Helpers
// ============================================================================

/// Current wall-clock time in Unix milliseconds.
pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Exclusive advisory `flock(2)` guard on a private lockfile inside an owned directory.
///
/// The lockfile is intentionally never unlinked on drop to prevent the POSIX
/// `flock` unlink race where a concurrent caller locks a replacement inode.
pub(crate) struct DirectoryLock {
    _file: File,
}

impl DirectoryLock {
    /// Acquire a blocking exclusive lock on `<dir>/<lock_name>` (`O_NOFOLLOW`, `0o600`).
    pub(crate) fn acquire(dir: &Path, lock_name: &str) -> Result<Self, VmmError> {
        let lock_path = dir.join(lock_name);
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&lock_path)
            .map_err(|source| VmmError::Io {
                context: "opening directory lifecycle lockfile",
                source,
            })?;
        loop {
            // SAFETY: `file` is a valid open file descriptor owned by this function.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
            if rc == 0 {
                return Ok(Self { _file: file });
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(VmmError::Io {
                context: "acquiring exclusive directory lifecycle lock",
                source: err,
            });
        }
    }

    /// Acquire a non-blocking exclusive lock on `<dir>/<lock_name>` (`O_NOFOLLOW`, `0o600`).
    ///
    /// Used by the VM worker process to hold `vm.lock` for its entire lifetime so host
    /// lifecycle operations (`down`, `recover`, `host_filesystem`, `network_update`) can
    /// prove kernel-level mutual exclusion against a running microVM.
    pub(crate) fn try_acquire(dir: &Path, lock_name: &str) -> Result<Self, VmmError> {
        let lock_path = dir.join(lock_name);
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&lock_path)
            .map_err(|source| VmmError::Io {
                context: "opening directory lifecycle lockfile",
                source,
            })?;
        loop {
            // SAFETY: `file` is a valid open file descriptor owned by this function.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Ok(Self { _file: file });
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(VmmError::Io {
                context: "acquiring non-blocking exclusive VM lock",
                source: err,
            });
        }
    }
}

/// Ensure `<data_dir>/vm.lock` exists with mode `0o600` (`O_NOFOLLOW`) without acquiring the lock.
fn ensure_vm_lock_file(data_dir: &Path) -> Result<(), VmmError> {
    let lock_path = data_dir.join("vm.lock");
    let _file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
        .map_err(|source| VmmError::Io {
            context: "ensuring machine vm.lock file exists",
            source,
        })?;
    Ok(())
}

/// Acquire the stable parent-level per-machine lifecycle lock at
/// `<root>/.machine-locks/<name>.lock`.
///
/// Storing lifecycle locks outside `<root>/machines/<name>` ensures `delete_machine`
/// can hold the exclusive lock all the way through `fs::remove_dir_all(&machine_dir)`
/// without unlinking the lockfile or racing concurrent `start`/`stop`/`update`/`create`
/// operations on the same machine name.
fn acquire_machine_lifecycle_lock(root: &Path, name: &str) -> Result<DirectoryLock, VmmError> {
    let _ = validate_absolute_host_path("root", root)?;
    validate_machine_name(name)?;
    let locks_dir = root.join(".machine-locks");
    fs::create_dir_all(&locks_dir).map_err(|source| VmmError::Io {
        context: "creating machine lifecycle lock directory",
        source,
    })?;
    fs::set_permissions(&locks_dir, fs::Permissions::from_mode(0o700)).map_err(|source| {
        VmmError::Io {
            context: "setting machine lifecycle lock directory permissions (0700)",
            source,
        }
    })?;
    DirectoryLock::acquire(&locks_dir, &format!("{name}.lock"))
}

static STARTUP_INTERRUPTED: AtomicBool = AtomicBool::new(false);
static STARTUP_SIGNAL_STATE: Mutex<Option<StartupSignalState>> = Mutex::new(None);

struct SavedSignalAction {
    sig: libc::c_int,
    prev: libc::sigaction,
}

struct StartupSignalState {
    refs: usize,
    saved: Vec<SavedSignalAction>,
}

extern "C" fn handle_startup_interrupt(_sig: libc::c_int) {
    STARTUP_INTERRUPTED.store(true, Ordering::SeqCst);
}

/// Returns `true` if `SIGINT`, `SIGTERM`, or `SIGHUP` arrived during an active startup wait.
pub(crate) fn startup_interrupted() -> bool {
    STARTUP_INTERRUPTED.load(Ordering::SeqCst)
}

/// RAII guard that temporarily intercepts `SIGINT`, `SIGTERM`, and `SIGHUP` while waiting
/// for a freshly spawned detached worker to become ready, so Ctrl-C / `SIGTERM` unwinds
/// through [`DetachedStartupGuard::drop`] and state cleanup instead of leaving an
/// unmanaged detached VM behind.
pub(crate) struct StartupInterruptGuard;

impl StartupInterruptGuard {
    pub(crate) fn flag(&self) -> &'static AtomicBool {
        &STARTUP_INTERRUPTED
    }

    pub(crate) fn is_interrupted(&self) -> bool {
        self.flag().load(Ordering::SeqCst)
    }

    pub(crate) fn install() -> Self {
        let mut slot = STARTUP_SIGNAL_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = slot.as_mut() {
            state.refs += 1;
            return Self;
        }

        STARTUP_INTERRUPTED.store(false, Ordering::SeqCst);
        let mut saved = Vec::new();
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: `libc::sigaction` is a plain C struct; zero-initialization is valid
            // before populating fields or querying the current handler via `sigaction(2)`.
            let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
            // SAFETY: Querying current disposition with null new-action pointer is safe.
            if unsafe { libc::sigaction(sig, std::ptr::null(), &raw mut current) } != 0 {
                continue;
            }
            if current.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            // SAFETY: Zero-initializing `libc::sigaction` before setting handler/mask/flags.
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            action.sa_sigaction = handle_startup_interrupt as *const () as libc::sighandler_t;
            // SAFETY: `action.sa_mask` is a valid `sigset_t` owned by this stack frame.
            unsafe {
                let _ = libc::sigemptyset(&raw mut action.sa_mask);
            }
            action.sa_flags = 0;
            // SAFETY: `handle_startup_interrupt` only performs an atomic store (async-signal-safe).
            let mut prev: libc::sigaction = unsafe { std::mem::zeroed() };
            if unsafe { libc::sigaction(sig, &raw const action, &raw mut prev) } == 0 {
                saved.push(SavedSignalAction { sig, prev });
            }
        }
        *slot = Some(StartupSignalState { refs: 1, saved });
        Self
    }
}

impl Drop for StartupInterruptGuard {
    fn drop(&mut self) {
        let mut slot = STARTUP_SIGNAL_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(state) = slot.as_mut() else {
            return;
        };
        state.refs = state.refs.saturating_sub(1);
        if state.refs == 0 {
            if let Some(removed) = slot.take() {
                for entry in removed.saved {
                    // SAFETY: Restores the exact `libc::sigaction` captured during `install`.
                    unsafe {
                        let _ =
                            libc::sigaction(entry.sig, &raw const entry.prev, std::ptr::null_mut());
                    }
                }
            }
            STARTUP_INTERRUPTED.store(false, Ordering::SeqCst);
        }
    }
}

/// Atomically write raw bytes to `target` with `mode` via a sibling temp file,
/// `sync_all`, and `rename`.
pub(crate) fn write_atomic_bytes_file(
    target: &Path,
    bytes: &[u8],
    mode: u32,
) -> Result<(), VmmError> {
    let parent = target.parent().ok_or_else(|| {
        VmmError::invalid_input("path", "atomic file target has no parent directory")
    })?;
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| VmmError::invalid_input("path", "atomic file target has invalid name"))?;
    let seq = ATOMIC_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    let write_res = (|| -> Result<(), VmmError> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(mode)
            .open(&tmp)
            .map_err(|source| VmmError::Io {
                context: "creating temporary atomic file",
                source,
            })?;
        file.write_all(bytes).map_err(|source| VmmError::Io {
            context: "writing temporary atomic file",
            source,
        })?;
        file.sync_all().map_err(|source| VmmError::Io {
            context: "syncing temporary atomic file",
            source,
        })?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode)).map_err(|source| {
            VmmError::Io {
                context: "setting atomic file permissions",
                source,
            }
        })?;
        fs::rename(&tmp, target).map_err(|source| VmmError::Io {
            context: "atomically installing file",
            source,
        })?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res
}

/// Atomically serialize `value` as pretty JSON to `target` with `mode` via a sibling
/// temporary file, `sync_all`, and `rename`.
pub(crate) fn write_atomic_json_file<T: Serialize>(
    target: &Path,
    value: &T,
    mode: u32,
) -> Result<(), VmmError> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|err| VmmError::Json {
        context: "serializing persistent JSON state",
        reason: err.to_string(),
    })?;
    bytes.push(b'\n');
    write_atomic_bytes_file(target, &bytes, mode)
}

/// Atomically write `bytes` to `target` with `mode` only when `target` is absent,
/// not a regular file, has different permission bits, or has different contents.
///
/// Avoids redundant `fsync` stalls on macOS APFS during repeated machine boots
/// while preserving identical on-disk state and security boundaries (symlinks
/// are never trusted as matching).
pub(crate) fn write_atomic_bytes_file_if_changed(
    target: &Path,
    bytes: &[u8],
    mode: u32,
) -> Result<(), VmmError> {
    if let Ok(meta) = fs::symlink_metadata(target)
        && meta.file_type().is_file()
        && meta.len() == bytes.len() as u64
        && (meta.permissions().mode() & 0o777) == (mode & 0o777)
        && let Ok(existing) = fs::read(target)
        && existing == bytes
    {
        return Ok(());
    }
    write_atomic_bytes_file(target, bytes, mode)
}

/// Atomically serialize `value` as pretty JSON to `target` with `mode` only when
/// the file on disk differs in content, permissions, or file type.
pub(crate) fn write_atomic_json_file_if_changed<T: Serialize>(
    target: &Path,
    value: &T,
    mode: u32,
) -> Result<(), VmmError> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|err| VmmError::Json {
        context: "serializing persistent JSON state",
        reason: err.to_string(),
    })?;
    bytes.push(b'\n');
    write_atomic_bytes_file_if_changed(target, &bytes, mode)
}

/// Read and deserialize a bounded JSON file from disk.
pub(crate) fn read_bounded_json_file<T: DeserializeOwned>(
    path: &Path,
    max_bytes: u64,
    context: &'static str,
) -> Result<T, VmmError> {
    read_pinned_json_file(path, max_bytes, context, None)
}

fn read_pinned_json_file<T: DeserializeOwned>(
    path: &Path,
    max_bytes: u64,
    context: &'static str,
    pin: Option<&str>,
) -> Result<T, VmmError> {
    let mut open = OpenOptions::new();
    open.read(true);
    if pin.is_some() {
        open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = open
        .open(path)
        .map_err(|source| VmmError::Io { context, source })?;
    if pin.is_some() {
        use std::os::unix::fs::MetadataExt;
        let meta = file
            .metadata()
            .map_err(|source| VmmError::Io { context, source })?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.mode() & 0o7777 != 0o600
            || meta.uid() != unsafe { libc::geteuid() }
        {
            return Err(VmmError::invalid_input("machine", "unsafe machine record"));
        }
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| VmmError::Io { context, source })?;
    if bytes.len() as u64 > max_bytes {
        return Err(VmmError::invalid_input(
            "json_file",
            format!("file '{}' exceeds {max_bytes} bytes", path.display()),
        ));
    }
    if pin.is_some_and(|digest| crate::initramfs::sha256_hex(&bytes) != digest) {
        return Err(VmmError::invalid_input(
            "machine",
            "machine record changed before boot",
        ));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| VmmError::invalid_input("json_file", "JSON file must be valid UTF-8"))?;
    serde_json::from_str(&text).map_err(|err| VmmError::Json {
        context,
        reason: err.to_string(),
    })
}

/// Three-state kernel start-token probe separating live processes, confirmed
/// unreaped zombies/dead tasks, and unavailable identity reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessTokenProbe {
    Running(u64),
    ZombieOrDead,
    Unavailable,
}

/// Probe a process's kernel start-time token, distinguishing unreaped zombies
/// from inspection errors or nonexistent PIDs.
///
/// - On macOS: calls `proc_pidinfo(PROC_PIDTBSDINFO, arg=1)` so unreaped zombies
///   return `SZOMB` (`ZombieOrDead`) instead of `ESRCH` while `kill(pid, 0)` still
///   succeeds, and live processes return `pbi_start_tvsec * 1_000_000 + pbi_start_tvusec`
///   (microseconds), matching the 2-line `agent.pid` contract consumed by `runtime-core`.
/// - On Linux: parses `/proc/<pid>/stat`, mapping `Z`/`X`/`x` states to
///   `ZombieOrDead` and field 22 (`starttime`, clock ticks since boot) to
///   `Running(starttime)`.
#[cfg(target_os = "macos")]
pub(crate) fn probe_process_start_token(pid: u32) -> ProcessTokenProbe {
    let Ok(raw_pid) = i32::try_from(pid) else {
        return ProcessTokenProbe::Unavailable;
    };
    if raw_pid <= 0 {
        return ProcessTokenProbe::Unavailable;
    }

    // SAFETY: `libc::proc_bsdinfo` is a C POD struct valid when zero-initialized.
    let mut bsd: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let bsd_size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `bsd` is a writable `proc_bsdinfo` buffer of `bsd_size` bytes.
    // Passing nonzero `arg = 1` includes unreaped zombies so `pbi_status == SZOMB`
    // can be observed directly rather than falling through to `kill(pid, 0) == 0`.
    let got = unsafe {
        libc::proc_pidinfo(
            raw_pid,
            libc::PROC_PIDTBSDINFO,
            1,
            (&mut bsd as *mut libc::proc_bsdinfo).cast(),
            bsd_size,
        )
    };
    if got < bsd_size {
        return ProcessTokenProbe::Unavailable;
    }
    if bsd.pbi_status == libc::SZOMB {
        return ProcessTokenProbe::ZombieOrDead;
    }

    let start_micros = bsd
        .pbi_start_tvsec
        .saturating_mul(1_000_000)
        .saturating_add(bsd.pbi_start_tvusec);
    if start_micros != 0 {
        ProcessTokenProbe::Running(start_micros)
    } else {
        ProcessTokenProbe::Unavailable
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn probe_process_start_token(pid: u32) -> ProcessTokenProbe {
    if pid == 0 {
        return ProcessTokenProbe::Unavailable;
    }
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return ProcessTokenProbe::Unavailable;
    };
    parse_process_stat(&stat)
}

/// A start token that no process has. Loading a record from another host boot
/// installs it, because Linux start times are only unique within one boot.
pub(crate) const FOREIGN_BOOT_TOKEN: u64 = u64::MAX;

/// Identify the current host boot where start tokens depend on it. Records keep
/// this beside the unchanged token, so older records stay readable. Other hosts
/// use calendar start times and need no boot identity.
#[cfg(target_os = "linux")]
pub(crate) fn host_boot_id() -> Result<Option<String>, VmmError> {
    let id =
        fs::read_to_string("/proc/sys/kernel/random/boot_id").map_err(|source| VmmError::Io {
            context: "reading the host boot identity",
            source,
        })?;
    let id = id.trim();
    if id.len() != 36 || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return Err(VmmError::supervisor(
            "host_boot",
            "the host boot identity is not valid",
        ));
    }
    Ok(Some(id.to_owned()))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn host_boot_id() -> Result<Option<String>, VmmError> {
    Ok(None)
}

/// The file in a stack's private directory that ties a process to that stack.
#[cfg(target_os = "linux")]
pub(crate) enum OwnedFile<'a> {
    /// A worker holds the exclusive lock beside its agent socket.
    Locked(&'a Path),
    /// A detached proxy writes both of its output streams to its log.
    Output(&'a Path),
}

/// Whether a process shows that it is the named internal process of one stack.
/// It must have been launched with exactly these first arguments, and hold the
/// stack's file for its own purpose. The last argument is that stack's path, so
/// another spelling of the same path is equal. Carrying the arguments elsewhere, or only
/// reading the file, shows nothing. Neither does an unreadable process.
#[cfg(target_os = "linux")]
pub(crate) fn process_shows_role(pid: u32, role: &[&std::ffi::OsStr], owned: &OwnedFile) -> bool {
    use std::{
        ffi::OsStr,
        os::unix::{ffi::OsStrExt, fs::MetadataExt},
    };
    let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    let args: Vec<&[u8]> = cmdline.split(|byte| *byte == 0).collect();
    let Some((path, flags)) = role.split_last() else {
        return false;
    };
    if args.len() <= role.len()
        || !args[1..]
            .iter()
            .zip(flags)
            .all(|(arg, want)| *arg == want.as_bytes())
        || Path::new(OsStr::from_bytes(args[role.len()])) != Path::new(path)
    {
        return false;
    }
    let (OwnedFile::Locked(path) | OwnedFile::Output(path)) = owned;
    let Ok(file) = fs::symlink_metadata(path) else {
        return false;
    };
    // Following a descriptor's link reports the open file itself.
    let holds = |fd: &str| {
        file.is_file()
            && fs::metadata(format!("/proc/{pid}/fd/{fd}"))
                .is_ok_and(|held| held.dev() == file.dev() && held.ino() == file.ino())
    };
    let info = |fd: &str| fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}")).ok();
    match owned {
        OwnedFile::Output(_) => ["1", "2"].iter().all(|fd| {
            holds(fd)
                && info(fd).is_some_and(|text| {
                    text.lines()
                        .find_map(|line| line.strip_prefix("flags:"))
                        .and_then(|flags| i32::from_str_radix(flags.trim(), 8).ok())
                        .is_some_and(|flags| flags & libc::O_ACCMODE != libc::O_RDONLY)
                })
        }),
        OwnedFile::Locked(_) => fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|open| {
            open.flatten().any(|entry| {
                entry.file_name().to_str().is_some_and(|fd| {
                    holds(fd)
                        && info(fd).is_some_and(|text| {
                            text.lines().any(|line| {
                                line.starts_with("lock:")
                                    && line.contains(" FLOCK ")
                                    && line.contains(" WRITE ")
                            })
                        })
                })
            })
        }),
    }
}

/// Linux reports the thread group leader's state for the whole process. A VMM
/// worker's leader can exit while a vCPU thread still tears down the guest and
/// holds the worker's descriptors and socket locks. Only a zombie without other
/// threads has released them.
#[cfg(any(target_os = "linux", test))]
fn parse_process_stat(stat: &str) -> ProcessTokenProbe {
    let Some((_, after_comm)) = stat.rsplit_once(") ") else {
        return ProcessTokenProbe::Unavailable;
    };
    // The first value is field 3, so field N has index N - 3.
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    let number = |field: usize| {
        fields
            .get(field - 3)
            .and_then(|raw| raw.parse::<u64>().ok())
    };
    match fields.first() {
        Some(&"Z") => match number(20) {
            Some(threads) if threads > 1 => {}
            Some(_) => return ProcessTokenProbe::ZombieOrDead,
            None => return ProcessTokenProbe::Unavailable,
        },
        Some(&("X" | "x")) => return ProcessTokenProbe::ZombieOrDead,
        Some(_) => {}
        None => return ProcessTokenProbe::Unavailable,
    }
    match number(22) {
        Some(starttime) if starttime != 0 => ProcessTokenProbe::Running(starttime),
        _ => ProcessTokenProbe::Unavailable,
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn probe_process_start_token(_pid: u32) -> ProcessTokenProbe {
    ProcessTokenProbe::Unavailable
}

/// Read a non-zero kernel start-time token for a live (non-zombie) process.
pub(crate) fn process_start_token(pid: u32) -> Option<u64> {
    match probe_process_start_token(pid) {
        ProcessTokenProbe::Running(tok) => Some(tok),
        ProcessTokenProbe::ZombieOrDead | ProcessTokenProbe::Unavailable => None,
    }
}

/// Non-blocking reap helper in case `pid` happens to be an exited direct child of
/// the current process (harmless `ECHILD` for detached workers owned by init).
fn try_reap_direct_child(pid: u32) {
    if let Ok(raw_pid) = i32::try_from(pid)
        && raw_pid > 0
    {
        let mut status: libc::c_int = 0;
        // SAFETY: `waitpid` with `WNOHANG` and a valid stack `status` pointer is safe;
        // if `raw_pid` is not a direct child, the kernel simply returns `-1` (`ECHILD`).
        unsafe {
            let _ = libc::waitpid(raw_pid, &mut status, libc::WNOHANG);
        }
    }
}

/// Verify that `pid` is currently alive AND matches `expected_token`.
///
/// Never relies on raw `kill(pid, 0)` alone; returns `false` if the process has
/// exited, is a zombie, or if the PID was recycled by an unrelated process.
/// Three-state outcome of verifying whether a recorded `(pid, start_token)` process is still
/// running, confirmed absent/replaced, or indeterminate due to an identity-inspection failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VerifiedProcessState {
    Alive,
    ExitedOrReplaced,
    Unknown,
}

pub(crate) fn inspect_verified_process_state_from_probe(
    pid: u32,
    expected_token: u64,
    probe_exists: impl FnOnce(u32) -> io::Result<bool>,
    probe_token: impl FnOnce(u32) -> ProcessTokenProbe,
) -> VerifiedProcessState {
    if pid == 0 || expected_token == 0 {
        return VerifiedProcessState::Unknown;
    }
    match probe_token(pid) {
        ProcessTokenProbe::Running(tok) if tok == expected_token => VerifiedProcessState::Alive,
        ProcessTokenProbe::Running(_) | ProcessTokenProbe::ZombieOrDead => {
            VerifiedProcessState::ExitedOrReplaced
        }
        ProcessTokenProbe::Unavailable => match probe_exists(pid) {
            Ok(false) => VerifiedProcessState::ExitedOrReplaced,
            Ok(true) | Err(_) => VerifiedProcessState::Unknown,
        },
    }
}

#[cfg(test)]
pub(crate) fn inspect_verified_process_state_with(
    pid: u32,
    expected_token: u64,
    probe_exists: impl FnOnce(u32) -> io::Result<bool>,
    read_token: impl FnOnce(u32) -> Option<u64>,
) -> VerifiedProcessState {
    inspect_verified_process_state_from_probe(pid, expected_token, probe_exists, |target_pid| {
        match read_token(target_pid) {
            Some(tok) => ProcessTokenProbe::Running(tok),
            None => ProcessTokenProbe::Unavailable,
        }
    })
}

/// Inspect `(pid, expected_token)` distinguishing confirmed alive, confirmed exited/replaced,
/// and unknown (e.g. process exists or `EPERM` while kernel start-token inspection failed).
pub(crate) fn inspect_verified_process_state(
    pid: u32,
    expected_token: u64,
) -> VerifiedProcessState {
    if pid == 0 || expected_token == 0 {
        return VerifiedProcessState::Unknown;
    }
    // The record's own boot is over. Whatever has this PID now, even another
    // user's unreadable process, is not the recorded one.
    if expected_token == FOREIGN_BOOT_TOKEN {
        return VerifiedProcessState::ExitedOrReplaced;
    }
    try_reap_direct_child(pid);
    inspect_verified_process_state_from_probe(
        pid,
        expected_token,
        probe_process_exists,
        probe_process_start_token,
    )
}

fn probe_process_exists(pid: u32) -> io::Result<bool> {
    let Ok(raw_pid) = libc::pid_t::try_from(pid) else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    };
    // SAFETY: `kill(pid, 0)` probes process existence without delivering a signal.
    let rc = unsafe { libc::kill(raw_pid, 0) };
    if rc == 0 {
        Ok(true)
    } else {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            Ok(false)
        } else {
            Err(err)
        }
    }
}

/// Identify whatever has `pid` now, for a record that lacks a start time. One
/// read supplies both the state and the token, so a failed read cannot make a
/// later one look like a replacement. Only a zombie or an absent PID is gone.
pub(crate) fn identify_process_from_probe(
    pid: u32,
    probe_exists: impl FnOnce(u32) -> io::Result<bool>,
    probe_token: impl FnOnce(u32) -> ProcessTokenProbe,
) -> (VerifiedProcessState, u64) {
    if pid == 0 {
        return (VerifiedProcessState::Unknown, 0);
    }
    match probe_token(pid) {
        ProcessTokenProbe::Running(token) => (VerifiedProcessState::Alive, token),
        ProcessTokenProbe::ZombieOrDead => (VerifiedProcessState::ExitedOrReplaced, 0),
        ProcessTokenProbe::Unavailable => match probe_exists(pid) {
            Ok(false) => (VerifiedProcessState::ExitedOrReplaced, 0),
            Ok(true) | Err(_) => (VerifiedProcessState::Unknown, 0),
        },
    }
}

pub(crate) fn identify_process(pid: u32) -> (VerifiedProcessState, u64) {
    try_reap_direct_child(pid);
    identify_process_from_probe(pid, probe_process_exists, probe_process_start_token)
}

pub(crate) fn verify_process_alive(pid: u32, expected_token: u64) -> bool {
    inspect_verified_process_state(pid, expected_token) == VerifiedProcessState::Alive
}

/// Non-blocking probe for whether a live worker currently holds the sibling
/// `.<name>.lock` advisory `flock(2)` beside `socket_path`.
pub(crate) fn probe_socket_lock_held(socket_path: &Path) -> Result<bool, VmmError> {
    let Some(file_name) = socket_path.file_name() else {
        return Ok(false);
    };
    let Some(parent) = socket_path.parent() else {
        return Ok(false);
    };
    let mut lock_name = OsString::from(".");
    lock_name.push(file_name);
    lock_name.push(".lock");
    let lock_path = parent.join(lock_name);
    let lock_file = match OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(source) => {
            return Err(VmmError::Io {
                context: "checking sibling socket ownership lock",
                source,
            });
        }
    };
    // SAFETY: `lock_file` is an open descriptor owned by this scope.
    let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(false);
    }
    let err = io::Error::last_os_error();
    if matches!(
        err.raw_os_error(),
        Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
    ) {
        return Ok(true);
    }
    Err(VmmError::Io {
        context: "probing sibling socket ownership lock",
        source: err,
    })
}

/// Check whether a persisted worker is still live.
///
/// When `start_token != 0`, verifies exact kernel process identity via
/// [`verify_process_alive`]. When a legacy or corrupted state file carries
/// `start_token == 0`, falls back to owned socket-lock / agent-socket probes
/// rather than misclassifying a live worker as dead (and never uses raw
/// `kill(pid, 0)`).
pub(crate) fn is_worker_live(pid: u32, start_token: u64, agent_sock: &Path) -> bool {
    if start_token != 0 {
        return verify_process_alive(pid, start_token);
    }
    probe_socket_lock_held(agent_sock).unwrap_or(false)
        || connect_ready_agent(agent_sock, Duration::from_millis(100)).is_ok()
}

/// Wait up to `timeout` for a zero-token worker (detected via owned socket lock
/// or responsive `agent.sock`) to exit after a graceful shutdown request.
///
/// Never signals `pid` without a verified kernel start token; returns `true`
/// once the worker is no longer live.
pub(crate) fn wait_for_unverified_worker_exit(
    pid: u32,
    agent_sock: &Path,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    while is_worker_live(pid, 0, agent_sock) {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(DEFAULT_POLL_INTERVAL);
    }
    true
}

/// Send `signal` to `pid` ONLY after re-verifying that its kernel start token
/// still equals `expected_token`.
#[cfg(not(target_os = "linux"))]
fn signal_verified_process(pid: u32, expected_token: u64, signal: libc::c_int) -> bool {
    if !verify_process_alive(pid, expected_token) {
        return false;
    }
    let Ok(raw_pid) = i32::try_from(pid) else {
        return false;
    };
    if raw_pid <= 0 {
        return false;
    }
    // SAFETY: `raw_pid` is strictly positive and was just verified against `expected_token`.
    let rc = unsafe { libc::kill(raw_pid, signal) };
    rc == 0
}

/// Pin the process first, then verify its identity, so a reused PID can never
/// receive the signal. A kernel without pidfds sends nothing, and the caller
/// keeps the ownership record.
#[cfg(target_os = "linux")]
fn signal_verified_process(pid: u32, expected_token: u64, signal: libc::c_int) -> bool {
    use std::os::fd::{FromRawFd, OwnedFd, RawFd};
    let Some(raw_pid) = libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 0) else {
        return false;
    };
    // SAFETY: `pidfd_open` takes scalar arguments and returns a new descriptor.
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, raw_pid, 0) };
    let Ok(raw) = RawFd::try_from(raw) else {
        return false;
    };
    if raw < 0 {
        return false;
    }
    // SAFETY: `raw` is a newly opened descriptor owned only here.
    let process = unsafe { OwnedFd::from_raw_fd(raw) };
    if !verify_process_alive(pid, expected_token) {
        return false;
    }
    // SAFETY: `process` stays open for the call, and a null siginfo is allowed.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            process.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    rc == 0
}

/// Give an unreadable identity a bounded time to become readable. Do not delay a
/// known one.
pub(crate) fn readable_state(
    limit: Duration,
    mut inspect: impl FnMut() -> VerifiedProcessState,
) -> VerifiedProcessState {
    let deadline = Instant::now() + limit;
    loop {
        let state = inspect();
        if state != VerifiedProcessState::Unknown || Instant::now() >= deadline {
            return state;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// During exit the kernel can stop exposing a start token before the PID
/// disappears. Keep polling through Unknown, but never use it to escalate.
fn wait_after_signal(
    timeout: Duration,
    mut inspect: impl FnMut() -> VerifiedProcessState,
) -> VerifiedProcessState {
    let deadline = Instant::now() + timeout;
    loop {
        let state = inspect();
        let remaining = deadline.saturating_duration_since(Instant::now());
        if state == VerifiedProcessState::ExitedOrReplaced || remaining.is_zero() {
            return state;
        }
        thread::sleep(DEFAULT_POLL_INTERVAL.min(remaining));
    }
}

/// Settle the final state before an ownership record is deleted. An exiting
/// process can briefly hide its identity, so allow it a bounded time to finish.
pub(crate) fn settled_process_state(pid: u32, expected_token: u64) -> VerifiedProcessState {
    wait_after_signal(Duration::from_secs(1), || {
        inspect_verified_process_state(pid, expected_token)
    })
}

/// Wait up to `grace` for a verified process to exit naturally, then escalate to
/// `SIGTERM` (2s) and `SIGKILL` (1s), re-verifying identity before every signal.
///
/// Returns `true` if the process exited cleanly before any signal was needed.
pub(crate) fn wait_or_terminate_verified_process(
    pid: u32,
    expected_token: u64,
    grace: Duration,
) -> bool {
    let deadline = Instant::now() + grace;
    while verify_process_alive(pid, expected_token) {
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(DEFAULT_POLL_INTERVAL);
    }
    if !verify_process_alive(pid, expected_token) {
        return true;
    }

    let inspect = || inspect_verified_process_state(pid, expected_token);
    let _ = signal_verified_process(pid, expected_token, libc::SIGTERM);
    if wait_after_signal(Duration::from_secs(2), inspect) == VerifiedProcessState::Alive {
        let _ = signal_verified_process(pid, expected_token, libc::SIGKILL);
        wait_after_signal(Duration::from_secs(1), inspect);
    }
    false
}

/// RAII guard for a freshly spawned detached worker during startup.
///
/// If startup fails before [`Self::disarm`] is called, the guard terminates and
/// reaps the just-spawned child cleanly so no orphan worker is ever left behind.
pub(crate) struct DetachedStartupGuard {
    child: Child,
    start_token: u64,
    armed: bool,
}

impl DetachedStartupGuard {
    pub(crate) fn new(child: Child, start_token: u64) -> Self {
        Self {
            child,
            start_token,
            armed: true,
        }
    }

    pub(crate) fn pid(&self) -> u32 {
        self.child.id()
    }

    pub(crate) const fn start_token(&self) -> u64 {
        self.start_token
    }

    fn set_start_token(&mut self, start_token: u64) {
        self.start_token = start_token;
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// Disarm cleanup once startup has succeeded and state is durably persisted.
    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for DetachedStartupGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Ok(Some(_)) = self.child.try_wait() {
            return;
        }
        let pid = self.child.id();
        if self.start_token != 0 {
            let _ = signal_verified_process(pid, self.start_token, libc::SIGTERM);
        } else if let Ok(raw_pid) = i32::try_from(pid)
            && raw_pid > 0
        {
            // SAFETY: `raw_pid` is our still-unreaped direct child.
            unsafe {
                let _ = libc::kill(raw_pid, libc::SIGTERM);
            }
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(DEFAULT_POLL_INTERVAL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Remove a stale Unix socket strictly inside `owned_dir` ONLY after confirming no
/// live worker holds its sibling `.<name>.lock` advisory lock and that the target
/// is an actual Unix socket (`S_IFSOCK`, never a symlink or regular file).
pub(crate) fn remove_owned_stale_socket(
    owned_dir: &Path,
    socket_path: &Path,
) -> Result<bool, VmmError> {
    if !socket_path.starts_with(owned_dir) {
        return Ok(false);
    }
    let meta = match fs::symlink_metadata(socket_path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(source) => {
            return Err(VmmError::Io {
                context: "inspecting owned socket path before cleanup",
                source,
            });
        }
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
        return Err(VmmError::invalid_input(
            "socket_path",
            format!(
                "refusing to remove non-socket entry at '{}'",
                socket_path.display()
            ),
        ));
    }

    // Confirm no live `hack-vmm` worker currently holds the sibling advisory flock.
    if let Some(file_name) = socket_path.file_name() {
        let mut lock_name = OsString::from(".");
        lock_name.push(file_name);
        lock_name.push(".lock");
        let lock_path = socket_path.parent().unwrap_or(owned_dir).join(lock_name);
        if lock_path.exists() {
            let lock_file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&lock_path)
                .map_err(|source| VmmError::Io {
                    context: "checking sibling socket ownership lock",
                    source,
                })?;
            // SAFETY: `lock_file` is an open descriptor owned by this scope.
            let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 {
                let err = io::Error::last_os_error();
                if matches!(
                    err.raw_os_error(),
                    Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
                ) {
                    return Err(VmmError::invalid_input(
                        "socket_path",
                        format!(
                            "Unix socket '{}' is still held by a live worker",
                            socket_path.display()
                        ),
                    ));
                }
                return Err(VmmError::Io {
                    context: "probing sibling socket ownership lock",
                    source: err,
                });
            }
            // Holding the exclusive flock while removing the stale socket prevents
            // races against any concurrent worker claiming the same socket.
            match fs::remove_file(socket_path) {
                Ok(()) => return Ok(true),
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(source) => {
                    return Err(VmmError::Io {
                        context: "removing stale owned Unix socket",
                        source,
                    });
                }
            }
        }
    }

    match fs::remove_file(socket_path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(VmmError::Io {
            context: "removing stale owned Unix socket",
            source,
        }),
    }
}

pub(crate) fn library_path_env_var() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "DYLD_LIBRARY_PATH"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "LD_LIBRARY_PATH"
    }
}

/// Resolve a verified non-zero kernel start token for a freshly spawned direct child.
///
/// Fails closed if the child exits before its token can be read or if the kernel
/// cannot supply a non-zero token within the bounded retry window, allowing the
/// caller's [`DetachedStartupGuard`] to reap the child instead of persisting `0`.
fn resolve_spawned_start_token(guard: &mut DetachedStartupGuard) -> Result<u64, VmmError> {
    let pid = guard.pid();
    let deadline = Instant::now() + Duration::from_millis(250);
    loop {
        if let Some(status) = guard.try_wait().map_err(|source| VmmError::Io {
            context: "checking freshly spawned worker exit status",
            source,
        })? {
            return Err(VmmError::supervisor(
                "spawn_detached_worker",
                format!(
                    "detached worker pid {pid} exited early ({status}) before start token could be verified"
                ),
            ));
        }
        if let Some(token) = process_start_token(pid)
            && token != 0
        {
            return Ok(token);
        }
        if Instant::now() >= deadline {
            return Err(VmmError::supervisor(
                "spawn_detached_worker",
                format!(
                    "failed to obtain verified non-zero kernel start token for detached worker pid {pid}"
                ),
            ));
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// Spawn a detached background subprocess (`setsid()`, stdin `/dev/null`, stdout & stderr
/// redirected to `log_path`) and return a [`DetachedStartupGuard`] armed until disarmed.
pub(crate) fn spawn_detached_worker(
    cmd: &mut Command,
    log_path: &Path,
) -> Result<DetachedStartupGuard, VmmError> {
    spawn_detached_worker_with_inherited_fds(cmd, log_path, &[])
}

/// Spawn a detached background subprocess like [`spawn_detached_worker`], additionally clearing
/// `FD_CLOEXEC` on up to 4 descriptors in `inherit_fds` inside the child's `pre_exec` hook so
/// only this child inherits those descriptors across `execve`.
pub(crate) fn spawn_detached_worker_with_inherited_fds(
    cmd: &mut Command,
    log_path: &Path,
    inherit_fds: &[libc::c_int],
) -> Result<DetachedStartupGuard, VmmError> {
    if inherit_fds.len() > 4 {
        return Err(VmmError::invalid_input(
            "inherit_fds",
            "at most 4 inherited descriptors are supported",
        ));
    }
    let mut fd_buf = [-1 as libc::c_int; 4];
    for (slot, &fd) in fd_buf.iter_mut().zip(inherit_fds.iter()) {
        *slot = fd;
    }
    let fd_count = inherit_fds.len();

    let stdout_file =
        crate::live_boot::open_worker_log(log_path).map_err(|source| VmmError::Io {
            context: "creating detached worker log file",
            source,
        })?;
    let stderr_file = stdout_file.try_clone().map_err(|source| VmmError::Io {
        context: "cloning detached worker log file descriptor",
        source,
    })?;

    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));

    // SAFETY: `setsid(2)` and `fcntl(F_GETFD/F_SETFD)` are async-signal-safe, allocate nothing,
    // and operate strictly on fixed stack values copied into the closure before `fork(2)`.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            for &fd in &fd_buf[..fd_count] {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags < 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }

    let child = cmd.spawn().map_err(|source| VmmError::Io {
        context: "spawning detached hack-vmm worker subprocess",
        source,
    })?;
    let mut guard = DetachedStartupGuard::new(child, 0);
    let token = resolve_spawned_start_token(&mut guard)?;
    guard.set_start_token(token);
    Ok(guard)
}

/// Poll `agent_sock` until `hack-vm-protocol` `Hello` + `Facts` completes, watching
/// `guard` for early worker exit, and run `on_ready` on the negotiated [`Session`].
pub(crate) fn with_ready_agent_session<T, F>(
    agent_sock: &Path,
    guard: &mut DetachedStartupGuard,
    timeout: Duration,
    context: &'static str,
    on_ready: F,
) -> Result<(GuestFactsSummary, T), VmmError>
where
    F: FnOnce(&mut Session<'_>, &GuestFactsSummary) -> Result<T, VmmError>,
{
    let deadline = Instant::now() + timeout;
    let mut attempts: u32 = 0;

    loop {
        if startup_interrupted() {
            return Err(VmmError::supervisor(
                context,
                "interrupted while waiting for guest agent readiness",
            ));
        }
        if let Some(status) = guard.try_wait().map_err(|source| VmmError::Io {
            context: "checking detached VMM worker status",
            source,
        })? {
            return Err(VmmError::supervisor(
                context,
                format!("VMM worker exited early ({status}) before guest agent became ready"),
            ));
        }

        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(VmmError::supervisor(
                context,
                format!(
                    "timed out after {}ms waiting for guest agent on '{}' (attempts={attempts})",
                    timeout.as_millis(),
                    agent_sock.display()
                ),
            ));
        };

        attempts = attempts.saturating_add(1);
        let stream = match UnixStream::connect(agent_sock) {
            Ok(s) => s,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) =>
            {
                if startup_interrupted() {
                    return Err(VmmError::supervisor(
                        context,
                        "interrupted while waiting for guest agent readiness",
                    ));
                }
                thread::sleep(DEFAULT_POLL_INTERVAL.min(remaining));
                continue;
            }
            Err(source) => {
                return Err(VmmError::Io {
                    context: "connecting to guest agent Unix socket",
                    source,
                });
            }
        };

        let attempt_timeout = remaining.min(Duration::from_secs(1));
        let mut session = match Session::negotiate(&stream, attempt_timeout) {
            Ok(s) => s,
            Err(
                ProtoError::Closed
                | ProtoError::Refused
                | ProtoError::Truncated
                | ProtoError::Io
                | ProtoError::Deadline,
            ) => {
                drop(stream);
                if startup_interrupted() {
                    return Err(VmmError::supervisor(
                        context,
                        "interrupted while negotiating guest agent session",
                    ));
                }
                thread::sleep(DEFAULT_POLL_INTERVAL.min(remaining));
                continue;
            }
            Err(source) => {
                return Err(VmmError::Protocol {
                    context: "negotiating hack-vm-protocol session",
                    source,
                });
            }
        };

        let facts_resp = match session.execute(&Request::Facts {}) {
            Ok(resp) => resp,
            Err(
                ProtoError::Closed | ProtoError::Refused | ProtoError::Truncated | ProtoError::Io,
            ) => {
                drop(stream);
                if startup_interrupted() {
                    return Err(VmmError::supervisor(
                        context,
                        "interrupted while fetching guest Facts",
                    ));
                }
                thread::sleep(DEFAULT_POLL_INTERVAL.min(remaining));
                continue;
            }
            Err(source) => {
                return Err(VmmError::Protocol {
                    context: "fetching guest Facts",
                    source,
                });
            }
        };

        let facts = match facts_resp {
            Response::Facts {
                arch,
                kernel,
                agent_version,
                unix_ms,
                boot,
                incarnation,
            } if boot == session.boot && incarnation == session.incarnation => GuestFactsSummary {
                arch,
                kernel,
                agent_version,
                unix_ms,
                boot,
                incarnation,
            },
            other => {
                return Err(VmmError::supervisor(
                    context,
                    format!("unexpected or mismatched Facts response: {other:?}"),
                ));
            }
        };

        if startup_interrupted() {
            return Err(VmmError::supervisor(
                context,
                "interrupted before guest bootstrap completed",
            ));
        }
        session.set_timeout(timeout.max(Duration::from_secs(5)));
        let result = on_ready(&mut session, &facts)?;
        if startup_interrupted() {
            return Err(VmmError::supervisor(
                context,
                "interrupted while guest bootstrap completed",
            ));
        }
        return Ok((facts, result));
    }
}

/// Connect to an already-running machine/stack `agent.sock` using a nonblocking connect
/// bounded by `timeout` so a saturated Unix socket listen backlog cannot block indefinitely.
pub(crate) fn connect_ready_agent(
    agent_sock: &Path,
    timeout: Duration,
) -> Result<UnixStream, VmmError> {
    let deadline = Instant::now() + timeout;
    connect_ready_agent_until(agent_sock, deadline, None)
}

/// Connect to an already-running machine/stack `agent.sock` bounded by `deadline` and an
/// optional cooperative cancellation flag.
pub(crate) fn connect_ready_agent_until(
    agent_sock: &Path,
    deadline: Instant,
    cancel: Option<&AtomicBool>,
) -> Result<UnixStream, VmmError> {
    let stream = crate::control_client::connect_unix_stream_with_deadline_cancelable(
        agent_sock,
        deadline,
        "connect_ready_agent",
        "connecting to running guest agent Unix socket",
        cancel,
    )?;
    let Some(rem) = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
    else {
        return Err(VmmError::supervisor(
            "connect_ready_agent",
            "timed out connecting to running guest agent Unix socket",
        ));
    };
    let floor = rem.max(Duration::from_micros(1));
    let _ = stream.set_read_timeout(Some(floor));
    let _ = stream.set_write_timeout(Some(floor));
    Ok(stream)
}

// ============================================================================
// Machine Config Generation & Bootstrap Session
// ============================================================================

/// Generate a validated [`VmConfig`] from a persisted [`MachineSpec`].
pub fn build_vm_config(
    spec: &MachineSpec,
    machine_dir: &Path,
    effective_rootfs_dir: &Path,
) -> Result<VmConfig, VmmError> {
    spec.validate(machine_dir)?;
    let _ = validate_absolute_host_path("rootfs", effective_rootfs_dir)?;

    let mut disks = Vec::new();
    if let Some(ref storage) = spec.storage_disk {
        disks.push(DiskSpec {
            id: "storage".to_owned(),
            path: storage.clone(),
            format: DiskFormat::Raw,
            read_only: false,
        });
    }
    if let Some(ref overlay) = spec.overlay_disk {
        disks.push(DiskSpec {
            id: "overlay".to_owned(),
            path: overlay.clone(),
            format: DiskFormat::Raw,
            read_only: false,
        });
    }

    let mut shares: Vec<ShareSpec> = spec
        .volumes
        .iter()
        .map(|vol| ShareSpec {
            tag: vol.tag.clone(),
            host_path: vol.host_path.clone(),
            hot_reload_root: None,
        })
        .collect();
    let mut read_only_share_tags: Vec<String> = spec
        .volumes
        .iter()
        .filter(|vol| vol.readonly)
        .map(|vol| vol.tag.clone())
        .collect();
    if spec.rosetta
        && Path::new(HOST_ROSETTA_DIR).is_dir()
        && !shares.iter().any(|share| share.tag == "rosetta")
    {
        shares.push(ShareSpec {
            tag: "rosetta".to_owned(),
            host_path: PathBuf::from(HOST_ROSETTA_DIR),
            hot_reload_root: None,
        });
        read_only_share_tags.push("rosetta".to_owned());
    }

    let data_dir = spec.effective_data_dir(machine_dir);
    let agent_sock = data_dir.join("agent.sock");
    let control_sock = data_dir.join("control.sock");
    let console_log = machine_dir.join("console.log");

    let mut vsock_bridges =
        Vec::with_capacity(1 + spec.exposed_sockets.len() + spec.mounted_sockets.len());
    vsock_bridges.push(VsockBridge {
        port: AGENT_VSOCK_PORT,
        host_socket_path: agent_sock,
        listen: true,
    });
    for exp in &spec.exposed_sockets {
        vsock_bridges.push(VsockBridge {
            port: exp.vsock_port,
            host_socket_path: exp.host_socket_path.clone(),
            listen: true,
        });
    }
    for mnt in &spec.mounted_sockets {
        vsock_bridges.push(VsockBridge {
            port: mnt.vsock_port,
            host_socket_path: mnt.host_socket_path.clone(),
            listen: false,
        });
    }

    let tsi_features = match spec.net_mode {
        NetworkMode::Isolated => 0,
        NetworkMode::Internet | NetworkMode::HostGateway | NetworkMode::ApprovedHosts => {
            KRUN_TSI_HIJACK_INET
        }
    };
    let egress_policy = match spec.net_mode {
        NetworkMode::Isolated | NetworkMode::Internet => None,
        NetworkMode::HostGateway => {
            if spec.allow_cidrs.is_empty() {
                return Err(VmmError::invalid_input(
                    "allow_cidrs",
                    "host-gateway network mode requires at least one allow_cidr",
                ));
            }
            Some(EgressPolicySpec {
                cidrs: spec.allow_cidrs.clone(),
                egress_hosts: Vec::new(),
                dns_resolvers: Vec::new(),
            })
        }
        NetworkMode::ApprovedHosts => {
            if spec.allow_cidrs.is_empty() && spec.allow_hosts.is_empty() {
                return Err(VmmError::invalid_input(
                    "allow_hosts",
                    "approved-hosts network mode requires at least one allow_host or allow_cidr",
                ));
            }
            let dns_resolvers = if spec.allow_hosts.is_empty() {
                Vec::new()
            } else {
                DEFAULT_EGRESS_DNS_RESOLVERS
                    .iter()
                    .map(|addr| (*addr).to_owned())
                    .collect()
            };
            Some(EgressPolicySpec {
                cidrs: spec.allow_cidrs.clone(),
                egress_hosts: spec.allow_hosts.clone(),
                dns_resolvers,
            })
        }
    };

    let cfg = VmConfig {
        initial_vcpus: spec.cpus,
        max_vcpus: spec.cpus,
        initial_memory_mib: spec.memory_mib,
        max_memory_mib: spec.memory_mib,
        root_dir: Some(effective_rootfs_dir.to_path_buf()),
        disks,
        shares,
        read_only_share_tags,
        share_umask: DEFAULT_SHARE_UMASK,
        vsock_bridges,
        tsi_features,
        egress_policy,
        agent_launch: AgentLaunchSpec {
            exec_path: "/init".to_owned(),
            argv: vec![
                "--init".to_owned(),
                "--vsock-port".to_owned(),
                AGENT_VSOCK_PORT.to_string(),
            ],
            env: Vec::new(),
            workdir: "/".to_owned(),
            rlimits: vec![DEFAULT_GUEST_NOFILE_RLIMIT.to_owned()],
        },
        control_socket: Some(control_sock),
        disable_implicit_init: true,
        console_log: Some(console_log),
        ..VmConfig::default()
    };
    cfg.validate()?;
    Ok(cfg)
}

/// Execute machine bootstrap RPCs over an active `hack-vm-protocol` v2 [`Session`].
///
/// Steps performed in order:
/// 1. If label `hack-local.owner` is set, `owner_token_staged` is true, and `CAP_BOOTSTRAP`
///    is negotiated: `verify_owner`.
/// 2. If `storage_disk` is configured: `mount_disk("/dev/vda", "/storage", "ext4", false)`.
/// 3. For each configured volume: `configure_mount(tag, guest_path, readonly)`.
/// 4. If `rosetta` is enabled: `enable_rosetta("/mnt/rosetta/rosetta")`.
/// 5. For each exposed socket: `expose_unix_socket(guest_path, vsock_port, 0o600)`.
/// 6. For each mounted socket: `mount_unix_socket(guest_path, vsock_port, 0o600)`.
pub fn bootstrap_machine_session(
    session: &mut Session<'_>,
    spec: &MachineSpec,
    owner_token_staged: bool,
) -> Result<MachineBootstrapReport, VmmError> {
    let mut report = MachineBootstrapReport::default();

    let needs_bootstrap = spec.storage_disk.is_some()
        || spec.overlay_disk.is_some()
        || !spec.volumes.is_empty()
        || spec.rosetta;
    if needs_bootstrap && !session.has_capability(CAP_BOOTSTRAP) {
        return Err(VmmError::MissingCapability {
            required: CAP_BOOTSTRAP,
            negotiated: session.capabilities,
        });
    }

    let needs_sockets = !spec.exposed_sockets.is_empty() || !spec.mounted_sockets.is_empty();
    if needs_sockets && !session.has_capability(CAP_SOCKETS) {
        return Err(VmmError::MissingCapability {
            required: CAP_SOCKETS,
            negotiated: session.capabilities,
        });
    }

    if owner_token_staged
        && session.has_capability(CAP_BOOTSTRAP)
        && let Some(token) = spec.labels.get(OWNER_TOKEN_LABEL)
        && !token.is_empty()
    {
        let _ = session
            .verify_owner(token.clone())
            .map_err(|source| VmmError::Protocol {
                context: "verifying machine owner token",
                source,
            })?;
        report.owner_verified = true;
    }

    if spec.storage_disk.is_some() {
        let _ = session
            .mount_disk("/dev/vda", "/storage", "ext4", false)
            .map_err(|source| VmmError::Protocol {
                context: "mounting machine persistent storage disk at /storage",
                source,
            })?;
        report.storage_mounted = true;
    }

    if spec.overlay_disk.is_some() {
        let overlay_dev = if spec.storage_disk.is_some() {
            "/dev/vdb"
        } else {
            "/dev/vda"
        };
        let _ = session
            .mount_disk(overlay_dev, "/overlay", "ext4", false)
            .map_err(|source| VmmError::Protocol {
                context: "mounting machine persistent overlay disk at /overlay",
                source,
            })?;
        report.overlay_mounted = true;
    }

    for vol in &spec.volumes {
        let _ = session
            .configure_mount(vol.tag.clone(), vol.guest_path.clone(), vol.readonly)
            .map_err(|source| VmmError::Protocol {
                context: "mounting machine virtiofs volume",
                source,
            })?;
        report.volumes_mounted += 1;
    }

    if spec.rosetta {
        let _ = session
            .enable_rosetta(DEFAULT_ROSETTA_BINFMT_PATH)
            .map_err(|source| VmmError::Protocol {
                context: "enabling Rosetta binfmt_misc",
                source,
            })?;
        report.rosetta_enabled = true;
    }

    for exp in &spec.exposed_sockets {
        let _ = session
            .expose_unix_socket(exp.guest_path.clone(), exp.vsock_port, BRIDGED_SOCKET_MODE)
            .map_err(|source| VmmError::Protocol {
                context: "exposing guest Unix socket over vsock",
                source,
            })?;
        report.exposed_sockets_ready += 1;
    }

    for mnt in &spec.mounted_sockets {
        let _ = session
            .mount_unix_socket(mnt.guest_path.clone(), mnt.vsock_port, BRIDGED_SOCKET_MODE)
            .map_err(|source| VmmError::Protocol {
                context: "mounting host Unix socket into guest over vsock",
                source,
            })?;
        report.mounted_sockets_ready += 1;
    }

    Ok(report)
}

// ============================================================================
// Persistent Machine Lifecycle Operations
// ============================================================================

/// Create and atomically persist a new persistent machine at `<root>/machines/<name>/machine.json`.
///
/// Fails with `machine_exists` if `<root>/machines/<name>` already exists.
pub fn create_machine(req: &MachineCreateRequest) -> Result<MachineSpec, VmmError> {
    let machine_dir = machine_dir_for(&req.root, &req.name)?;
    let effective_data_dir = req.data_dir.clone().unwrap_or_else(|| machine_dir.clone());

    let volumes: Vec<VolumeMountSpec> = req
        .volumes
        .iter()
        .enumerate()
        .map(|(idx, v)| VolumeMountSpec {
            tag: format!("share-{idx}"),
            host_path: v.host_path.clone(),
            guest_path: v.guest_path.clone(),
            readonly: v.readonly,
        })
        .collect();

    let mut exposed_sockets = Vec::with_capacity(req.expose_sockets.len());
    for (idx, exp) in req.expose_sockets.iter().enumerate() {
        let port = EXPOSE_VSOCK_PORT_START
            .checked_add(idx as u32)
            .ok_or_else(|| {
                VmmError::invalid_input("expose_socket", "exposed socket port overflow")
            })?;
        if port > EXPOSE_VSOCK_PORT_END {
            return Err(VmmError::invalid_input(
                "expose_socket",
                format!(
                    "exposed socket count exceeds port range {EXPOSE_VSOCK_PORT_START}..={EXPOSE_VSOCK_PORT_END}"
                ),
            ));
        }
        let host_socket_path = exp
            .host_socket_path
            .clone()
            .unwrap_or_else(|| effective_data_dir.join(format!("e{port}.sock")));
        exposed_sockets.push(ExposedSocketSpec {
            guest_path: exp.guest_path.clone(),
            host_socket_path,
            vsock_port: port,
        });
    }

    let mut mounted_sockets = Vec::with_capacity(req.mount_sockets.len());
    for (idx, mnt) in req.mount_sockets.iter().enumerate() {
        let port = MOUNT_VSOCK_PORT_START
            .checked_add(idx as u32)
            .ok_or_else(|| {
                VmmError::invalid_input("mount_socket", "mounted socket port overflow")
            })?;
        if port > MOUNT_VSOCK_PORT_END {
            return Err(VmmError::invalid_input(
                "mount_socket",
                format!(
                    "mounted socket count exceeds port range {MOUNT_VSOCK_PORT_START}..={MOUNT_VSOCK_PORT_END}"
                ),
            ));
        }
        mounted_sockets.push(MountedSocketSpec {
            host_socket_path: mnt.host_socket_path.clone(),
            guest_path: mnt.guest_path.clone(),
            vsock_port: port,
        });
    }

    let allow_cidrs = if req.net_mode == NetworkMode::ApprovedHosts
        && req.allow_cidrs.is_empty()
        && !req.allow_hosts.is_empty()
    {
        resolve_approved_host_cidrs(&req.allow_hosts)?
    } else {
        req.allow_cidrs.clone()
    };

    let spec = MachineSpec {
        schema_version: 1,
        name: req.name.clone(),
        cpus: req.cpus,
        memory_mib: req.memory_mib,
        storage_disk: req.storage_disk.clone(),
        overlay_disk: req.overlay_disk.clone(),
        storage_gib: req.storage_gib,
        overlay_gib: req.overlay_gib,
        rootfs: req.rootfs.clone(),
        agent: req.agent.clone(),
        data_dir: req.data_dir.clone(),
        rosetta: req.rosetta,
        labels: req.labels.clone(),
        volumes,
        exposed_sockets,
        mounted_sockets,
        net_mode: req.net_mode,
        allow_hosts: req.allow_hosts.clone(),
        allow_cidrs,
        created_unix_ms: now_unix_ms(),
    };
    spec.validate(&machine_dir)?;

    let machines_parent = req.root.join("machines");
    fs::create_dir_all(&machines_parent).map_err(|source| VmmError::Io {
        context: "creating machines parent directory",
        source,
    })?;
    fs::set_permissions(&machines_parent, fs::Permissions::from_mode(0o700)).map_err(|source| {
        VmmError::Io {
            context: "setting machines parent directory permissions",
            source,
        }
    })?;
    let _lock = acquire_machine_lifecycle_lock(&req.root, &req.name)?;

    // Atomic creation prevents TOCTOU races between two concurrent `machine create` calls.
    match fs::create_dir(&machine_dir) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            return Err(VmmError::invalid_input(
                "machine_exists",
                format!(
                    "machine_exists: machine '{}' already exists at '{}'",
                    req.name,
                    machine_dir.display()
                ),
            ));
        }
        Err(source) => {
            return Err(VmmError::Io {
                context: "creating persistent machine directory",
                source,
            });
        }
    }

    let publish = (|| -> Result<(), VmmError> {
        fs::set_permissions(&machine_dir, fs::Permissions::from_mode(0o700)).map_err(|source| {
            VmmError::Io {
                context: "setting machine directory permissions (0700)",
                source,
            }
        })?;
        if let Some(ref custom_data_dir) = spec.data_dir {
            fs::create_dir_all(custom_data_dir).map_err(|source| VmmError::Io {
                context: "creating machine data directory",
                source,
            })?;
        }
        write_atomic_json_file(&machine_dir.join("machine.json"), &spec, 0o600)?;
        let data_dir = spec.effective_data_dir(&machine_dir);
        ensure_vm_lock_file(&data_dir)?;
        write_machine_name_marker(&data_dir, &spec.name)?;
        if data_dir.join("agent.config.json").exists() {
            write_agent_config_file(&data_dir, &spec)?;
        }
        Ok(())
    })();
    if publish.is_err() {
        let _ = fs::remove_dir_all(&machine_dir);
    }
    publish?;

    Ok(spec)
}

fn is_public_egress_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !v4.is_private()
                && !v4.is_loopback()
                && !v4.is_link_local()
                && !v4.is_multicast()
                && !v4.is_unspecified()
                && !v4.is_broadcast()
                && a != 0
                && a < 224
                && !(a == 100 && (64..=127).contains(&b))
                && !(a == 192 && (b == 0 || (b == 88 && c == 99)))
                && !(a == 198 && (18..=19).contains(&b))
                && !v4.is_documentation()
        }
        IpAddr::V6(v6) => {
            (v6.segments()[0] & 0xe000) == 0x2000
                && v6.segments()[0] != 0x2002
                && !(v6.segments()[0] == 0x2001
                    && (v6.segments()[1] <= 0x01ff || v6.segments()[1] == 0x0db8))
        }
    }
}

fn resolve_approved_host_cidrs(hosts: &[String]) -> Result<Vec<String>, VmmError> {
    let mut resolved = BTreeSet::new();
    for host in hosts {
        let lookup = host.strip_prefix("*.").unwrap_or(host);
        if let Ok(addrs) = (lookup, 443u16).to_socket_addrs() {
            for sock_addr in addrs {
                let ip = sock_addr.ip();
                if is_public_egress_ip(ip) {
                    let cidr = match ip {
                        IpAddr::V4(v4) => format!("{v4}/32"),
                        IpAddr::V6(v6) => format!("{v6}/128"),
                    };
                    resolved.insert(cidr);
                    if resolved.len() >= MAX_ALLOW_CIDRS {
                        break;
                    }
                }
            }
        }
        if resolved.len() >= MAX_ALLOW_CIDRS {
            break;
        }
    }
    if resolved.is_empty() {
        return Err(VmmError::invalid_input(
            "allow_hosts",
            format!(
                "failed to resolve any public egress IP addresses for allow_hosts {:?}",
                hosts
            ),
        ));
    }
    Ok(resolved.into_iter().collect())
}

fn write_machine_name_marker(data_dir: &Path, name: &str) -> Result<(), VmmError> {
    let body = format!("{name}\n");
    write_atomic_bytes_file_if_changed(&data_dir.join("name"), body.as_bytes(), 0o600)
}

fn load_machine_spec(machine_dir: &Path) -> Result<MachineSpec, VmmError> {
    load_start_spec(machine_dir, None)
}

fn load_start_spec(machine_dir: &Path, boot: Option<&BootAgent>) -> Result<MachineSpec, VmmError> {
    let spec_path = machine_dir.join("machine.json");
    let spec: MachineSpec = read_pinned_json_file(
        &spec_path,
        MAX_PERSISTED_JSON_BYTES,
        "reading machine.json",
        boot.map(|b| b.machine_sha256.as_str()),
    )?;
    spec.validate(machine_dir)?;
    Ok(spec)
}

fn load_machine_state_opt(machine_dir: &Path) -> Result<Option<MachineState>, VmmError> {
    let state_path = machine_dir.join("state.json");
    match fs::symlink_metadata(&state_path) {
        Ok(_) => read_bounded_json_file(
            &state_path,
            MAX_PERSISTED_JSON_BYTES,
            "reading machine state.json",
        )
        .map(Some),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(VmmError::Io {
            context: "inspecting machine state.json",
            source,
        }),
    }
}

fn clean_machine_owned_sockets(machine_dir: &Path, spec: &MachineSpec) -> Result<(), VmmError> {
    let data_dir = spec.effective_data_dir(machine_dir);
    let _ = remove_owned_stale_socket(&data_dir, &data_dir.join("agent.sock"))?;
    let _ = remove_owned_stale_socket(&data_dir, &data_dir.join("control.sock"))?;
    let _ = remove_owned_stale_socket(machine_dir, &machine_dir.join("control.sock"))?;
    for exp in &spec.exposed_sockets {
        let _ = remove_owned_stale_socket(&data_dir, &exp.host_socket_path)?;
        let _ = remove_owned_stale_socket(machine_dir, &exp.host_socket_path)?;
    }
    Ok(())
}

/// Build the `agent.config.json` payload expected by `runtime-core`'s `audit_with`.
pub fn build_agent_config_file(spec: &MachineSpec) -> AgentConfigFile {
    let mounts = spec
        .volumes
        .iter()
        .map(|vol| AgentConfigMount {
            source: vol.host_path.clone(),
            target: vol.guest_path.clone(),
            read_only: vol.readonly,
            staged: false,
        })
        .collect();
    let network = spec.net_mode != NetworkMode::Isolated;
    let network_backend = network.then(|| "virtio-net".to_owned());
    let allowed_cidrs = match spec.net_mode {
        NetworkMode::Isolated | NetworkMode::Internet => None,
        NetworkMode::HostGateway | NetworkMode::ApprovedHosts => Some(spec.allow_cidrs.clone()),
    };
    AgentConfigFile {
        version: 1,
        mounts,
        ports: Vec::new(),
        resources: AgentConfigResources {
            cpus: spec.cpus,
            memory_mib: spec.memory_mib,
            gpu: false,
            cuda: false,
            rosetta: spec.rosetta,
            storage_gib: spec.storage_gib,
            overlay_gib: spec.overlay_gib,
            network,
            network_backend,
            allowed_cidrs,
            network_name: None,
            dns: None,
        },
        forkable: false,
    }
}

/// Atomically write `<data_dir>/agent.config.json` with mode `0o600`.
pub fn write_agent_config_file(data_dir: &Path, spec: &MachineSpec) -> Result<(), VmmError> {
    let config = build_agent_config_file(spec);
    write_atomic_json_file_if_changed(&data_dir.join("agent.config.json"), &config, 0o600)
}

/// Atomically create empty `0o600` formatted-disk markers (`storage.formatted` / `overlay.formatted`)
/// once `/storage` and/or `/overlay` have been formatted/mounted inside the guest.
pub fn write_disk_formatted_markers(
    data_dir: &Path,
    bootstrap: &MachineBootstrapReport,
) -> Result<(), VmmError> {
    if bootstrap.storage_mounted {
        write_atomic_bytes_file_if_changed(&data_dir.join("storage.formatted"), b"", 0o600)?;
    }
    if bootstrap.overlay_mounted {
        write_atomic_bytes_file_if_changed(&data_dir.join("overlay.formatted"), b"", 0o600)?;
    }
    Ok(())
}

fn write_agent_runtime_markers(
    data_dir: &Path,
    worker_pid: u32,
    worker_start_token: u64,
) -> Result<(), VmmError> {
    let pid_text = format!("{worker_pid}\n{worker_start_token}\n");
    write_atomic_bytes_file_if_changed(&data_dir.join("agent.pid"), pid_text.as_bytes(), 0o600)?;
    write_atomic_bytes_file_if_changed(&data_dir.join("agent.protocol"), b"v2\n", 0o600)?;
    Ok(())
}

fn remove_agent_runtime_markers(data_dir: &Path) {
    let _ = fs::remove_file(data_dir.join("agent.pid"));
    let _ = fs::remove_file(data_dir.join("agent.protocol"));
}

fn copy_dir_tree_preserving_links(src: &Path, dst: &Path) -> Result<(), VmmError> {
    fs::create_dir_all(dst).map_err(|source| VmmError::Io {
        context: "creating cloned rootfs directory",
        source,
    })?;
    if let Ok(meta) = fs::symlink_metadata(src) {
        let _ = fs::set_permissions(dst, meta.permissions());
    }
    let entries = fs::read_dir(src).map_err(|source| VmmError::Io {
        context: "reading source rootfs directory",
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| VmmError::Io {
            context: "reading source rootfs entry",
            source,
        })?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let file_type = entry.file_type().map_err(|source| VmmError::Io {
            context: "inspecting source rootfs entry type",
            source,
        })?;
        if file_type.is_symlink() {
            let link_target = fs::read_link(&src_path).map_err(|source| VmmError::Io {
                context: "reading source rootfs symlink",
                source,
            })?;
            std::os::unix::fs::symlink(&link_target, &dst_path).map_err(|source| VmmError::Io {
                context: "creating cloned rootfs symlink",
                source,
            })?;
        } else if file_type.is_dir() {
            copy_dir_tree_preserving_links(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|source| VmmError::Io {
                context: "copying source rootfs file",
                source,
            })?;
            if let Ok(meta) = fs::symlink_metadata(&src_path) {
                let _ = fs::set_permissions(&dst_path, meta.permissions());
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn try_clonefile_dir(src: &Path, dst: &Path) -> bool {
    /// `CLONE_NOFOLLOW` from `<sys/clonefile.h>` — preserves internal symlinks and
    /// refuses to dereference `src` itself if it is a symlink.
    const CLONE_NOFOLLOW: u32 = 0x0001;
    let Ok(src_c) = std::ffi::CString::new(src.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    let Ok(dst_c) = std::ffi::CString::new(dst.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    // SAFETY: `src_c` and `dst_c` are valid NUL-terminated C strings for the duration
    // of the syscall, and `clonefile` retains neither pointer.
    unsafe { libc::clonefile(src_c.as_ptr(), dst_c.as_ptr(), CLONE_NOFOLLOW) == 0 }
}

fn clone_rootfs_tree(src: &Path, dst: &Path) -> Result<(), VmmError> {
    #[cfg(target_os = "macos")]
    {
        // Fast path: APFS directory `clonefile(2)` clones the full rootfs tree in one
        // CoW syscall (~15-20 ms vs ~750 ms for `/bin/cp -cRPp`) with zero duplicate blocks.
        if try_clonefile_dir(src, dst) {
            return Ok(());
        }
        let _ = fs::remove_dir_all(dst);
        if let Ok(status) = Command::new("/bin/cp")
            .args(["-cRPp"])
            .arg(src)
            .arg(dst)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            && status.success()
        {
            return Ok(());
        }
        let _ = fs::remove_dir_all(dst);
    }
    copy_dir_tree_preserving_links(src, dst)
}

fn sweep_retired_rootfs(machine_dir: &Path, retiring: &Path, source: &Path) {
    let (Ok(entries), Ok(source)) = (fs::read_dir(machine_dir), source.canonicalize()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((pid, seq)) = name
            .to_str()
            .and_then(|name| name.strip_prefix(".rootfs.old."))
            .and_then(|suffix| suffix.split_once('.'))
        else {
            continue;
        };
        if !pid
            .parse::<std::num::NonZeroU32>()
            .is_ok_and(|id| id.to_string() == pid)
            || !seq
                .parse::<std::num::NonZeroU64>()
                .is_ok_and(|id| id.to_string() == seq)
            || !entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }
        let path = entry.path();
        if path != retiring
            && path
                .canonicalize()
                .is_ok_and(|old| !source.starts_with(old))
        {
            let _ = fs::remove_dir_all(path);
        }
    }
}

/// Prepare a private per-machine rootfs at `<machine_dir>/rootfs` without mutating
/// `spec.rootfs`, returning the staged rootfs path and an optional retired previous
/// rootfs directory that the caller can unlink in parallel while the VM boots.
fn prepare_machine_rootfs_with_deferred_cleanup(
    machine_dir: &Path,
    spec: &MachineSpec,
    owner_token: Option<&str>,
    boot: Option<&BootAgent>,
) -> Result<(PathBuf, Option<PathBuf>), VmmError> {
    let staged = machine_dir.join("rootfs");
    let agent = boot.map(|b| &b.path).or(spec.agent.as_ref());
    let digest = boot.map(|b| b.sha256.as_str());
    match (&spec.rootfs, agent) {
        (Some(source_rootfs), agent_opt) => {
            let seq = ATOMIC_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let staging = machine_dir.join(format!(".rootfs.tmp.{}.{seq}", std::process::id()));
            let retiring = machine_dir.join(format!(".rootfs.old.{}.{seq}", std::process::id()));
            let _ = fs::remove_dir_all(&staging);
            let _ = fs::remove_dir_all(&retiring);
            let mut retired = false;
            let clone_res = (|| -> Result<(), VmmError> {
                clone_rootfs_tree(source_rootfs, &staging)?;
                if let Some(agent) = agent_opt {
                    let _ = stage_verified_rootfs(agent, &staging, owner_token, digest)?;
                }
                if staged.exists() {
                    fs::rename(&staged, &retiring).map_err(|source| VmmError::Io {
                        context: "retiring previous machine rootfs",
                        source,
                    })?;
                    retired = true;
                }
                if let Err(source) = fs::rename(&staging, &staged) {
                    if retired && retiring.exists() {
                        let _ = fs::rename(&retiring, &staged);
                        retired = false;
                    }
                    return Err(VmmError::Io {
                        context: "installing cloned machine rootfs",
                        source,
                    });
                }
                Ok(())
            })();
            if clone_res.is_err() {
                let _ = fs::remove_dir_all(&staging);
                // A failed rollback can leave the previous tree at retiring.
            }
            clone_res?;
            sweep_retired_rootfs(machine_dir, &retiring, source_rootfs);
            Ok((staged, retired.then_some(retiring)))
        }
        (None, Some(agent)) => {
            let _ = stage_verified_rootfs(agent, &staged, owner_token, digest)?;
            Ok((staged, None))
        }
        (None, None) => Err(VmmError::invalid_input(
            "rootfs",
            "machine has neither --rootfs nor --agent configured",
        )),
    }
}

/// Prepare a private per-machine rootfs at `<machine_dir>/rootfs` without mutating
/// `spec.rootfs`. When `spec.rootfs` is provided, a fresh CoW clone is staged from
/// `spec.rootfs` on every boot so stale VirtioFS rootfs mutations from a prior boot
/// never break subsequent boots (persistent state lives on `/storage`), and
/// the selected agent is atomically installed at `<machine_dir>/rootfs/init`.
#[cfg(test)]
fn prepare_machine_rootfs(
    machine_dir: &Path,
    spec: &MachineSpec,
    owner_token: Option<&str>,
) -> Result<PathBuf, VmmError> {
    let (staged, retiring) =
        prepare_machine_rootfs_with_deferred_cleanup(machine_dir, spec, owner_token, None)?;
    if let Some(old) = retiring {
        let _ = fs::remove_dir_all(old);
    }
    Ok(staged)
}

/// Start a persistent machine in a detached background worker process and run guest bootstrap.
pub fn start_machine(options: &MachineStartOptions) -> Result<MachineStartReport, VmmError> {
    let machine_dir = machine_dir_for(&options.root, &options.name)?;
    if !machine_dir.join("machine.json").is_file() {
        return Err(VmmError::invalid_input(
            "name",
            format!("machine '{}' does not exist", options.name),
        ));
    }
    let _lock = acquire_machine_lifecycle_lock(&options.root, &options.name)?;
    if !machine_dir.join("machine.json").is_file() {
        return Err(VmmError::invalid_input(
            "name",
            format!("machine '{}' does not exist", options.name),
        ));
    }
    let mut spec = load_start_spec(&machine_dir, options.boot_agent.as_ref())?;
    let mut stale = false;
    if let Some(existing) = load_machine_state_opt(&machine_dir)? {
        if is_worker_live(
            existing.pid,
            existing.worker_start_token,
            &existing.agent_sock,
        ) {
            if existing.is_provisional() {
                // We hold the exclusive machine lifecycle lock, so no legitimate `start`
                // can still be in flight. Any live provisional worker was abandoned by an
                // abrupt crash (e.g. SIGKILL) before readiness/bootstrap completed; recover
                // it cleanly before launching a replacement.
                let recovery_timeout = options.timeout.min(Duration::from_secs(2));
                let _ = stop_machine_locked(&machine_dir, &spec, recovery_timeout)?;
            } else {
                return Err(VmmError::invalid_input(
                    "machine_running",
                    format!(
                        "machine '{}' is already running (pid={})",
                        spec.name, existing.pid
                    ),
                ));
            }
        } else {
            stale = true;
        }
    }

    // Keep a missing or stale state record from authorizing replacement of
    // a live worker's rootfs. Hand its lock back before the new worker starts.
    let data_dir = options
        .data_dir
        .clone()
        .unwrap_or_else(|| spec.effective_data_dir(&machine_dir));
    validate_absolute_host_path("data_dir", &data_dir)?;
    fs::create_dir_all(&data_dir).map_err(|source| VmmError::Io {
        context: "ensuring machine data directory exists",
        source,
    })?;
    // A worker that the record lost can still run from the previous directory. Its
    // lock is the only trace of it, so do not move the machine away from that lock.
    // A runtime-managed start only gives one real directory a new alias, and the lock
    // taken below covers that directory. Something else can have taken the old alias
    // since, so its path must not be followed.
    let previous = spec.effective_data_dir(&machine_dir);
    let previous_lock = if options.boot_agent.is_some() || same_directory(&previous, &data_dir) {
        None
    } else {
        lock_idle_machine(&spec.name, &previous)?
    };
    let staging_lock = DirectoryLock::try_acquire(&data_dir, "vm.lock")?;
    if stale {
        let _ = fs::remove_file(machine_dir.join("state.json"));
        remove_agent_runtime_markers(&data_dir);
    }
    if let Some(new_data_dir) = &options.data_dir {
        let old_data_dir = spec.effective_data_dir(&machine_dir);
        if *new_data_dir != old_data_dir {
            spec.data_dir = Some(new_data_dir.clone());
            for exp in &mut spec.exposed_sockets {
                if exp.host_socket_path.parent() == Some(old_data_dir.as_path())
                    && let Some(file_name) = exp.host_socket_path.file_name()
                {
                    exp.host_socket_path = new_data_dir.join(file_name);
                }
            }
            spec.validate(&machine_dir)?;
            write_atomic_json_file(&machine_dir.join("machine.json"), &spec, 0o600)?;
        }
    }
    // Only clean stale sockets inside this machine's owned directories after confirming worker is dead.
    clean_machine_owned_sockets(&machine_dir, &spec)?;

    let owner_token = spec.labels.get(OWNER_TOKEN_LABEL).map(String::as_str);
    let (effective_rootfs, retiring_rootfs) = prepare_machine_rootfs_with_deferred_cleanup(
        &machine_dir,
        &spec,
        owner_token,
        options.boot_agent.as_ref(),
    )?;
    drop(staging_lock);
    drop(previous_lock);
    let retiring_cleanup_handle = retiring_rootfs.map(|old_dir| {
        thread::spawn(move || {
            let _ = fs::remove_dir_all(old_dir);
        })
    });
    let owner_token_staged = effective_rootfs.join(INITRAMFS_OWNER_TOKEN_ENTRY).is_file();

    let vm_cfg = build_vm_config(&spec, &machine_dir, &effective_rootfs)?;
    let vm_config_path = machine_dir.join("vm-config.json");
    write_atomic_json_file_if_changed(&vm_config_path, &vm_cfg, 0o600)?;
    ensure_vm_lock_file(&data_dir)?;
    write_machine_name_marker(&data_dir, &spec.name)?;
    write_agent_config_file(&data_dir, &spec)?;

    let exe = env::current_exe().map_err(|source| VmmError::Io {
        context: "resolving current hack-vmm executable",
        source,
    })?;
    let mut cmd = Command::new(exe);
    cmd.arg("--internal-vmm-machine-worker")
        .arg("--machine-dir")
        .arg(&machine_dir)
        .arg("--libkrun")
        .arg(&options.libkrun_path);

    let env_key = library_path_env_var();
    let existing_env = env::var_os(env_key);
    if let Some(lib_path_val) =
        build_library_search_path(&options.libkrun_path, existing_env.as_ref())
    {
        cmd.env(env_key, lib_path_val);
    }

    let _interrupt_guard = StartupInterruptGuard::install();
    if startup_interrupted() {
        return Err(VmmError::supervisor(
            "machine_start",
            "interrupted before spawning machine worker",
        ));
    }

    let console_log = machine_dir.join("console.log");
    let mut guard = spawn_detached_worker(&mut cmd, &console_log)?;
    let worker_pid = guard.pid();
    let worker_start_token = guard.start_token();
    let agent_sock = data_dir.join("agent.sock");
    let control_sock = data_dir.join("control.sock");

    let startup_result = (|| -> Result<MachineStartReport, VmmError> {
        // Persist recoverable worker ownership immediately after spawning so even an
        // untrappable crash (e.g. SIGKILL) while waiting for readiness leaves `state.json`
        // and `agent.pid` populated for subsequent `start`/`status`/`stop`/`delete` calls.
        let provisional_state = MachineState {
            pid: worker_pid,
            worker_start_token,
            boot_uuid: String::new(),
            incarnation_uuid: String::new(),
            started_unix_ms: now_unix_ms(),
            agent_sock: agent_sock.clone(),
            control_sock: control_sock.clone(),
            libkrun_path: options.libkrun_path.clone(),
            provisional: true,
        };
        write_agent_runtime_markers(&data_dir, worker_pid, worker_start_token)?;
        write_atomic_json_file(&machine_dir.join("state.json"), &provisional_state, 0o600)?;

        let (facts, bootstrap) = with_ready_agent_session(
            &agent_sock,
            &mut guard,
            options.timeout,
            "machine_start",
            |session, _facts| bootstrap_machine_session(session, &spec, owner_token_staged),
        )?;

        if startup_interrupted() {
            return Err(VmmError::supervisor(
                "machine_start",
                "interrupted while completing machine startup",
            ));
        }

        let started_unix_ms = now_unix_ms();
        let state = MachineState {
            pid: worker_pid,
            worker_start_token,
            boot_uuid: facts.boot.clone(),
            incarnation_uuid: facts.incarnation.clone(),
            started_unix_ms,
            agent_sock: agent_sock.clone(),
            control_sock: control_sock.clone(),
            libkrun_path: options.libkrun_path.clone(),
            provisional: false,
        };
        // `name` and `agent.config.json` were already written atomically before
        // spawning the worker while holding `.machine.lock` (and `spec` is immutable).
        write_disk_formatted_markers(&data_dir, &bootstrap)?;
        write_agent_runtime_markers(&data_dir, worker_pid, worker_start_token)?;
        write_atomic_json_file(&machine_dir.join("state.json"), &state, 0o600)?;

        Ok(MachineStartReport {
            name: spec.name.clone(),
            pid: worker_pid,
            boot_uuid: facts.boot,
            incarnation_uuid: facts.incarnation,
            started_unix_ms,
            agent_sock,
            control_sock,
            libkrun_path: options.libkrun_path.clone(),
            bootstrap,
        })
    })();

    if let Some(handle) = retiring_cleanup_handle {
        let _ = handle.join();
    }

    match startup_result {
        Ok(report) => {
            guard.disarm();
            Ok(report)
        }
        Err(err) => {
            drop(guard);
            let _ = fs::remove_file(machine_dir.join("state.json"));
            remove_agent_runtime_markers(&data_dir);
            let _ = clean_machine_owned_sockets(&machine_dir, &spec);
            Err(err)
        }
    }
}

/// Seed `name` and `agent.config.json` in `data_dir` only if they are missing.
///
/// Normal `start_machine` launches write both files atomically before spawning
/// the worker; skipping redundant rewrites here avoids a concurrent atomic
/// rename race and extra disk fsyncs on every cold boot while preserving
/// standalone `--internal-vmm-machine-worker` launches.
fn ensure_worker_metadata_markers(data_dir: &Path, spec: &MachineSpec) -> Result<(), VmmError> {
    if !data_dir.join("name").is_file() {
        write_machine_name_marker(data_dir, &spec.name)?;
    }
    if !data_dir.join("agent.config.json").is_file() {
        write_agent_config_file(data_dir, spec)?;
    }
    Ok(())
}

/// Environment variable controlling guest memory reclamation (parity with `runtime-core`).
pub(crate) const BALLOON_RECLAIM_ENV: &str = "SMOLVM_BALLOON_RECLAIM";
/// Environment variable setting the idle reclaim minutes threshold (`0` disables).
const IDLE_RECLAIM_ENV: &str = "SMOLVM_IDLE_RECLAIM";
/// Optional explicit quiet-window override in seconds for idle memory reclaim (`0` disables).
const IDLE_RECLAIM_SECS_ENV: &str = "HACK_VMM_IDLE_RECLAIM_SECS";

/// Default polling interval for the worker-side idle memory reclaim monitor.
const IDLE_RECLAIM_POLL_INTERVAL: Duration = Duration::from_secs(10);
/// Maximum fraction of one CPU core (basis points, 5.00%) considered quiet.
const IDLE_RECLAIM_QUIET_CPU_BPS: u64 = 500;
/// Minimum fraction of one CPU core (basis points, 10.00%) required to re-arm after a trim.
const IDLE_RECLAIM_REARM_CPU_BPS: u64 = 1_000;
/// Minimum guest `Cached + SReclaimable` KiB (64 MiB) before issuing `MemoryReclaim`.
const IDLE_RECLAIM_MIN_CACHE_KIB: u64 = 64 * 1024;
/// Bounded timeout for one `CAP_MEMORY` RPC from the idle monitor.
const IDLE_RECLAIM_RPC_TIMEOUT: Duration = Duration::from_secs(2);

/// Whether a [`BALLOON_RECLAIM_ENV`] value turns guest memory reclamation off.
pub(crate) fn balloon_reclaim_off(raw: &str) -> bool {
    ["0", "false", "off", "no"]
        .iter()
        .any(|off| raw.trim().eq_ignore_ascii_case(off))
}

/// Parsed worker-side idle memory reclamation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IdleReclaimPolicy {
    quiet_duration: Duration,
    poll_interval: Duration,
}

impl IdleReclaimPolicy {
    fn from_env() -> Option<Self> {
        let balloon = env::var(BALLOON_RECLAIM_ENV).ok();
        let idle_minutes = env::var(IDLE_RECLAIM_ENV).ok();
        let override_secs = env::var(IDLE_RECLAIM_SECS_ENV).ok();
        Self::from_values(
            balloon.as_deref(),
            idle_minutes.as_deref(),
            override_secs.as_deref(),
        )
    }

    fn from_values(
        balloon_reclaim: Option<&str>,
        idle_minutes: Option<&str>,
        override_secs: Option<&str>,
    ) -> Option<Self> {
        if balloon_reclaim.is_some_and(balloon_reclaim_off) {
            return None;
        }
        let quiet_secs = if let Some(raw) = override_secs {
            let secs = raw.trim().parse::<u64>().ok()?;
            if secs == 0 {
                return None;
            }
            secs
        } else {
            let minutes = idle_minutes?.trim().parse::<u64>().ok()?;
            if minutes == 0 {
                return None;
            }
            minutes.checked_mul(60)?
        };
        let quiet_duration = Duration::from_secs(quiet_secs);
        let poll_interval = IDLE_RECLAIM_POLL_INTERVAL.min(quiet_duration);
        Some(Self {
            quiet_duration,
            poll_interval,
        })
    }
}

/// Pure deterministic state machine tracking quiet CPU windows and re-arming for
/// worker-side idle guest memory reclamation.
#[derive(Debug, Clone)]
struct IdleReclaimTracker {
    quiet_duration: Duration,
    quiet_elapsed: Duration,
    trimmed: bool,
}

impl IdleReclaimTracker {
    const fn new(quiet_duration: Duration) -> Self {
        Self {
            quiet_duration,
            quiet_elapsed: Duration::ZERO,
            trimmed: false,
        }
    }

    /// Observe one measurement window `(wall_elapsed, cpu_delta)` and return `true` when
    /// the worker has remained quiet long enough to inspect and trim guest caches.
    fn observe_window(&mut self, wall_elapsed: Duration, cpu_delta: Duration) -> bool {
        if wall_elapsed.is_zero() {
            return false;
        }
        let wall_us = wall_elapsed.as_micros().max(1);
        let cpu_us = cpu_delta.as_micros();
        let cpu_bps = cpu_us.saturating_mul(10_000) / wall_us;

        if self.trimmed {
            if cpu_bps >= u128::from(IDLE_RECLAIM_REARM_CPU_BPS) {
                self.trimmed = false;
                self.quiet_elapsed = Duration::ZERO;
            }
            return false;
        }

        if cpu_bps < u128::from(IDLE_RECLAIM_QUIET_CPU_BPS) {
            self.quiet_elapsed = self.quiet_elapsed.saturating_add(wall_elapsed);
            self.quiet_elapsed >= self.quiet_duration
        } else {
            self.quiet_elapsed = Duration::ZERO;
            false
        }
    }

    fn mark_trimmed(&mut self) {
        self.trimmed = true;
        self.quiet_elapsed = Duration::ZERO;
    }

    const fn should_reclaim_stats(
        cached_kib: u64,
        reclaimable_kib: u64,
        psi_some_avg10_x100: u32,
        psi_full_avg10_x100: u32,
    ) -> bool {
        psi_some_avg10_x100 == 0
            && psi_full_avg10_x100 == 0
            && cached_kib.saturating_add(reclaimable_kib) >= IDLE_RECLAIM_MIN_CACHE_KIB
    }
}

/// Sample cumulative user + system CPU time consumed by this VMM worker process.
fn sample_self_cpu_time() -> Option<Duration> {
    // SAFETY: `libc::rusage` is a plain C struct; zero-initialization and passing a
    // valid mutable pointer to `getrusage(RUSAGE_SELF, ...)` are safe.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) };
    if rc != 0 {
        return None;
    }
    let user_us = (usage.ru_utime.tv_sec as i128)
        .saturating_mul(1_000_000)
        .saturating_add(i128::from(usage.ru_utime.tv_usec));
    let sys_us = (usage.ru_stime.tv_sec as i128)
        .saturating_mul(1_000_000)
        .saturating_add(i128::from(usage.ru_stime.tv_usec));
    let total_us = user_us.saturating_add(sys_us).max(0);
    u64::try_from(total_us).ok().map(Duration::from_micros)
}

/// Inspect guest memory telemetry over `agent_sock` (`CAP_MEMORY`) and drop clean page
/// cache + reclaimable slab with compaction when reclaimable memory meets the threshold
/// and guest memory PSI is zero.
///
/// Returns `Ok(true)` if reclaim was executed, `Ok(false)` if guest caches were already
/// below threshold, guest memory pressure is non-zero, or `CAP_MEMORY` is unavailable,
/// and `Err(())` on transient socket/RPC errors so the caller can retry on the next quiet window.
fn try_reclaim_idle_guest_memory(agent_sock: &Path, timeout: Duration) -> Result<bool, ()> {
    let stream = connect_ready_agent(agent_sock, timeout).map_err(|_| ())?;
    let mut session = Session::negotiate(&stream, timeout).map_err(|_| ())?;
    if !session.has_capability(CAP_MEMORY) {
        return Ok(false);
    }
    let stats = session.memory_stats().map_err(|_| ())?;
    if !IdleReclaimTracker::should_reclaim_stats(
        stats.cached_kib,
        stats.reclaimable_kib,
        stats.psi_some_avg10_x100,
        stats.psi_full_avg10_x100,
    ) {
        return Ok(false);
    }
    let _ = session.memory_reclaim(true, 3, true).map_err(|_| ())?;
    Ok(true)
}

/// RAII handle for the worker-side idle memory reclaim monitor thread.
struct IdleReclaimGuard {
    shutdown: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for IdleReclaimGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shutdown;
        if let Ok(mut stop) = lock.lock() {
            *stop = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn spawn_idle_reclaim_monitor(
    spec: &MachineSpec,
    agent_sock: PathBuf,
    policy: Option<IdleReclaimPolicy>,
) -> Option<IdleReclaimGuard> {
    if spec.labels.contains_key(OWNER_TOKEN_LABEL) {
        return None;
    }
    let policy = policy?;
    let shutdown = Arc::new((Mutex::new(false), Condvar::new()));
    let shutdown_worker = Arc::clone(&shutdown);
    let thread = thread::Builder::new()
        .name("hack-vmm-idle-reclaim".to_owned())
        .spawn(move || {
            let (lock, cvar) = &*shutdown_worker;
            let mut tracker = IdleReclaimTracker::new(policy.quiet_duration);
            let mut prev_wall = Instant::now();
            let mut prev_cpu = sample_self_cpu_time().unwrap_or(Duration::ZERO);
            loop {
                {
                    let Ok(guard) = lock.lock() else {
                        break;
                    };
                    if *guard {
                        break;
                    }
                    let Ok((guard, _)) = cvar.wait_timeout(guard, policy.poll_interval) else {
                        break;
                    };
                    if *guard {
                        break;
                    }
                }
                let now_wall = Instant::now();
                let Some(now_cpu) = sample_self_cpu_time() else {
                    prev_wall = now_wall;
                    continue;
                };
                let wall_delta = now_wall.saturating_duration_since(prev_wall);
                let cpu_delta = now_cpu.saturating_sub(prev_cpu);
                prev_wall = now_wall;
                prev_cpu = now_cpu;
                if tracker.observe_window(wall_delta, cpu_delta)
                    && try_reclaim_idle_guest_memory(&agent_sock, IDLE_RECLAIM_RPC_TIMEOUT).is_ok()
                {
                    tracker.mark_trimmed();
                }
            }
        })
        .ok()?;
    Some(IdleReclaimGuard {
        shutdown,
        thread: Some(thread),
    })
}

/// Entrypoint for `--internal-vmm-machine-worker --machine-dir <dir> --libkrun <path>`.
pub fn run_machine_worker(machine_dir: &Path, libkrun_path: &Path) -> Result<(), VmmError> {
    let _ = validate_absolute_host_path("machine_dir", machine_dir)?;
    let spec = load_machine_spec(machine_dir)?;
    let data_dir = spec.effective_data_dir(machine_dir);
    fs::create_dir_all(&data_dir).map_err(|source| VmmError::Io {
        context: "ensuring machine data directory exists in worker",
        source,
    })?;
    let _vm_lock = DirectoryLock::try_acquire(&data_dir, "vm.lock")?;
    ensure_worker_metadata_markers(&data_dir, &spec)?;
    let watched_shares: Vec<crate::fs_watch::WatchedShare> = spec
        .volumes
        .iter()
        .filter(|vol| !vol.readonly)
        .map(|vol| crate::fs_watch::WatchedShare {
            tag: vol.tag.clone(),
            host_root: vol.host_path.clone(),
            rules_root: None,
        })
        .collect();
    let agent_sock = data_dir.join("agent.sock");
    let _fs_watcher = crate::fs_watch::spawn_share_watcher(watched_shares, agent_sock.clone());
    let _idle_reclaim =
        spawn_idle_reclaim_monitor(&spec, agent_sock, IdleReclaimPolicy::from_env());
    let vm_config_path = machine_dir.join("vm-config.json");
    run_vmm_worker(&vm_config_path, libkrun_path, None)
}

/// Stop a running persistent machine cleanly (idempotent if already stopped).
pub fn stop_machine(options: &MachineStopOptions) -> Result<MachineStopReport, VmmError> {
    let machine_dir = machine_dir_for(&options.root, &options.name)?;
    if !machine_dir.join("machine.json").is_file() {
        return Err(VmmError::invalid_input(
            "name",
            format!("machine '{}' does not exist", options.name),
        ));
    }
    let _lock = acquire_machine_lifecycle_lock(&options.root, &options.name)?;
    if !machine_dir.join("machine.json").is_file() {
        return Err(VmmError::invalid_input(
            "name",
            format!("machine '{}' does not exist", options.name),
        ));
    }
    let spec = load_machine_spec(&machine_dir)?;
    stop_machine_locked(&machine_dir, &spec, options.timeout)
}

/// Whether the recorded worker runs. One that cannot be identified is neither
/// running nor gone, so it authorizes no removal. A record without a start time
/// is still judged by its socket.
fn recorded_worker_live(
    name: &str,
    state: &MachineState,
    inspect: impl Fn(u32, u64) -> VerifiedProcessState,
) -> Result<bool, VmmError> {
    if state.worker_start_token == 0 {
        return Ok(is_worker_live(state.pid, 0, &state.agent_sock));
    }
    match readable_state(Duration::from_secs(1), || {
        inspect(state.pid, state.worker_start_token)
    }) {
        VerifiedProcessState::Alive => Ok(true),
        VerifiedProcessState::ExitedOrReplaced => Ok(false),
        VerifiedProcessState::Unknown => Err(VmmError::supervisor(
            "machine_worker",
            format!(
                "machine '{name}' worker (pid={}) could not be identified; nothing was stopped or removed. Retry in a moment{}",
                state.pid,
                if cfg!(target_os = "macos") {
                    ", or run machine stop first"
                } else {
                    ""
                }
            ),
        )),
    }
}

/// Keep every worker out of a machine whose record or files are about to go. A
/// worker holds `vm.lock` for its whole life and the socket lock while it serves,
/// whatever the record says about it. An ending process can release its locks just
/// after its PID, so wait a bounded time. A missing lock file has no holder. A missing
/// directory shows none either: host cleanup or a reboot can remove the alias to an
/// external one after a clean stop, and that cannot be told from a lost alias.
fn lock_idle_machine(name: &str, data_dir: &Path) -> Result<Option<DirectoryLock>, VmmError> {
    match fs::metadata(data_dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Ok(None),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(source) => {
            return Err(VmmError::Io {
                context: "inspecting the machine data directory",
                source,
            });
        }
    }
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        let held = if probe_socket_lock_held(&data_dir.join("agent.sock"))? {
            ".agent.sock.lock"
        } else {
            match fs::symlink_metadata(data_dir.join("vm.lock")) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(source) => {
                    return Err(VmmError::Io {
                        context: "inspecting the machine lock",
                        source,
                    });
                }
                Ok(_) => {}
            }
            match DirectoryLock::try_acquire(data_dir, "vm.lock") {
                Ok(lock) => return Ok(Some(lock)),
                Err(VmmError::Io { source, .. }) if source.kind() == io::ErrorKind::WouldBlock => {
                    "vm.lock"
                }
                Err(error) => return Err(error),
            }
        };
        if Instant::now() >= deadline {
            return Err(VmmError::supervisor(
                "machine_worker",
                format!(
                    "machine '{name}' still has a live process that holds '{}'; its record and files were kept. End that process first",
                    data_dir.join(held).display()
                ),
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Whether both paths reach one directory, for example through an alias. One
/// process cannot take the same lock through both.
fn same_directory(first: &Path, second: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    matches!(
        (fs::metadata(first), fs::metadata(second)),
        (Ok(first), Ok(second)) if first.dev() == second.dev() && first.ino() == second.ino()
    )
}

fn stop_machine_locked(
    machine_dir: &Path,
    spec: &MachineSpec,
    timeout: Duration,
) -> Result<MachineStopReport, VmmError> {
    let hides_users = cfg!(target_os = "macos");
    stop_machine_with(
        machine_dir,
        spec,
        timeout,
        hides_users,
        inspect_verified_process_state,
    )
}

/// Whether the guest that answered may be asked to shut down. A verified worker does
/// not show which guest its socket path reaches now. A guest that contradicts the
/// recorded identity belongs to someone else. A record that never learned its guest
/// keeps the socket as its only evidence.
fn may_shut_down(state: &MachineState, boot: &str, incarnation: &str) -> bool {
    state.boot_uuid.is_empty() || (state.boot_uuid == boot && state.incarnation_uuid == incarnation)
}

/// macOS hides other users' processes, and one of them can have the worker's PID
/// after a reboot. A host that hides them (`hides_users`) can still stop such a
/// machine, but only while no process holds its locks.
fn stop_machine_with(
    machine_dir: &Path,
    spec: &MachineSpec,
    timeout: Duration,
    hides_users: bool,
    inspect: impl Fn(u32, u64) -> VerifiedProcessState,
) -> Result<MachineStopReport, VmmError> {
    let data_dir = spec.effective_data_dir(machine_dir);
    let Some(state) = load_machine_state_opt(machine_dir)? else {
        let _idle = lock_idle_machine(&spec.name, &data_dir)?;
        remove_agent_runtime_markers(&data_dir);
        clean_machine_owned_sockets(machine_dir, spec)?;
        return Ok(MachineStopReport {
            name: spec.name.clone(),
            stopped: true,
            was_running: false,
            graceful: true,
            pid: None,
        });
    };

    let mut hidden = false;
    let was_running = match recorded_worker_live(&spec.name, &state, &inspect) {
        Err(_) if hides_users => {
            hidden = true;
            false
        }
        live => live?,
    };
    let graceful = if was_running {
        let rpc_timeout = timeout.min(Duration::from_secs(2));
        // The guest stops jobs and containers and syncs its disks before it replies,
        // so a late or failed reply still means the guest may be shutting down:
        // keep the full grace whenever the request was sent, and skip it only when
        // no power-capable agent session existed.
        let shutdown_requested = if let Ok(stream) =
            connect_ready_agent(&state.agent_sock, rpc_timeout)
            && let Ok(mut session) = Session::negotiate(&stream, rpc_timeout)
            && session.has_capability(CAP_POWER)
            && may_shut_down(&state, &session.boot, &session.incarnation)
        {
            let _ = session.shutdown(true);
            true
        } else {
            false
        };
        if state.worker_start_token != 0 {
            let grace = if shutdown_requested {
                timeout
            } else {
                Duration::ZERO
            };
            wait_or_terminate_verified_process(state.pid, state.worker_start_token, grace)
        } else {
            // Never signal an unverified PID when `worker_start_token == 0`.
            // Wait for graceful shutdown to release the owned socket lock instead.
            let wait_budget = if shutdown_requested {
                timeout
            } else {
                timeout.min(Duration::from_millis(250))
            };
            if !wait_for_unverified_worker_exit(state.pid, &state.agent_sock, wait_budget) {
                return Err(VmmError::supervisor(
                    "machine_stop",
                    format!(
                        "machine '{}' worker (pid={}) is still holding '{}' without a verified start token; refusing unverified kill",
                        spec.name,
                        state.pid,
                        state.agent_sock.display()
                    ),
                ));
            }
            true
        }
    } else {
        true
    };

    // A signal can be refused, for example without pidfd access on Linux, and a
    // worker can outlast SIGKILL in the kernel. Keep the record until the worker is
    // known to be gone.
    if state.worker_start_token != 0
        && !hidden
        && wait_after_signal(Duration::from_secs(1), || {
            inspect(state.pid, state.worker_start_token)
        }) != VerifiedProcessState::ExitedOrReplaced
    {
        return Err(VmmError::supervisor(
            "machine_stop",
            format!(
                "machine '{}' worker (pid={}) could not be confirmed exited; preserving ownership state",
                spec.name, state.pid
            ),
        ));
    }
    // Another worker can still use this directory. Its markers and sockets, and the
    // record, stay until no process holds the locks.
    let _idle = lock_idle_machine(&spec.name, &data_dir)?;
    let _ = fs::remove_file(machine_dir.join("state.json"));
    remove_agent_runtime_markers(&data_dir);
    clean_machine_owned_sockets(machine_dir, spec)?;

    Ok(MachineStopReport {
        name: spec.name.clone(),
        stopped: true,
        was_running,
        graceful,
        pid: (was_running && state.pid != 0).then_some(state.pid),
    })
}

/// Delete a persistent machine directory safely, refusing running machines unless `force` is true.
///
/// Neither mode removes the record or files while the recorded worker cannot be
/// identified or a live process holds one of the machine's locks.
pub fn delete_machine(options: &MachineDeleteOptions) -> Result<MachineDeleteReport, VmmError> {
    delete_machine_with(options, inspect_verified_process_state)
}

fn delete_machine_with(
    options: &MachineDeleteOptions,
    inspect: impl Fn(u32, u64) -> VerifiedProcessState,
) -> Result<MachineDeleteReport, VmmError> {
    let machine_dir = machine_dir_for(&options.root, &options.name)?;
    let inspect_machine_dir = || -> Result<(), VmmError> {
        let meta = fs::symlink_metadata(&machine_dir).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                VmmError::invalid_input(
                    "name",
                    format!("machine '{}' does not exist", options.name),
                )
            } else {
                VmmError::Io {
                    context: "inspecting machine directory for deletion",
                    source: err,
                }
            }
        })?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(VmmError::invalid_input(
                "name",
                format!(
                    "refusing to delete non-directory path '{}'",
                    machine_dir.display()
                ),
            ));
        }
        Ok(())
    };
    inspect_machine_dir()?;

    let _lock = acquire_machine_lifecycle_lock(&options.root, &options.name)?;
    inspect_machine_dir()?;

    let spec = load_machine_spec(&machine_dir)?;
    let running = match load_machine_state_opt(&machine_dir)? {
        Some(state) => recorded_worker_live(&options.name, &state, &inspect)?,
        None => false,
    };
    if running {
        if !options.force {
            return Err(VmmError::invalid_input(
                "machine_running",
                format!(
                    "refusing to delete running machine '{}'; stop it first or pass --force",
                    options.name
                ),
            ));
        }
        let _ = stop_machine_with(&machine_dir, &spec, options.timeout, false, inspect)?;
    }
    // The record can be missing or name an older worker. Hold the lock through the
    // removal, so that no process loses files it still uses.
    let data_dir = spec.effective_data_dir(&machine_dir);
    let _vm_lock = lock_idle_machine(&options.name, &data_dir)?;
    if !running {
        remove_agent_runtime_markers(&data_dir);
        let _ = clean_machine_owned_sockets(&machine_dir, &spec);
    }

    fs::remove_dir_all(&machine_dir).map_err(|source| VmmError::Io {
        context: "removing persistent machine directory",
        source,
    })?;

    Ok(MachineDeleteReport {
        name: options.name.clone(),
        deleted: true,
        forced_stop: running,
    })
}

/// Atomically update mutable machine configuration (`rosetta`) and apply live when running.
pub fn update_machine(options: &MachineUpdateOptions) -> Result<MachineUpdateReport, VmmError> {
    let machine_dir = machine_dir_for(&options.root, &options.name)?;
    if !machine_dir.join("machine.json").is_file() {
        return Err(VmmError::invalid_input(
            "name",
            format!("machine '{}' does not exist", options.name),
        ));
    }
    let _lock = acquire_machine_lifecycle_lock(&options.root, &options.name)?;
    if !machine_dir.join("machine.json").is_file() {
        return Err(VmmError::invalid_input(
            "name",
            format!("machine '{}' does not exist", options.name),
        ));
    }
    let mut spec = load_machine_spec(&machine_dir)?;

    if let Some(rosetta) = options.rosetta {
        spec.rosetta = rosetta;
    }
    write_atomic_json_file(&machine_dir.join("machine.json"), &spec, 0o600)?;
    let data_dir = spec.effective_data_dir(&machine_dir);
    if data_dir.join("agent.config.json").exists() {
        write_agent_config_file(&data_dir, &spec)?;
    }

    let mut running = false;
    let mut live_applied = false;
    if let Some(state) = load_machine_state_opt(&machine_dir)?
        && is_worker_live(state.pid, state.worker_start_token, &state.agent_sock)
    {
        running = true;
        if options.rosetta == Some(true)
            && let Ok(stream) = connect_ready_agent(&state.agent_sock, Duration::from_secs(2))
            && let Ok(mut session) = Session::ready(&stream, Duration::from_secs(2))
            && session.has_capability(CAP_BOOTSTRAP)
            && session.enable_rosetta(DEFAULT_ROSETTA_BINFMT_PATH).is_ok()
        {
            live_applied = true;
        }
    }

    Ok(MachineUpdateReport {
        name: spec.name,
        rosetta: spec.rosetta,
        running,
        live_applied,
    })
}

/// Read-only status query for a persistent machine (never mutates persisted state or sockets).
pub fn status_machine(root: &Path, name: &str) -> Result<MachineStatusReport, VmmError> {
    let machine_dir = machine_dir_for(root, name)?;
    if !machine_dir.join("machine.json").is_file() {
        return Err(VmmError::invalid_input(
            "name",
            format!("machine '{name}' does not exist"),
        ));
    }
    let spec = load_machine_spec(&machine_dir)?;
    let data_dir = spec.effective_data_dir(&machine_dir);
    let default_agent_sock = data_dir.join("agent.sock");
    let default_control_sock = data_dir.join("control.sock");

    let Some(state) = load_machine_state_opt(&machine_dir)? else {
        return Ok(MachineStatusReport {
            name: name.to_owned(),
            running: false,
            pid: None,
            agent_ready: false,
            boot_uuid: None,
            phys_footprint_kib: None,
            rss_kib: None,
            agent_sock: default_agent_sock,
            control_sock: default_control_sock,
        });
    };

    if !is_worker_live(state.pid, state.worker_start_token, &state.agent_sock) {
        return Ok(MachineStatusReport {
            name: name.to_owned(),
            running: false,
            pid: None,
            agent_ready: false,
            boot_uuid: None,
            phys_footprint_kib: None,
            rss_kib: None,
            agent_sock: state.agent_sock,
            control_sock: state.control_sock,
        });
    }

    let footprint = if state.worker_start_token != 0 {
        sample_process_footprint(state.pid)
    } else {
        None
    };
    let probe_timeout = Duration::from_millis(500);
    let agent_ready = connect_ready_agent(&state.agent_sock, probe_timeout)
        .is_ok_and(|stream| Session::ready(&stream, probe_timeout).is_ok());
    let is_prov = state.is_provisional();

    Ok(MachineStatusReport {
        name: name.to_owned(),
        running: true,
        pid: (state.pid != 0).then_some(state.pid),
        agent_ready,
        boot_uuid: (!is_prov).then_some(state.boot_uuid),
        phys_footprint_kib: footprint.map(|f| f.phys_footprint_kib),
        rss_kib: footprint.map(|f| f.rss_kib),
        agent_sock: state.agent_sock,
        control_sock: state.control_sock,
    })
}

/// Default timeout helpers re-exported for CLI defaults.
pub const DEFAULT_MACHINE_START_TIMEOUT: Duration = DEFAULT_BOOT_TIMEOUT;
pub const DEFAULT_MACHINE_STOP_TIMEOUT: Duration = DEFAULT_SHUTDOWN_TIMEOUT;

#[cfg(test)]
pub(crate) fn release_test_worker_lock(holder: File, agent_sock: &Path) -> File {
    // A parallel test can fork while the lock is held. Even a close-on-exec
    // descriptor shares the lock until exec. Reproduce that interval without
    // relying on the scheduler, then release the fixture's lock explicitly.
    let inherited = holder.try_clone().expect("duplicate worker lock");
    drop(holder);
    assert!(probe_socket_lock_held(agent_sock).unwrap());
    // SAFETY: the duplicate refers to this fixture's open file description.
    let rc = unsafe { libc::flock(inherited.as_raw_fd(), libc::LOCK_UN) };
    assert_eq!(
        rc,
        0,
        "release test worker lock: {}",
        io::Error::last_os_error()
    );
    inherited
}

#[cfg(test)]
mod tests {
    use super::*;
    use hack_vm_agent::{
        Agent,
        bootstrap::BootstrapOps,
        serve_listener,
        sockets::{SocketBridge, SocketOps},
        system::SystemOps,
    };
    use std::{
        os::unix::net::UnixListener,
        sync::{Arc, Mutex},
    };

    fn short_temp_dir(prefix: &str) -> PathBuf {
        let seq = ATOMIC_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/{prefix}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn base_create_req(root: &Path, name: &str) -> MachineCreateRequest {
        MachineCreateRequest {
            root: root.to_path_buf(),
            name: name.to_owned(),
            cpus: 2,
            memory_mib: 512,
            storage_disk: Some(PathBuf::from("/tmp/storage.ext4")),
            overlay_disk: Some(PathBuf::from("/tmp/overlay.ext4")),
            storage_gib: DEFAULT_STORAGE_GIB,
            overlay_gib: DEFAULT_OVERLAY_GIB,
            rootfs: Some(PathBuf::from("/tmp/rootfs")),
            agent: None,
            data_dir: None,
            labels: BTreeMap::from([(OWNER_TOKEN_LABEL.to_owned(), "tok-abc".to_owned())]),
            volumes: vec![
                VolumeArg {
                    host_path: PathBuf::from("/tmp/src"),
                    guest_path: "/workspace".to_owned(),
                    readonly: false,
                },
                VolumeArg {
                    host_path: PathBuf::from("/tmp/ro"),
                    guest_path: "/readonly".to_owned(),
                    readonly: true,
                },
            ],
            expose_sockets: vec![
                ExposeSocketArg {
                    guest_path: "/run/docker.sock".to_owned(),
                    host_socket_path: None,
                },
                ExposeSocketArg {
                    guest_path: "/run/buildkit.sock".to_owned(),
                    host_socket_path: Some(root.join("bk.sock")),
                },
            ],
            mount_sockets: vec![MountSocketArg {
                host_socket_path: root.join("host-gw.sock"),
                guest_path: "/run/host-gw.sock".to_owned(),
            }],
            net_mode: NetworkMode::ApprovedHosts,
            allow_hosts: vec!["registry-1.docker.io".to_owned(), "*.github.com".to_owned()],
            allow_cidrs: vec!["10.0.0.0/8".to_owned(), "2001:db8::/32".to_owned()],
            rosetta: true,
        }
    }

    #[test]
    fn a_zombie_leader_is_alive_until_its_last_thread_exits() {
        let stat = |state: &str, threads: u32| {
            format!(
                "42 (hack-vmm) x) {state} 1 42 42 0 -1 4194560 1 2 3 4 5 6 7 8 20 0 {threads} 0 9876 0 0"
            )
        };
        for (state, threads, expected) in [
            ("S", 5, ProcessTokenProbe::Running(9876)),
            ("R", 1, ProcessTokenProbe::Running(9876)),
            ("Z", 2, ProcessTokenProbe::Running(9876)),
            ("Z", 1, ProcessTokenProbe::ZombieOrDead),
            ("Z", 0, ProcessTokenProbe::ZombieOrDead),
            ("X", 2, ProcessTokenProbe::ZombieOrDead),
        ] {
            assert_eq!(
                parse_process_stat(&stat(state, threads)),
                expected,
                "{state} {threads}"
            );
        }
        for invalid in ["", "42 (hack-vmm) ", "42 (hack-vmm) S 1 2"] {
            assert_eq!(parse_process_stat(invalid), ProcessTokenProbe::Unavailable);
        }
    }

    #[test]
    fn validates_machine_name_paths_args_and_socket_length_limits() {
        assert!(validate_machine_name("dev_vm-01.local").is_ok());
        assert!(validate_machine_name("").is_err());
        assert!(validate_machine_name(".").is_err());
        assert!(validate_machine_name("..").is_err());
        assert!(validate_machine_name("bad/name").is_err());
        assert!(validate_machine_name("bad name").is_err());
        assert!(validate_machine_name(&"a".repeat(65)).is_err());

        assert!(parse_volume_arg("/host/a:/guest/a:ro").unwrap().readonly);
        assert!(!parse_volume_arg("/host/a:/guest/a").unwrap().readonly);
        assert!(parse_volume_arg("rel:/guest").is_err());
        assert!(parse_volume_arg("/host/../etc:/guest").is_err());
        assert!(parse_volume_arg("/host:/").is_err());
        assert!(parse_volume_arg("/host:/guest:bad").is_err());

        assert!(parse_expose_socket_arg("/run/docker.sock").is_ok());
        assert!(parse_expose_socket_arg("/run/docker.sock:/tmp/d.sock").is_ok());
        assert!(parse_expose_socket_arg("rel.sock").is_err());
        assert!(parse_mount_socket_arg("/tmp/h.sock:/run/g.sock").is_ok());
        assert!(parse_mount_socket_arg("/tmp/h.sock").is_err());

        assert_eq!(
            NetworkMode::parse("isolated").unwrap(),
            NetworkMode::Isolated
        );
        assert_eq!(
            NetworkMode::parse("internet").unwrap(),
            NetworkMode::Internet
        );
        assert_eq!(
            NetworkMode::parse("host-gateway").unwrap(),
            NetworkMode::HostGateway
        );
        assert_eq!(
            NetworkMode::parse("approved-hosts").unwrap(),
            NetworkMode::ApprovedHosts
        );
        assert!(NetworkMode::parse("bogus").is_err());

        // Enforce macOS 103-byte Unix socket path limit strictly.
        let exact_103 = format!("/tmp/{}.sock", "x".repeat(103 - 10));
        assert_eq!(exact_103.len(), 103);
        assert!(validate_unix_socket_path("sock", Path::new(&exact_103)).is_ok());
        let too_long_104 = format!("/tmp/{}.sock", "x".repeat(104 - 10));
        assert_eq!(too_long_104.len(), 104);
        assert!(validate_unix_socket_path("sock", Path::new(&too_long_104)).is_err());
    }

    #[test]
    fn create_allocates_deterministic_ports_sets_permissions_and_rejects_duplicates() {
        let root = short_temp_dir("hvm-cr");
        let custom_data = root.join("data");
        let mut req = base_create_req(&root, "default");
        req.data_dir = Some(custom_data.clone());
        let spec = create_machine(&req).expect("create_machine succeeds");

        assert_eq!(spec.volumes[0].tag, "share-0");
        assert_eq!(spec.volumes[1].tag, "share-1");
        assert_eq!(spec.exposed_sockets[0].vsock_port, 5001);
        assert_eq!(
            spec.exposed_sockets[0].host_socket_path,
            custom_data.join("e5001.sock")
        );
        assert_eq!(spec.exposed_sockets[1].vsock_port, 5002);
        assert_eq!(spec.mounted_sockets[0].vsock_port, 5100);

        let machine_dir = machine_dir_for(&root, "default").unwrap();
        let dir_mode = fs::metadata(&machine_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let file_mode = fs::metadata(machine_dir.join("machine.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);

        // Verify machine.json exposes exact contract field names.
        let raw_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(machine_dir.join("machine.json")).unwrap())
                .unwrap();
        for key in [
            "name",
            "cpus",
            "memory_mib",
            "storage_disk",
            "overlay_disk",
            "storage_gib",
            "overlay_gib",
            "rootfs",
            "agent",
            "data_dir",
            "rosetta",
            "labels",
            "volumes",
            "exposed_sockets",
            "mounted_sockets",
            "net_mode",
            "allow_hosts",
            "allow_cidrs",
        ] {
            assert!(
                raw_json.get(key).is_some(),
                "machine.json missing expected contract field '{key}'"
            );
        }

        // Duplicate create must fail with machine_exists.
        let dup_err = create_machine(&req).expect_err("duplicate create must fail");
        assert!(
            dup_err.to_string().contains("machine_exists"),
            "expected machine_exists error, got: {dup_err}"
        );

        // Dry-run VmConfig generation must validate and map disks, shares, vsock, and agent_launch.
        assert_eq!(
            fs::read_to_string(custom_data.join("name")).unwrap(),
            "default\n"
        );
        let vm_cfg = build_vm_config(&spec, &machine_dir, Path::new("/tmp/rootfs"))
            .expect("build_vm_config succeeds");
        assert_eq!(vm_cfg.initial_vcpus, 2);
        assert_eq!(vm_cfg.initial_memory_mib, 512);
        assert_eq!(vm_cfg.max_memory_mib, vm_cfg.initial_memory_mib);
        assert_eq!(vm_cfg.disks.len(), 2);
        assert_eq!(vm_cfg.disks[0].id, "storage");
        assert_eq!(vm_cfg.disks[1].id, "overlay");
        let expected_shares = if Path::new(HOST_ROSETTA_DIR).is_dir() {
            3
        } else {
            2
        };
        assert_eq!(vm_cfg.shares.len(), expected_shares);
        assert_eq!(vm_cfg.shares[0].tag, "share-0");
        assert_eq!(vm_cfg.shares[1].tag, "share-1");
        if Path::new(HOST_ROSETTA_DIR).is_dir() {
            assert_eq!(vm_cfg.shares[2].tag, "rosetta");
        }
        assert_eq!(vm_cfg.tsi_features, KRUN_TSI_HIJACK_INET);
        assert!(vm_cfg.egress_policy.is_some());
        assert_eq!(vm_cfg.vsock_bridges.len(), 4);
        assert_eq!(vm_cfg.vsock_bridges[0].port, 5000);
        assert_eq!(
            vm_cfg.vsock_bridges[0].host_socket_path,
            custom_data.join("agent.sock")
        );
        assert!(vm_cfg.vsock_bridges[0].listen);
        assert_eq!(vm_cfg.vsock_bridges[1].port, 5001);
        assert!(vm_cfg.vsock_bridges[1].listen);
        assert_eq!(vm_cfg.vsock_bridges[2].port, 5002);
        assert!(vm_cfg.vsock_bridges[2].listen);
        assert_eq!(vm_cfg.vsock_bridges[3].port, 5100);
        assert!(!vm_cfg.vsock_bridges[3].listen);
        assert_eq!(
            vm_cfg.control_socket,
            Some(custom_data.join("control.sock"))
        );
        assert_eq!(vm_cfg.agent_launch.exec_path, "/init");
        assert_eq!(
            vm_cfg.agent_launch.argv,
            vec!["--init", "--vsock-port", "5000"]
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_socket_cleanup_only_removes_owned_unclaimed_sockets() {
        let dir = short_temp_dir("hvm-sock");
        let outside = short_temp_dir("hvm-out");

        // 1. Socket outside owned dir is never touched.
        let outside_sock = outside.join("keep.sock");
        let _l = UnixListener::bind(&outside_sock).unwrap();
        drop(_l);
        assert!(!remove_owned_stale_socket(&dir, &outside_sock).unwrap());
        assert!(outside_sock.exists());

        // 2. Regular file inside owned dir is rejected (never unlinked).
        let regular = dir.join("not-sock.txt");
        fs::write(&regular, b"hello").unwrap();
        assert!(remove_owned_stale_socket(&dir, &regular).is_err());
        assert!(regular.exists());

        // 3. Stale socket inside owned dir with no live flock is removed cleanly.
        let stale = dir.join("agent.sock");
        let l = UnixListener::bind(&stale).unwrap();
        drop(l);
        assert!(stale.exists());
        assert!(remove_owned_stale_socket(&dir, &stale).unwrap());
        assert!(!stale.exists());

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn signal_wait_requires_confirmed_exit_and_preserves_unknown_at_timeout() {
        use VerifiedProcessState::{Alive, ExitedOrReplaced, Unknown};

        // The token can disappear while kill(pid, 0) still succeeds, even
        // across consecutive probes. A later observation confirms exit.
        let mut probes = [Alive, Unknown, Unknown, ExitedOrReplaced].into_iter();
        assert_eq!(
            wait_after_signal(Duration::from_secs(2), || probes.next().unwrap()),
            ExitedOrReplaced
        );
        assert_eq!(wait_after_signal(Duration::ZERO, || Unknown), Unknown);
        assert_eq!(wait_after_signal(Duration::ZERO, || Alive), Alive);
    }

    #[test]
    fn verified_process_identity_matches_self_and_rejects_wrong_token() {
        let self_pid = std::process::id();
        let tok = process_start_token(self_pid).expect("must read own process start token");
        assert!(verify_process_alive(self_pid, tok));
        assert!(!verify_process_alive(self_pid, tok.wrapping_add(1)));
        assert!(!verify_process_alive(0, tok));
        assert!(!verify_process_alive(self_pid, 0));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn unreaped_zombie_resolves_as_exited_even_while_kill_zero_succeeds() {
        // Pure state-machine check: ZombieOrDead must confirm exit without falling through
        // to `kill(pid, 0) == 0` -> Unknown, while Unavailable + Ok(true) remains Unknown.
        assert_eq!(
            inspect_verified_process_state_from_probe(
                4242,
                77,
                |_| Ok(true),
                |_| ProcessTokenProbe::ZombieOrDead,
            ),
            VerifiedProcessState::ExitedOrReplaced
        );
        assert_eq!(
            inspect_verified_process_state_from_probe(
                4242,
                77,
                |_| Ok(true),
                |_| ProcessTokenProbe::Unavailable,
            ),
            VerifiedProcessState::Unknown
        );

        // Real OS zombie: spawn a short-lived child, wait for the kernel to mark it zombie
        // WITHOUT reaping it yet, verify `kill(pid, 0) == 0`, and confirm our probe resolves
        // it to `ExitedOrReplaced` rather than `Unknown`.
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn short-lived child");
        let pid = child.id();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut observed = probe_process_start_token(pid);
        while observed != ProcessTokenProbe::ZombieOrDead && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
            observed = probe_process_start_token(pid);
        }
        assert_eq!(
            observed,
            ProcessTokenProbe::ZombieOrDead,
            "exited unreaped child must report ZombieOrDead via kernel probe"
        );
        // SAFETY: probing our own unreaped child with signal 0.
        let kill_rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        assert_eq!(
            kill_rc, 0,
            "unreaped zombie still answers kill(pid, 0) == 0"
        );
        assert_eq!(
            inspect_verified_process_state_from_probe(
                pid,
                1,
                |_| Ok(true),
                probe_process_start_token,
            ),
            VerifiedProcessState::ExitedOrReplaced
        );
        let _ = child.wait();
    }

    struct FakeSystem {
        proc_root: PathBuf,
    }

    impl FakeSystem {
        fn new(dir: &Path) -> Self {
            let proc_root = dir.join("proc");
            fs::create_dir_all(&proc_root).unwrap();
            Self { proc_root }
        }
    }

    impl SystemOps for FakeSystem {
        fn proc_root(&self) -> &Path {
            &self.proc_root
        }
        fn sync(&self) {}
        fn set_realtime_clock(&self, ns: u64) -> io::Result<u64> {
            Ok(ns)
        }
    }

    #[derive(Default)]
    struct MockBootstrap {
        mounts: Mutex<Vec<(String, String, bool)>>,
        disks: Mutex<Vec<(String, String, String, bool)>>,
        rosetta: Mutex<Vec<String>>,
        owner_token: String,
    }

    impl BootstrapOps for MockBootstrap {
        fn mount_virtiofs(&self, tag: &str, guest_path: &Path, readonly: bool) -> io::Result<()> {
            self.mounts.lock().unwrap().push((
                tag.to_owned(),
                guest_path.display().to_string(),
                readonly,
            ));
            Ok(())
        }
        fn mount_disk(
            &self,
            device: &Path,
            guest_path: &Path,
            fstype: &str,
            readonly: bool,
        ) -> io::Result<()> {
            self.disks.lock().unwrap().push((
                device.display().to_string(),
                guest_path.display().to_string(),
                fstype.to_owned(),
                readonly,
            ));
            Ok(())
        }
        fn set_network_mtu(&self, _mtu: u16) -> io::Result<()> {
            Ok(())
        }
        fn write_resolv_conf(&self, _content: &str) -> io::Result<()> {
            Ok(())
        }
        fn register_rosetta(&self, binfmt_path: &Path) -> io::Result<()> {
            self.rosetta
                .lock()
                .unwrap()
                .push(binfmt_path.display().to_string());
            Ok(())
        }
        fn read_owner_token(&self) -> io::Result<String> {
            Ok(self.owner_token.clone())
        }
    }

    struct NoopBridge;
    impl SocketBridge for NoopBridge {
        fn stop(&mut self) {}
    }

    #[derive(Default)]
    struct MockSockets {
        exposed: Mutex<Vec<(String, u32, u32)>>,
        mounted: Mutex<Vec<(String, u32, u32)>>,
    }

    impl SocketOps for MockSockets {
        fn expose_unix_socket(
            &self,
            guest_path: &Path,
            vsock_port: u32,
            mode: u32,
        ) -> io::Result<Box<dyn SocketBridge>> {
            self.exposed
                .lock()
                .unwrap()
                .push((guest_path.display().to_string(), vsock_port, mode));
            Ok(Box::new(NoopBridge))
        }
        fn mount_unix_socket(
            &self,
            guest_path: &Path,
            vsock_port: u32,
            mode: u32,
        ) -> io::Result<Box<dyn SocketBridge>> {
            self.mounted
                .lock()
                .unwrap()
                .push((guest_path.display().to_string(), vsock_port, mode));
            Ok(Box::new(NoopBridge))
        }
    }

    #[test]
    fn mock_agent_full_machine_bootstrap_status_update_stop_delete_roundtrip() {
        let root = short_temp_dir("hvm-e2e");
        let req = base_create_req(&root, "app1");
        let spec = create_machine(&req).expect("create machine");
        let machine_dir = machine_dir_for(&root, "app1").unwrap();
        let data_dir = spec.effective_data_dir(&machine_dir);
        let agent_sock = data_dir.join("agent.sock");

        // Status before start reports stopped cleanly without mutating state.
        let st_before = status_machine(&root, "app1").unwrap();
        assert!(!st_before.running);
        assert!(st_before.pid.is_none());
        assert!(!st_before.agent_ready);

        // Start in-process mock hack-vm-agent listening on machine's agent.sock.
        let listener = UnixListener::bind(&agent_sock).unwrap();
        let mock_boot = Arc::new(MockBootstrap {
            owner_token: "tok-abc".to_owned(),
            ..Default::default()
        });
        let mock_boot_ref = Arc::clone(&mock_boot);
        let mock_socks = Arc::new(MockSockets::default());
        let mock_socks_ref = Arc::clone(&mock_socks);
        let fake_sys = Arc::new(FakeSystem::new(&root));

        let agent_thread = thread::spawn(move || {
            let agent = Arc::new(
                Agent::new(
                    "00000000-0000-4000-8000-000000000101".to_owned(),
                    "00000000-0000-4000-8000-000000000102".to_owned(),
                    "6.18.60".to_owned(),
                    fake_sys,
                )
                .with_bootstrap(mock_boot_ref)
                .with_sockets(mock_socks_ref),
            );
            serve_listener(listener, agent)
        });

        // Exercise full bootstrap RPC sequence over agent.sock.
        let stream = UnixStream::connect(&agent_sock).unwrap();
        let mut session = Session::ready(&stream, Duration::from_secs(5)).unwrap();
        let boot_report =
            bootstrap_machine_session(&mut session, &spec, true).expect("bootstrap succeeds");
        assert!(boot_report.owner_verified);
        assert!(boot_report.storage_mounted);
        assert!(boot_report.overlay_mounted);
        assert_eq!(boot_report.volumes_mounted, 2);
        assert!(boot_report.rosetta_enabled);
        assert_eq!(boot_report.exposed_sockets_ready, 2);
        assert_eq!(boot_report.mounted_sockets_ready, 1);
        drop(stream);

        assert_eq!(
            *mock_boot.disks.lock().unwrap(),
            vec![
                (
                    "/dev/vda".to_owned(),
                    "/storage".to_owned(),
                    "ext4".to_owned(),
                    false
                ),
                (
                    "/dev/vdb".to_owned(),
                    "/overlay".to_owned(),
                    "ext4".to_owned(),
                    false
                ),
            ]
        );

        // Verify agent.config.json and formatted disk markers match runtime-core's strict contract.
        write_agent_config_file(&data_dir, &spec).unwrap();
        write_disk_formatted_markers(&data_dir, &boot_report).unwrap();
        let cfg_mode = fs::metadata(data_dir.join("agent.config.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(cfg_mode, 0o600);
        let cfg_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(data_dir.join("agent.config.json")).unwrap())
                .unwrap();
        assert_eq!(cfg_json["version"], 1);
        assert_eq!(cfg_json["forkable"], false);
        assert_eq!(cfg_json["ports"], serde_json::json!([]));
        assert_eq!(cfg_json["mounts"][0]["source"], "/tmp/src");
        assert_eq!(cfg_json["mounts"][0]["target"], "/workspace");
        assert_eq!(cfg_json["mounts"][0]["read_only"], false);
        assert_eq!(cfg_json["mounts"][0]["staged"], false);
        assert_eq!(cfg_json["mounts"][1]["read_only"], true);
        assert_eq!(cfg_json["resources"]["cpus"], 2);
        assert_eq!(cfg_json["resources"]["memory_mib"], 512);
        assert_eq!(cfg_json["resources"]["gpu"], false);
        assert_eq!(cfg_json["resources"]["cuda"], false);
        assert_eq!(cfg_json["resources"]["rosetta"], true);
        assert_eq!(cfg_json["resources"]["storage_gib"], 20);
        assert_eq!(cfg_json["resources"]["overlay_gib"], 4);
        assert_eq!(cfg_json["resources"]["network"], true);
        assert_eq!(cfg_json["resources"]["network_backend"], "virtio-net");
        assert_eq!(
            cfg_json["resources"]["allowed_cidrs"],
            serde_json::json!(["10.0.0.0/8", "2001:db8::/32"])
        );
        assert!(cfg_json["resources"]["network_name"].is_null());
        assert!(cfg_json["resources"]["dns"].is_null());

        for marker in ["storage.formatted", "overlay.formatted"] {
            let marker_meta = fs::metadata(data_dir.join(marker)).unwrap();
            assert!(marker_meta.is_file());
            assert_eq!(marker_meta.len(), 0);
            assert_eq!(marker_meta.permissions().mode() & 0o777, 0o600);
        }

        // Verify isolated and internet modes produce null network_backend / allowed_cidrs.
        let mut isolated_spec = spec.clone();
        isolated_spec.net_mode = NetworkMode::Isolated;
        let iso_cfg = serde_json::to_value(build_agent_config_file(&isolated_spec)).unwrap();
        assert_eq!(iso_cfg["resources"]["network"], false);
        assert!(iso_cfg["resources"]["network_backend"].is_null());
        assert!(iso_cfg["resources"]["allowed_cidrs"].is_null());

        let mut internet_spec = spec.clone();
        internet_spec.net_mode = NetworkMode::Internet;
        let inet_cfg = serde_json::to_value(build_agent_config_file(&internet_spec)).unwrap();
        assert_eq!(inet_cfg["resources"]["network"], true);
        assert_eq!(inet_cfg["resources"]["network_backend"], "virtio-net");
        assert!(inet_cfg["resources"]["allowed_cidrs"].is_null());
        assert_eq!(
            *mock_boot.mounts.lock().unwrap(),
            vec![
                ("share-0".to_owned(), "/workspace".to_owned(), false),
                ("share-1".to_owned(), "/readonly".to_owned(), true),
            ]
        );
        assert_eq!(
            *mock_boot.rosetta.lock().unwrap(),
            vec![DEFAULT_ROSETTA_BINFMT_PATH.to_owned()]
        );
        assert_eq!(
            *mock_socks.exposed.lock().unwrap(),
            vec![
                ("/run/docker.sock".to_owned(), 5001, 0o600),
                ("/run/buildkit.sock".to_owned(), 5002, 0o600),
            ]
        );
        assert_eq!(
            *mock_socks.mounted.lock().unwrap(),
            vec![("/run/host-gw.sock".to_owned(), 5100, 0o600)]
        );

        // Spawn a real dummy sleeper subprocess to act as the verified worker PID.
        let mut sleeper = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep helper");
        let sleeper_pid = sleeper.id();
        let sleeper_token = process_start_token(sleeper_pid).expect("read sleeper token");

        let state = MachineState {
            pid: sleeper_pid,
            worker_start_token: sleeper_token,
            boot_uuid: "00000000-0000-4000-8000-000000000101".to_owned(),
            incarnation_uuid: "00000000-0000-4000-8000-000000000102".to_owned(),
            started_unix_ms: now_unix_ms(),
            agent_sock: agent_sock.clone(),
            control_sock: data_dir.join("control.sock"),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            provisional: false,
        };
        write_agent_runtime_markers(&data_dir, sleeper_pid, sleeper_token).unwrap();
        write_atomic_json_file(&machine_dir.join("state.json"), &state, 0o600).unwrap();

        assert_eq!(
            fs::read_to_string(data_dir.join("agent.pid")).unwrap(),
            format!("{sleeper_pid}\n{sleeper_token}\n")
        );
        assert_eq!(
            fs::read_to_string(data_dir.join("agent.protocol")).unwrap(),
            "v2\n"
        );

        // Status reports live worker, agent_ready=true, and host footprint.
        let st_live = status_machine(&root, "app1").unwrap();
        assert!(st_live.running);
        assert_eq!(st_live.pid, Some(sleeper_pid));
        assert!(st_live.agent_ready);
        assert_eq!(
            st_live.boot_uuid.as_deref(),
            Some("00000000-0000-4000-8000-000000000101")
        );
        assert!(st_live.rss_kib.is_some());

        // Starting an already-finalized running machine still refuses with `machine_running`.
        let dup_start_err = start_machine(&MachineStartOptions {
            boot_agent: None,
            root: root.clone(),
            name: "app1".to_owned(),
            data_dir: None,
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            timeout: Duration::from_secs(1),
        })
        .expect_err("start must refuse finalized running machine");
        assert!(dup_start_err.to_string().contains("machine_running"));

        // Live update applies rosetta over agent.sock.
        let upd = update_machine(&MachineUpdateOptions {
            root: root.clone(),
            name: "app1".to_owned(),
            rosetta: Some(true),
        })
        .expect("update succeeds");
        assert!(upd.running);
        assert!(upd.live_applied);
        assert!(upd.rosetta);

        // Delete without --force refuses running machine.
        let del_err = delete_machine(&MachineDeleteOptions {
            root: root.clone(),
            name: "app1".to_owned(),
            force: false,
            timeout: Duration::from_secs(2),
        })
        .expect_err("must refuse deleting running machine without --force");
        assert!(del_err.to_string().contains("machine_running"));

        // Stop sends Shutdown to mock agent (causing agent thread to exit) and terminates sleeper.
        let stop_rep = stop_machine(&MachineStopOptions {
            root: root.clone(),
            name: "app1".to_owned(),
            timeout: Duration::from_millis(200),
        })
        .expect("stop succeeds");
        assert!(stop_rep.stopped);
        assert!(stop_rep.was_running);
        let _ = sleeper.wait();
        agent_thread.join().unwrap().expect("agent exited cleanly");
        assert!(!machine_dir.join("state.json").exists());
        assert!(!data_dir.join("agent.pid").exists());
        assert!(!data_dir.join("agent.protocol").exists());
        assert!(!agent_sock.exists());

        // Second stop is idempotent.
        let stop_again = stop_machine(&MachineStopOptions {
            root: root.clone(),
            name: "app1".to_owned(),
            timeout: Duration::from_millis(200),
        })
        .expect("idempotent stop succeeds");
        assert!(stop_again.stopped);
        assert!(!stop_again.was_running);

        // Delete after stop removes machine dir cleanly.
        let del_ok = delete_machine(&MachineDeleteOptions {
            root: root.clone(),
            name: "app1".to_owned(),
            force: false,
            timeout: Duration::from_secs(2),
        })
        .expect("delete succeeds");
        assert!(del_ok.deleted);
        assert!(!del_ok.forced_stop);
        assert!(!machine_dir.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn long_root_with_short_data_dir_keeps_all_unix_sockets_within_macos_limit() {
        let base = short_temp_dir("hvm-lr");
        let long_root = base
            .join("candidate-state-root-longer-than-macos-sun-path-limit")
            .join("nested-run-smolvm-hack-vmm");
        assert!(
            long_root.to_str().unwrap().len() > 80,
            "test root must force machine_dir/control.sock over 103 bytes"
        );
        let short_data = short_temp_dir("hvm-sd");
        let mut req = base_create_req(&long_root, "hack-local-0123456789abcdef");
        req.data_dir = Some(short_data.clone());
        req.expose_sockets = vec![
            ExposeSocketArg {
                guest_path: "/run/hack-local/docker.sock".to_owned(),
                host_socket_path: Some(short_data.join("docker.sock")),
            },
            ExposeSocketArg {
                guest_path: "/run/hb/00".to_owned(),
                host_socket_path: Some(short_data.join("00")),
            },
        ];
        req.mount_sockets = vec![MountSocketArg {
            host_socket_path: short_data.join("d00"),
            guest_path: "/run/hd/00".to_owned(),
        }];

        let spec =
            create_machine(&req).expect("create_machine succeeds with long root + short data_dir");
        let machine_dir = machine_dir_for(&long_root, &spec.name).unwrap();
        assert!(
            machine_dir.join("control.sock").to_str().unwrap().len() > MAX_UNIX_SOCKET_PATH_BYTES,
            "machine_dir/control.sock must exceed 103 bytes to prove control.sock moved to data_dir"
        );
        let vm_cfg = build_vm_config(&spec, &machine_dir, Path::new("/tmp/rootfs"))
            .expect("build_vm_config succeeds with long root + short data_dir");
        let ctrl = vm_cfg.control_socket.as_ref().expect("control_socket set");
        assert_eq!(ctrl, &short_data.join("control.sock"));
        assert!(ctrl.to_str().unwrap().len() <= MAX_UNIX_SOCKET_PATH_BYTES);
        for bridge in &vm_cfg.vsock_bridges {
            assert!(
                bridge.host_socket_path.to_str().unwrap().len() <= MAX_UNIX_SOCKET_PATH_BYTES,
                "vsock host socket exceeds 103 bytes: {}",
                bridge.host_socket_path.display()
            );
        }

        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&short_data);
    }

    #[test]
    fn prepare_machine_rootfs_clones_source_without_mutating_it() {
        let root = short_temp_dir("hvm-rf");
        let src_rootfs = root.join("src-rootfs");
        fs::create_dir_all(src_rootfs.join("etc")).unwrap();
        fs::write(src_rootfs.join("etc/marker"), b"original\n").unwrap();
        // Simulate real agent-rootfs where /init is a symlink to /sbin/init.
        std::os::unix::fs::symlink("/sbin/init", src_rootfs.join("init")).unwrap();

        let fake_agent = root.join("hack-vm-agent");
        fs::write(&fake_agent, b"\x7fELFfake-agent").unwrap();

        let machine_dir = root.join("machine");
        fs::create_dir_all(&machine_dir).unwrap();
        let mut req = base_create_req(&root, "rf1");
        req.rootfs = Some(src_rootfs.clone());
        req.agent = Some(fake_agent.clone());
        let spec = create_machine(&req).unwrap();

        let effective = prepare_machine_rootfs(&machine_dir, &spec, Some("tok-abc"))
            .expect("prepare_machine_rootfs succeeds");
        assert_eq!(effective, machine_dir.join("rootfs"));
        assert_eq!(
            fs::read(effective.join("init")).unwrap(),
            b"\x7fELFfake-agent"
        );
        assert_eq!(
            fs::read(effective.join("etc/marker")).unwrap(),
            b"original\n"
        );
        // Source rootfs must remain completely untouched (init still symlink to /sbin/init).
        let src_init_meta = fs::symlink_metadata(src_rootfs.join("init")).unwrap();
        assert!(src_init_meta.file_type().is_symlink());
        assert_eq!(
            fs::read_link(src_rootfs.join("init")).unwrap(),
            PathBuf::from("/sbin/init")
        );
        assert!(!src_rootfs.join(INITRAMFS_OWNER_TOKEN_ENTRY).exists());

        // Simulate guest mutations during boot 1 and verify boot 2 re-clones a clean rootfs.
        fs::write(effective.join("etc/stale-boot-marker"), b"from-boot-1\n").unwrap();
        let effective2 = prepare_machine_rootfs(&machine_dir, &spec, Some("tok-abc"))
            .expect("second prepare_machine_rootfs succeeds");
        assert_eq!(effective2, machine_dir.join("rootfs"));
        assert!(!effective2.join("etc/stale-boot-marker").exists());
        assert_eq!(
            fs::read(effective2.join("etc/marker")).unwrap(),
            b"original\n"
        );
        assert_eq!(
            fs::read(effective2.join("init")).unwrap(),
            b"\x7fELFfake-agent"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn machine_create_seeds_vm_lock_and_try_acquire_enforces_exclusive_flock() {
        let root = short_temp_dir("hvm-vl");
        let req = base_create_req(&root, "lockpool");
        let spec = create_machine(&req).unwrap();
        let data_dir = spec.effective_data_dir(&root.join("machines/lockpool"));
        let lock_path = data_dir.join("vm.lock");
        let meta = fs::symlink_metadata(&lock_path).expect("vm.lock created on machine create");
        assert!(meta.is_file());
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);

        let held = DirectoryLock::try_acquire(&data_dir, "vm.lock").expect("first lock succeeds");
        let err = DirectoryLock::try_acquire(&data_dir, "vm.lock")
            .err()
            .expect("concurrent lock must fail while held");
        assert!(matches!(err, VmmError::Io { .. }));
        drop(held);

        // Lockfile must remain in place after drop and be acquirable again.
        assert!(lock_path.is_file());
        // A child that another test is starting can hold a copy until it execs.
        let deadline = Instant::now() + Duration::from_secs(5);
        let _reacquired = loop {
            match DirectoryLock::try_acquire(&data_dir, "vm.lock") {
                Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
                result => break result.expect("reacquire after drop"),
            }
        };

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn interrupted_startup_provisional_state_is_recoverable() {
        let root = short_temp_dir("hvmm-prov");
        let _spec = create_machine(&base_create_req(&root, "prov1")).unwrap();
        let machine_dir = machine_dir_for(&root, "prov1").unwrap();
        let agent_sock = machine_dir.join("agent.sock");
        let control_sock = machine_dir.join("control.sock");
        // Bind then drop a UnixListener so a stale agent.sock entry exists on disk.
        let _stale_listener = UnixListener::bind(&agent_sock).unwrap();
        drop(_stale_listener);

        let mut sleeper = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let pid = sleeper.id();
        let tok = process_start_token(pid).unwrap();

        let provisional = MachineState {
            pid,
            worker_start_token: tok,
            boot_uuid: String::new(),
            incarnation_uuid: String::new(),
            started_unix_ms: now_unix_ms(),
            agent_sock: agent_sock.clone(),
            control_sock,
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            provisional: true,
        };
        write_agent_runtime_markers(&machine_dir, pid, tok).unwrap();
        write_atomic_json_file(&machine_dir.join("state.json"), &provisional, 0o600).unwrap();

        // Status detects the live provisionally-started worker with agent_ready=false and boot_uuid=None.
        let st = status_machine(&root, "prov1").unwrap();
        assert!(st.running);
        assert_eq!(st.pid, Some(pid));
        assert!(!st.agent_ready);
        assert_eq!(st.boot_uuid, None);

        // Stop cleanly terminates the provisionally-started worker and cleans markers/sockets.
        let stop_rep = stop_machine(&MachineStopOptions {
            root: root.clone(),
            name: "prov1".to_owned(),
            timeout: Duration::from_secs(2),
        })
        .expect("stop recovers provisionally-started machine");
        assert!(stop_rep.stopped);
        assert!(stop_rep.was_running);
        assert_eq!(stop_rep.pid, Some(pid));
        let _ = sleeper.wait();
        assert!(!verify_process_alive(pid, tok));
        assert!(!machine_dir.join("state.json").exists());
        assert!(!machine_dir.join("agent.pid").exists());
        assert!(!agent_sock.exists());

        // Also verify `delete_machine --force` recovers a provisionally-started worker.
        let mut sleeper2 = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep 2");
        let pid2 = sleeper2.id();
        let tok2 = process_start_token(pid2).unwrap();
        let provisional2 = MachineState {
            pid: pid2,
            worker_start_token: tok2,
            boot_uuid: String::new(),
            incarnation_uuid: String::new(),
            started_unix_ms: now_unix_ms(),
            agent_sock,
            control_sock: machine_dir.join("control.sock"),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            provisional: true,
        };
        write_agent_runtime_markers(&machine_dir, pid2, tok2).unwrap();
        write_atomic_json_file(&machine_dir.join("state.json"), &provisional2, 0o600).unwrap();

        let del = delete_machine(&MachineDeleteOptions {
            root: root.clone(),
            name: "prov1".to_owned(),
            force: true,
            timeout: Duration::from_secs(2),
        })
        .expect("force delete recovers provisionally-started machine");
        assert!(del.deleted);
        assert!(del.forced_stop);
        let _ = sleeper2.wait();
        assert!(!verify_process_alive(pid2, tok2));
        assert!(!machine_dir.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn start_machine_recovers_abandoned_provisional_worker_under_lifecycle_lock() {
        let root = short_temp_dir("hvmm-sigkill");
        let mut req = base_create_req(&root, "rec1");
        req.rootfs = None;
        req.agent = None;
        let _spec = create_machine(&req).unwrap();
        let machine_dir = machine_dir_for(&root, "rec1").unwrap();
        let agent_sock = machine_dir.join("agent.sock");
        let control_sock = machine_dir.join("control.sock");
        drop(UnixListener::bind(&agent_sock).unwrap());

        // Simulate a worker left behind after `hack-vmm start` was SIGKILLed mid-startup:
        // lifecycle lock was released by the kernel, while `state.json` remains provisional.
        let mut abandoned = Command::new("/bin/sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn abandoned provisional worker");
        let pid = abandoned.id();
        let tok = process_start_token(pid).unwrap();
        let provisional = MachineState {
            pid,
            worker_start_token: tok,
            boot_uuid: String::new(),
            incarnation_uuid: String::new(),
            started_unix_ms: now_unix_ms(),
            agent_sock: agent_sock.clone(),
            control_sock,
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            provisional: true,
        };
        write_agent_runtime_markers(&machine_dir, pid, tok).unwrap();
        write_atomic_json_file(&machine_dir.join("state.json"), &provisional, 0o600).unwrap();

        // Subsequent `start_machine` acquires the exclusive lifecycle lock, recovers the
        // abandoned provisional worker + state + sockets, and proceeds past the running check
        // (failing here only because the test fixture has neither --rootfs nor --agent).
        let err = start_machine(&MachineStartOptions {
            boot_agent: None,
            root: root.clone(),
            name: "rec1".to_owned(),
            data_dir: None,
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            timeout: Duration::from_secs(2),
        })
        .expect_err("fixture without rootfs/agent should fail after provisional recovery");
        assert!(
            !err.to_string().contains("machine_running"),
            "abandoned provisional worker must not block start with machine_running: {err}"
        );
        assert!(
            err.to_string().contains("neither --rootfs nor --agent"),
            "unexpected error after provisional recovery: {err}"
        );
        let _ = abandoned.wait();
        assert!(!verify_process_alive(pid, tok));
        assert!(!machine_dir.join("state.json").exists());
        assert!(!machine_dir.join("agent.pid").exists());
        assert!(!agent_sock.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn spawn_detached_worker_verifies_nonzero_token_and_fails_on_early_exit() {
        let dir = short_temp_dir("hvmm-tok");
        let log_path = dir.join("worker.log");

        let mut live_cmd = Command::new("/bin/sleep");
        live_cmd.arg("30");
        let guard = spawn_detached_worker(&mut live_cmd, &log_path).expect("spawn live sleep");
        assert_ne!(
            guard.start_token(),
            0,
            "live detached worker must never have start_token == 0"
        );
        assert!(verify_process_alive(guard.pid(), guard.start_token()));
        let pid = guard.pid();
        let tok = guard.start_token();
        drop(guard);
        assert!(!verify_process_alive(pid, tok));

        // A worker that exits immediately fails token verification instead of returning 0.
        let mut exiting_cmd = Command::new("/bin/sh");
        exiting_cmd.arg("-c").arg("exit 42");
        let res = spawn_detached_worker(&mut exiting_cmd, &log_path);
        match res {
            Err(err) => {
                assert!(
                    err.to_string().contains("exited early")
                        || err.to_string().contains("start token"),
                    "unexpected error for early-exiting worker: {err}"
                );
            }
            Ok(g) => {
                // If the kernel was still alive for the microsecond we probed, its token
                // must still be strictly non-zero.
                assert_ne!(g.start_token(), 0);
            }
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_start_token_live_worker_is_detected_via_socket_lock_and_not_treated_as_dead() {
        let root = short_temp_dir("hvmm-z0");
        let _spec = create_machine(&base_create_req(&root, "z0")).unwrap();
        let machine_dir = machine_dir_for(&root, "z0").unwrap();
        let agent_sock = machine_dir.join("agent.sock");
        let lock_path = machine_dir.join(".agent.sock.lock");

        // Hold an exclusive advisory flock on `.agent.sock.lock` via an independent open
        // file description (matching a live `hack-vmm` worker's `UnixSocketClaim`).
        let lock_holder = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .expect("open .agent.sock.lock");
        // SAFETY: `lock_holder` is a valid open file descriptor owned by this test.
        let lock_rc =
            unsafe { libc::flock(lock_holder.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        assert_eq!(lock_rc, 0, "acquire test flock on .agent.sock.lock");

        let zero_token_state = MachineState {
            pid: std::process::id(),
            worker_start_token: 0,
            boot_uuid: "00000000-0000-4000-8000-000000000909".to_owned(),
            incarnation_uuid: "00000000-0000-4000-8000-000000000910".to_owned(),
            started_unix_ms: now_unix_ms(),
            agent_sock: agent_sock.clone(),
            control_sock: machine_dir.join("control.sock"),
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            provisional: false,
        };
        write_atomic_json_file(&machine_dir.join("state.json"), &zero_token_state, 0o600).unwrap();

        // A live worker whose persisted start_token is 0 must NOT read as dead.
        let st = status_machine(&root, "z0").unwrap();
        assert!(
            st.running,
            "live zero-token worker must report running=true"
        );
        assert_eq!(st.pid, Some(std::process::id()));
        assert_eq!(st.rss_kib, None);

        // `start_machine` refuses to double-launch while the live zero-token worker holds the lock.
        let start_err = start_machine(&MachineStartOptions {
            boot_agent: None,
            root: root.clone(),
            name: "z0".to_owned(),
            data_dir: None,
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            timeout: Duration::from_secs(1),
        })
        .expect_err("start must refuse live zero-token worker");
        assert!(start_err.to_string().contains("machine_running"));

        // `delete_machine` without --force also refuses.
        let del_err = delete_machine(&MachineDeleteOptions {
            root: root.clone(),
            name: "z0".to_owned(),
            force: false,
            timeout: Duration::from_secs(1),
        })
        .expect_err("delete must refuse live zero-token worker");
        assert!(del_err.to_string().contains("machine_running"));

        // `stop_machine` refuses to silently wipe state or issue an unverified kill while held.
        let stop_err = stop_machine(&MachineStopOptions {
            root: root.clone(),
            name: "z0".to_owned(),
            timeout: Duration::from_millis(150),
        })
        .expect_err("stop must fail closed if zero-token worker does not exit gracefully");
        assert!(
            stop_err
                .to_string()
                .contains("without a verified start token")
        );
        assert!(machine_dir.join("state.json").is_file());

        // Once the holder releases `.agent.sock.lock`, status reads stopped and stop cleans up.
        let _inherited = release_test_worker_lock(lock_holder, &agent_sock);
        let st_after = status_machine(&root, "z0").unwrap();
        assert!(!st_after.running);
        let stop_ok = stop_machine(&MachineStopOptions {
            root: root.clone(),
            name: "z0".to_owned(),
            timeout: Duration::from_secs(1),
        })
        .expect("stop cleans up after zero-token worker exits");
        assert!(!stop_ok.was_running);
        assert!(!machine_dir.join("state.json").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn startup_wait_aborts_on_interrupt_and_reaps_worker() {
        let dir = short_temp_dir("hvmm-intr");
        let log_path = dir.join("worker.log");
        let sock_path = dir.join("missing-agent.sock");

        let _interrupt_guard = StartupInterruptGuard::install();
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("30");
        let mut guard = spawn_detached_worker(&mut cmd, &log_path).expect("spawn detached sleep");
        let pid = guard.pid();
        let tok = guard.start_token();
        assert!(verify_process_alive(pid, tok));

        let signaller = thread::spawn(|| {
            thread::sleep(Duration::from_millis(60));
            // SAFETY: `SIGTERM` is intercepted by the installed `StartupInterruptGuard`.
            unsafe {
                let _ = libc::raise(libc::SIGTERM);
            }
        });

        let started = Instant::now();
        let err = with_ready_agent_session(
            &sock_path,
            &mut guard,
            Duration::from_secs(10),
            "machine_start",
            |_session, _facts| Ok(()),
        )
        .expect_err("wait must abort when interrupted");
        signaller.join().unwrap();

        assert!(
            err.to_string().contains("interrupted"),
            "unexpected error: {err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "wait did not abort promptly on interrupt: {:?}",
            started.elapsed()
        );

        drop(guard);
        assert!(!verify_process_alive(pid, tok));
        let _ = fs::remove_dir_all(&dir);
    }

    /// A test-owned process that never outlives its test. Once reaped, its PID can
    /// belong to someone else, so check before the signal.
    struct Sleeper(std::process::Child);

    impl Sleeper {
        fn spawn() -> Self {
            Self(Command::new("/bin/sleep").arg("60").spawn().unwrap())
        }
        fn id(&self) -> (u32, u64) {
            (self.0.id(), process_start_token(self.0.id()).unwrap())
        }
    }

    impl Drop for Sleeper {
        fn drop(&mut self) {
            if matches!(self.0.try_wait(), Ok(None)) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    /// A synthetic machine with files that a wrong removal would lose.
    fn removable_machine(root: &Path, worker: Option<(u32, u64)>) -> PathBuf {
        let mut request = base_create_req(root, "gone1");
        request.data_dir = Some(root.join("data"));
        let _ = create_machine(&request).unwrap();
        let dir = machine_dir_for(root, "gone1").unwrap();
        fs::write(dir.join("private.txt"), b"keep").unwrap();
        fs::write(root.join("data/agent.pid"), b"1\n2\n").unwrap();
        fs::write(root.join("data/agent.protocol"), b"2\n").unwrap();
        if let Some((pid, worker_start_token)) = worker {
            let state = MachineState {
                pid,
                worker_start_token,
                boot_uuid: "00000000-0000-4000-8000-000000000a01".to_owned(),
                incarnation_uuid: "00000000-0000-4000-8000-000000000a02".to_owned(),
                started_unix_ms: 1,
                agent_sock: root.join("data/agent.sock"),
                control_sock: root.join("data/control.sock"),
                libkrun_path: PathBuf::from("/tmp/libkrun.so"),
                provisional: false,
            };
            write_atomic_json_file(&dir.join("state.json"), &state, 0o600).unwrap();
        }
        dir
    }

    fn removal_files(root: &Path) -> Vec<Option<Vec<u8>>> {
        [
            "machines/gone1/machine.json",
            "machines/gone1/state.json",
            "machines/gone1/private.txt",
            "data/agent.pid",
            "data/agent.protocol",
        ]
        .iter()
        .map(|path| fs::read(root.join(path)).ok())
        .collect()
    }

    fn removal(root: &Path, force: bool) -> MachineDeleteOptions {
        MachineDeleteOptions {
            root: root.to_path_buf(),
            name: "gone1".to_owned(),
            force,
            timeout: Duration::from_millis(200),
        }
    }

    #[test]
    fn an_unidentified_worker_never_authorizes_removing_its_machine() {
        // No host can inspect this PID or prove that it is absent.
        let unreadable = (u32::MAX, 7);
        assert_eq!(
            inspect_verified_process_state(unreadable.0, unreadable.1),
            VerifiedProcessState::Unknown
        );
        let mut wrong = Vec::new();
        for force in [false, true] {
            let root = short_temp_dir("hvmm-delu");
            removable_machine(&root, Some(unreadable));
            let before = removal_files(&root);
            let result = delete_machine(&removal(&root, force)).map_err(|err| err.to_string());
            if !matches!(&result, Err(text) if text.contains("could not be identified"))
                || removal_files(&root) != before
            {
                wrong.push(format!("delete force={force}: {result:?}"));
            }
            let _ = fs::remove_dir_all(&root);
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn an_ended_or_replaced_worker_still_lets_its_machine_be_deleted() {
        let ended = Sleeper::spawn().id();
        let other = Sleeper::spawn();
        let (pid, token) = other.id();
        for worker in [None, Some(ended), Some((pid, token + 1))] {
            for force in [false, true] {
                let root = short_temp_dir("hvmm-delg");
                let dir = removable_machine(&root, worker);
                let report = delete_machine(&removal(&root, force)).unwrap();
                assert!(report.deleted && !report.forced_stop && !dir.exists());
                let _ = fs::remove_dir_all(&root);
            }
        }
        assert!(
            verify_process_alive(pid, token),
            "never signal a replacement"
        );
    }

    #[test]
    fn a_live_lock_holder_keeps_the_machine_files_it_uses() {
        let ended = Sleeper::spawn().id();
        let mut wrong = Vec::new();
        for (name, worker) in [
            ("vm.lock", None),
            ("vm.lock", Some(ended)),
            (".agent.sock.lock", None),
            (".agent.sock.lock", Some(ended)),
        ] {
            for force in [false, true] {
                let root = short_temp_dir("hvmm-dell");
                let dir = removable_machine(&root, worker);
                let _listener = UnixListener::bind(root.join("data/agent.sock")).unwrap();
                let holder = DirectoryLock::try_acquire(&root.join("data"), name).unwrap();
                let before = removal_files(&root);
                let result = delete_machine(&removal(&root, force)).map_err(|err| err.to_string());
                if !matches!(&result, Err(text) if text.contains(name))
                    || removal_files(&root) != before
                    || !root.join("data/agent.sock").exists()
                {
                    wrong.push(format!("{name} {worker:?} force={force}: {result:?}"));
                } else {
                    // Unlock the shared description, so a child that another test is
                    // starting cannot keep it locked.
                    // SAFETY: the descriptor belongs to this fixture.
                    unsafe { libc::flock(holder._file.as_raw_fd(), libc::LOCK_UN) };
                    assert!(delete_machine(&removal(&root, force)).unwrap().deleted);
                    assert!(!dir.exists());
                }
                let _ = fs::remove_dir_all(&root);
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_worker_that_is_unconfirmed_after_a_stop_keeps_its_machine() {
        use VerifiedProcessState::{Alive, Unknown};
        for late in [Unknown, Alive] {
            let root = short_temp_dir("hvmm-dels");
            let worker = Sleeper::spawn();
            let (pid, token) = worker.id();
            let dir = removable_machine(&root, Some((pid, token)));
            let before = removal_files(&root);
            // Read the real process until the stop ends it, then lose its identity.
            let inspect = |pid, token| match inspect_verified_process_state(pid, token) {
                VerifiedProcessState::ExitedOrReplaced => late,
                state => state,
            };
            let refused = delete_machine(&removal(&root, false)).unwrap_err();
            assert!(refused.to_string().contains("machine_running"));
            assert!(verify_process_alive(pid, token));
            let forced = delete_machine_with(&removal(&root, true), inspect);
            let text = forced.unwrap_err().to_string();
            assert!(text.contains("could not be confirmed exited"), "{text}");
            assert!(!verify_process_alive(pid, token), "the stop itself ran");
            assert_eq!(removal_files(&root), before, "{late:?}");
            // The kept record still allows the removal once the worker is known gone.
            assert!(delete_machine(&removal(&root, true)).unwrap().deleted);
            assert!(!dir.exists());
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn a_forced_delete_stops_its_own_live_worker() {
        let root = short_temp_dir("hvmm-delf");
        let worker = Sleeper::spawn();
        let (pid, token) = worker.id();
        let dir = removable_machine(&root, Some((pid, token)));
        let report = delete_machine(&removal(&root, true)).unwrap();
        assert!(report.forced_stop && !dir.exists());
        assert!(!verify_process_alive(pid, token));
        let _ = fs::remove_dir_all(&root);
    }

    /// The PID can be hidden, absent, reused or a zombie. Injected answers cover the
    /// cases that need another user's process.
    #[test]
    fn only_a_known_ending_lets_a_hidden_worker_go() {
        use ProcessTokenProbe::{Running, Unavailable, ZombieOrDead};
        let denied = || Err(io::Error::from_raw_os_error(libc::EPERM));
        let present: fn() -> io::Result<bool> = || Ok(true);
        for (token, exists, gone) in [
            (Unavailable, denied as fn() -> io::Result<bool>, false),
            (Unavailable, present, false),
            (Unavailable, || Ok(false), true),
            (Running(8), present, true),
            (ZombieOrDead, present, true),
        ] {
            let inspect = |pid, recorded| {
                inspect_verified_process_state_from_probe(pid, recorded, |_| exists(), |_| token)
            };
            for force in [false, true] {
                let root = short_temp_dir("hvmm-delh");
                let dir = removable_machine(&root, Some((4242, 7)));
                let before = removal_files(&root);
                let result = delete_machine_with(&removal(&root, force), inspect);
                assert_eq!(result.is_ok(), gone, "{token:?} force={force} {result:?}");
                assert_eq!(dir.exists(), !gone);
                if !gone {
                    assert_eq!(removal_files(&root), before);
                }
                let _ = fs::remove_dir_all(&root);
            }
            // A stop keeps each host's rule for the PID, and a held lock overrides it.
            for (hides_users, locked) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                let root = short_temp_dir("hvmm-delh");
                let dir = removable_machine(&root, Some((4242, 7)));
                let _listener = UnixListener::bind(root.join("data/agent.sock")).unwrap();
                let before = removal_files(&root);
                let lock = locked
                    .then(|| DirectoryLock::try_acquire(&root.join("data"), "vm.lock").unwrap());
                let spec = load_machine_spec(&dir).unwrap();
                let wait = Duration::from_millis(100);
                let result = stop_machine_with(&dir, &spec, wait, hides_users, inspect);
                let stops = !locked && (gone || hides_users);
                assert_eq!(result.is_ok(), stops, "{token:?} {hides_users} {locked}");
                assert_eq!(dir.join("state.json").exists(), !stops);
                assert_eq!(root.join("data/agent.sock").exists(), !stops);
                if !stops {
                    assert_eq!(removal_files(&root), before);
                }
                drop(lock);
                let _ = fs::remove_dir_all(&root);
            }
        }
    }

    #[test]
    fn a_stop_keeps_everything_while_another_process_holds_a_lock() {
        for name in ["vm.lock", ".agent.sock.lock"] {
            // No record, an ended worker, and a live one that the stop itself ends.
            for case in ["none", "ended", "live"] {
                let root = short_temp_dir("hvmm-stpl");
                let worker = Sleeper::spawn();
                let recorded = match case {
                    "none" => None,
                    "ended" => Some(Sleeper::spawn().id()),
                    _ => Some(worker.id()),
                };
                let dir = removable_machine(&root, recorded);
                let _listener = UnixListener::bind(root.join("data/agent.sock")).unwrap();
                let _holder = DirectoryLock::try_acquire(&root.join("data"), name).unwrap();
                let before = removal_files(&root);
                let stopped = stop_machine(&MachineStopOptions {
                    root: root.clone(),
                    name: "gone1".to_owned(),
                    timeout: Duration::from_millis(100),
                });
                let deleted = delete_machine(&removal(&root, true));
                for error in [stopped.unwrap_err(), deleted.unwrap_err()] {
                    assert!(error.to_string().contains(name), "{case}: {error}");
                }
                assert_eq!(removal_files(&root), before, "{name} {case}");
                assert!(dir.exists() && root.join("data/agent.sock").exists());
                let _ = fs::remove_dir_all(&root);
            }
        }
    }

    #[test]
    fn a_start_never_leaves_a_worker_behind_in_the_previous_directory() {
        for (label, holder) in [
            ("held", true),
            ("idle", false),
            ("alias", false),
            ("taken", false),
            ("managed", false),
        ] {
            let root = short_temp_dir("hvmm-prev");
            let dir = removable_machine(&root, None);
            let next = root.join("next");
            if label == "alias" {
                std::os::unix::fs::symlink(root.join("data"), &next).unwrap();
            }
            if label == "taken" {
                fs::remove_dir_all(root.join("data")).unwrap();
                fs::write(root.join("data"), b"not a directory").unwrap();
            }
            // The runtime proved its real directory idle. Whatever its old alias
            // reaches now, here a directory in use, does not matter.
            let managed = label == "managed";
            let _holder = (holder || managed)
                .then(|| DirectoryLock::try_acquire(&root.join("data"), "vm.lock").unwrap());
            let record = fs::read(dir.join("machine.json")).unwrap();
            let boot_agent = managed.then(|| BootAgent {
                path: root.join("no-agent"),
                sha256: "0".repeat(64),
                machine_sha256: crate::initramfs::sha256_hex(&record),
            });
            let before = removal_files(&root);
            let error = start_machine(&MachineStartOptions {
                boot_agent,
                root: root.clone(),
                name: "gone1".to_owned(),
                data_dir: Some(next.clone()),
                libkrun_path: PathBuf::from("/tmp/none.so"),
                timeout: Duration::from_millis(200),
            })
            .unwrap_err()
            .to_string();
            // An idle start goes on and only then misses the synthetic root filesystem.
            assert_eq!(
                error.contains("still has a live process"),
                holder,
                "{error}"
            );
            assert!(holder || !error.contains("lock"), "{label}: {error}");
            let spec = load_machine_spec(&dir).unwrap();
            assert_eq!(spec.data_dir == Some(next), !holder, "{label}");
            if holder {
                assert_eq!(removal_files(&root), before);
                assert!(delete_machine(&removal(&root, true)).is_err() && dir.exists());
            }
            let _ = fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn a_guest_that_contradicts_the_record_is_never_shut_down() {
        for (last, recorded) in [("f", false), ("a", true)] {
            for (timed, force_delete) in
                [(false, false), (false, true), (true, false), (true, true)]
            {
                let root = short_temp_dir("hvmm-zgst");
                let worker = Sleeper::spawn();
                let (pid, token) = worker.id();
                let dir = removable_machine(&root, Some((pid, if timed { token } else { 0 })));
                let sock = root.join("data/agent.sock");
                let listener = UnixListener::bind(&sock).unwrap();
                // The guest's own worker, which is not the recorded process.
                let _holder =
                    DirectoryLock::try_acquire(&root.join("data"), ".agent.sock.lock").unwrap();
                let agent = Arc::new(Agent::new(
                    format!("00000000-0000-4000-8000-000000000{last}01"),
                    format!("00000000-0000-4000-8000-000000000{last}02"),
                    "6.18.60".to_owned(),
                    Arc::new(FakeSystem::new(&root)),
                ));
                let server = Arc::clone(&agent);
                let served = thread::spawn(move || serve_listener(listener, server));
                let before = removal_files(&root);
                let refused = if force_delete {
                    delete_machine(&removal(&root, true)).unwrap_err()
                } else {
                    stop_machine(&MachineStopOptions {
                        root: root.clone(),
                        name: "gone1".to_owned(),
                        timeout: Duration::from_millis(200),
                    })
                    .unwrap_err()
                };
                let asked = agent.is_shutting_down();
                agent.trigger_shutdown();
                served.join().unwrap().unwrap();
                // Only a verified worker may be signalled. The fixture keeps the socket
                // lock, so every case is refused in the end.
                assert_eq!(verify_process_alive(pid, token), !timed);
                let reason = if timed {
                    "still has a live process"
                } else {
                    "without a verified start token"
                };
                assert!(refused.to_string().contains(reason), "{refused}");
                assert_eq!(asked, recorded, "guest {last} timed={timed}");
                assert_eq!(removal_files(&root), before);
                assert!(dir.exists());
                let _ = fs::remove_dir_all(&root);
            }
        }
    }

    #[test]
    fn delete_machine_serializes_through_removal_with_parent_lock() {
        let root = short_temp_dir("hvmm-delrace");
        let _spec = create_machine(&base_create_req(&root, "race1")).unwrap();
        let machine_dir = machine_dir_for(&root, "race1").unwrap();
        assert!(root.join(".machine-locks").join("race1.lock").is_file());
        assert!(!machine_dir.join(".machine.lock").exists());

        // Hold the stable parent-level lifecycle lock and confirm concurrent delete blocks
        // until the lock is released, and a waiting start/update sees the removed machine.
        let lock = acquire_machine_lifecycle_lock(&root, "race1").unwrap();
        let del_done = Arc::new(AtomicBool::new(false));
        let del_done_t = Arc::clone(&del_done);
        let root_del = root.clone();
        let del_thread = thread::spawn(move || {
            let res = delete_machine(&MachineDeleteOptions {
                root: root_del,
                name: "race1".to_owned(),
                force: false,
                timeout: Duration::from_secs(2),
            });
            del_done_t.store(true, Ordering::SeqCst);
            res
        });

        thread::sleep(Duration::from_millis(80));
        assert!(
            !del_done.load(Ordering::SeqCst),
            "delete_machine must wait for parent lifecycle lock"
        );
        assert!(machine_dir.exists());

        // Release parent lock so deletion proceeds through `remove_dir_all`.
        drop(lock);
        let del_res = del_thread.join().unwrap().expect("delete succeeds");
        assert!(del_res.deleted);
        assert!(!machine_dir.exists());

        // Subsequent start/update/delete cleanly observe the deleted machine.
        let start_err = start_machine(&MachineStartOptions {
            boot_agent: None,
            root: root.clone(),
            name: "race1".to_owned(),
            data_dir: None,
            libkrun_path: PathBuf::from("/tmp/libkrun.dylib"),
            timeout: Duration::from_secs(1),
        })
        .expect_err("start after delete must fail");
        assert!(start_err.to_string().contains("does not exist"));

        let upd_err = update_machine(&MachineUpdateOptions {
            root: root.clone(),
            name: "race1".to_owned(),
            rosetta: Some(true),
        })
        .expect_err("update after delete must fail");
        assert!(upd_err.to_string().contains("does not exist"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn build_vm_config_sets_guest_nofile_rlimit_and_readonly_share_tags() {
        let root = short_temp_dir("hvm-ro");
        let rw_dir = root.join("rw");
        let ro_dir = root.join("ro");
        let rootfs = root.join("rootfs");
        fs::create_dir_all(&rw_dir).unwrap();
        fs::create_dir_all(&ro_dir).unwrap();
        fs::create_dir_all(&rootfs).unwrap();

        let mut req = base_create_req(&root, "rlimit-ro");
        req.rootfs = Some(rootfs.clone());
        req.rosetta = false;
        req.volumes = vec![
            VolumeArg {
                host_path: rw_dir,
                guest_path: "/workspace".to_owned(),
                readonly: false,
            },
            VolumeArg {
                host_path: ro_dir,
                guest_path: "/certs".to_owned(),
                readonly: true,
            },
        ];
        let spec = create_machine(&req).unwrap();
        let ro_tag = spec
            .volumes
            .iter()
            .find(|v| v.readonly)
            .map(|v| v.tag.clone())
            .expect("readonly volume tag assigned");
        let machine_dir = root.join("machines/rlimit-ro");
        let vm_cfg = build_vm_config(&spec, &machine_dir, &rootfs).expect("build_vm_config");

        assert_eq!(
            vm_cfg.agent_launch.rlimits,
            vec![DEFAULT_GUEST_NOFILE_RLIMIT.to_owned()]
        );
        assert_eq!(vm_cfg.read_only_share_tags, vec![ro_tag.clone()]);

        // When rosetta is enabled and present on the host, its share is also marked read-only.
        let mut rosetta_spec = spec;
        rosetta_spec.rosetta = true;
        let rosetta_cfg =
            build_vm_config(&rosetta_spec, &machine_dir, &rootfs).expect("build_vm_config rosetta");
        if rosetta_cfg.shares.iter().any(|s| s.tag == "rosetta") {
            assert_eq!(
                rosetta_cfg.read_only_share_tags,
                vec![ro_tag, "rosetta".to_owned()]
            );
        } else {
            assert_eq!(rosetta_cfg.read_only_share_tags, vec![ro_tag]);
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ensure_worker_metadata_markers_seeds_missing_and_skips_existing() {
        use std::os::unix::fs::MetadataExt;

        let root = short_temp_dir("hvm-meta");
        let req = base_create_req(&root, "meta1");
        let spec = create_machine(&req).unwrap();
        let data_dir = root.join("fresh-data");
        fs::create_dir_all(&data_dir).unwrap();

        ensure_worker_metadata_markers(&data_dir, &spec).expect("seed missing markers");
        let name_path = data_dir.join("name");
        let cfg_path = data_dir.join("agent.config.json");
        assert!(name_path.is_file());
        assert!(cfg_path.is_file());

        let name_ino_before = fs::metadata(&name_path).unwrap().ino();
        let cfg_ino_before = fs::metadata(&cfg_path).unwrap().ino();

        // Second call must be a no-op (no atomic temp+rename replacing the inode).
        ensure_worker_metadata_markers(&data_dir, &spec).expect("skip existing markers");
        assert_eq!(fs::metadata(&name_path).unwrap().ino(), name_ino_before);
        assert_eq!(fs::metadata(&cfg_path).unwrap().ino(), cfg_ino_before);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn machine_network_modes_fail_closed_on_empty_or_mismatched_allowlists() {
        let root = short_temp_dir("hvmm-netmode");

        // 1. ApprovedHosts with neither allow_hosts nor allow_cidrs must be rejected.
        let mut empty_approved = base_create_req(&root, "empty-approved");
        empty_approved.net_mode = NetworkMode::ApprovedHosts;
        empty_approved.allow_hosts.clear();
        empty_approved.allow_cidrs.clear();
        let err = create_machine(&empty_approved)
            .expect_err("approved-hosts without allowlists must fail");
        assert!(matches!(
            err,
            VmmError::InvalidInput {
                field: "allow_hosts",
                ..
            }
        ));

        // 2. HostGateway without allow_cidrs must be rejected.
        let mut empty_gw = base_create_req(&root, "empty-gw");
        empty_gw.net_mode = NetworkMode::HostGateway;
        empty_gw.allow_hosts.clear();
        empty_gw.allow_cidrs.clear();
        let err =
            create_machine(&empty_gw).expect_err("host-gateway without allow_cidrs must fail");
        assert!(matches!(
            err,
            VmmError::InvalidInput {
                field: "allow_cidrs",
                ..
            }
        ));

        // 3. Isolated or Internet with allow_cidrs/allow_hosts must be rejected so no ignored policy is persisted.
        let mut isolated_with_cidr = base_create_req(&root, "iso-cidr");
        isolated_with_cidr.net_mode = NetworkMode::Isolated;
        isolated_with_cidr.allow_hosts.clear();
        isolated_with_cidr.allow_cidrs = vec!["100.96.0.1/32".to_owned()];
        assert!(matches!(
            create_machine(&isolated_with_cidr),
            Err(VmmError::InvalidInput {
                field: "net_mode",
                ..
            })
        ));

        let mut internet_with_host = base_create_req(&root, "inet-host");
        internet_with_host.net_mode = NetworkMode::Internet;
        internet_with_host.allow_hosts = vec!["example.com".to_owned()];
        internet_with_host.allow_cidrs.clear();
        assert!(matches!(
            create_machine(&internet_with_host),
            Err(VmmError::InvalidInput {
                field: "net_mode",
                ..
            })
        ));

        // 4. Valid HostGateway produces an enforced egress_policy and fails closed if libkrun lacks krun_set_egress_policy.
        let mut valid_gw = base_create_req(&root, "valid-gw");
        valid_gw.net_mode = NetworkMode::HostGateway;
        valid_gw.allow_hosts.clear();
        valid_gw.allow_cidrs = vec!["100.96.0.1/32".to_owned()];
        let gw_spec = create_machine(&valid_gw).expect("valid host-gateway creates cleanly");
        let gw_dir = machine_dir_for(&root, "valid-gw").unwrap();
        let vm_cfg = build_vm_config(&gw_spec, &gw_dir, Path::new("/tmp/rootfs"))
            .expect("build_vm_config succeeds");
        assert_eq!(vm_cfg.tsi_features, KRUN_TSI_HIJACK_INET);
        assert!(vm_cfg.egress_policy.is_some());

        let api = crate::krun::MockKrunApi::new();
        api.disable_optional_symbol("krun_set_egress_policy");
        let err = crate::config::VmmLauncher::new()
            .configure(&api, &vm_cfg)
            .expect_err("must fail closed without krun_set_egress_policy");
        assert!(err.to_string().contains("krun_set_egress_policy"));
        assert!(api.live_contexts().is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn write_atomic_bytes_file_if_changed_skips_identical_writes_and_replaces_symlinks_or_diffs() {
        use std::os::unix::fs::MetadataExt;

        let root = short_temp_dir("hvm-wac");
        let target = root.join("marker.txt");

        write_atomic_bytes_file_if_changed(&target, b"hello\n", 0o600).unwrap();
        let meta1 = fs::symlink_metadata(&target).unwrap();
        assert_eq!(meta1.permissions().mode() & 0o777, 0o600);

        // Identical bytes + mode skips temp file creation & rename, preserving inode.
        write_atomic_bytes_file_if_changed(&target, b"hello\n", 0o600).unwrap();
        let meta2 = fs::symlink_metadata(&target).unwrap();
        assert_eq!(meta1.ino(), meta2.ino());

        // Different mode triggers an atomic rewrite.
        write_atomic_bytes_file_if_changed(&target, b"hello\n", 0o640).unwrap();
        let meta3 = fs::symlink_metadata(&target).unwrap();
        assert_eq!(meta3.permissions().mode() & 0o777, 0o640);

        // Different bytes trigger an atomic rewrite.
        write_atomic_bytes_file_if_changed(&target, b"world\n", 0o640).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"world\n");

        // Symlink target is never trusted as matching and is replaced with a regular file.
        let decoy = root.join("decoy.txt");
        fs::write(&decoy, b"world\n").unwrap();
        fs::remove_file(&target).unwrap();
        std::os::unix::fs::symlink(&decoy, &target).unwrap();
        write_atomic_bytes_file_if_changed(&target, b"world\n", 0o600).unwrap();
        let meta4 = fs::symlink_metadata(&target).unwrap();
        assert!(meta4.file_type().is_file());
        assert!(!meta4.file_type().is_symlink());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pinned_boot_stages_current_agent_only_for_an_absent_worker() {
        use crate::initramfs::sha256_hex;
        use std::os::unix::fs::MetadataExt;
        let root = short_temp_dir("hvm-pin");
        let mut req = base_create_req(&root, "upgrade");
        let old = root.join("old");
        let agent = root.join("new");
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(&old, b"old agent").unwrap();
        fs::write(&agent, b"current agent").unwrap();
        fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).unwrap();
        req.agent = Some(old.clone());
        req.rootfs = Some(source);
        let disk = root.join("storage.raw");
        fs::write(&disk, b"retained row").unwrap();
        let inode = disk.metadata().unwrap().ino();
        req.storage_disk = Some(disk.clone());
        let spec = create_machine(&req).unwrap();
        let dir = machine_dir_for(&root, "upgrade").unwrap();
        let record = dir.join("machine.json");
        let before = fs::read(&record).unwrap();
        let init = prepare_machine_rootfs(&dir, &spec, Some("tok-abc"))
            .unwrap()
            .join("init");
        assert_eq!(fs::read(&init).unwrap(), b"old agent");
        let boot = BootAgent {
            path: agent.clone(),
            sha256: sha256_hex(b"current agent"),
            machine_sha256: sha256_hex(&before),
        };
        let options = MachineStartOptions {
            root: root.clone(),
            name: req.name.clone(),
            libkrun_path: root.join("unused"),
            data_dir: None,
            timeout: Duration::from_secs(1),
            boot_agent: Some(boot.clone()),
        };
        // Even without state.json a current vm.lock owner prevents replacement.
        let lease = DirectoryLock::try_acquire(&dir, "vm.lock").unwrap();
        assert!(start_machine(&options).is_err());
        assert_eq!(fs::read(&init).unwrap(), b"old agent");
        drop(lease);
        fs::write(&record, [before.as_slice(), b" "].concat()).unwrap();
        assert!(
            start_machine(&options)
                .unwrap_err()
                .to_string()
                .contains("record changed")
        );
        fs::write(&record, &before).unwrap();
        fs::write(&agent, b"changed").unwrap();
        assert!(
            start_machine(&options)
                .unwrap_err()
                .to_string()
                .contains("digest mismatch")
        );
        assert_eq!(fs::read(&init).unwrap(), b"old agent");
        fs::write(&agent, b"current agent").unwrap();
        // Exercise the real staging boundary twice, without spawning a VM.
        for _ in 0..2 {
            let saved = load_start_spec(&dir, Some(&boot)).unwrap();
            assert_eq!(saved, spec);
            let (_, retired) = prepare_machine_rootfs_with_deferred_cleanup(
                &dir,
                &saved,
                Some("tok-abc"),
                Some(&boot),
            )
            .unwrap();
            assert!(retired.is_some());
            assert_eq!(fs::read(&init).unwrap(), b"current agent");
            // A stopped rollback to next.38 reloads the durable spec and
            // stages its agent without any knowledge of the boot override.
            let rollback = load_machine_spec(&dir).unwrap();
            prepare_machine_rootfs(&dir, &rollback, Some("tok-abc")).unwrap();
            assert_eq!(fs::read(&init).unwrap(), b"old agent");
            assert_eq!(fs::read(&record).unwrap(), before);
            assert_eq!(disk.metadata().unwrap().ino(), inode);
            assert_eq!(fs::read(&disk).unwrap(), b"retained row");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prepare_machine_rootfs_with_deferred_cleanup_returns_retired_dir_and_preserves_symlinks() {
        let root = short_temp_dir("hvm-rfd");
        let src_rootfs = root.join("src-rootfs");
        fs::create_dir_all(src_rootfs.join("etc")).unwrap();
        fs::write(src_rootfs.join("etc/marker"), b"clean\n").unwrap();
        std::os::unix::fs::symlink("/sbin/init", src_rootfs.join("init")).unwrap();
        std::os::unix::fs::symlink("marker", src_rootfs.join("etc/marker-link")).unwrap();

        let fake_agent = root.join("hack-vm-agent");
        fs::write(&fake_agent, b"\x7fELFfake-agent").unwrap();

        let machine_dir = root.join("machine");
        fs::create_dir_all(&machine_dir).unwrap();
        let mut req = base_create_req(&root, "rfd1");
        req.rootfs = Some(src_rootfs.clone());
        req.agent = Some(fake_agent);
        let spec = create_machine(&req).unwrap();

        // First boot has no prior staged rootfs to retire.
        let (staged1, retired1) =
            prepare_machine_rootfs_with_deferred_cleanup(&machine_dir, &spec, Some("tok-1"), None)
                .unwrap();
        assert_eq!(staged1, machine_dir.join("rootfs"));
        assert!(retired1.is_none());
        assert!(
            fs::symlink_metadata(staged1.join("etc/marker-link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        fs::write(staged1.join("etc/boot1-dirty"), b"dirty").unwrap();

        // Second boot swaps in a clean clone and returns the retired path for parallel cleanup.
        let (staged2, retired2) =
            prepare_machine_rootfs_with_deferred_cleanup(&machine_dir, &spec, Some("tok-1"), None)
                .unwrap();
        let retired_dir = retired2.expect("second boot returns retired rootfs directory");
        assert_eq!(staged2, machine_dir.join("rootfs"));
        assert!(!staged2.join("etc/boot1-dirty").exists());
        assert!(retired_dir.join("etc/boot1-dirty").is_file());
        assert!(
            fs::symlink_metadata(staged2.join("etc/marker-link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let unrelated = machine_dir.join(".rootfs.old.1.backup");
        fs::create_dir(&unrelated).unwrap();
        let link = machine_dir.join(".rootfs.old.123.456");
        std::os::unix::fs::symlink(&src_rootfs, &link).unwrap();
        let (_, next_retired) =
            prepare_machine_rootfs_with_deferred_cleanup(&machine_dir, &spec, Some("tok-1"), None)
                .unwrap();
        assert!(!retired_dir.exists());
        assert!(next_retired.unwrap().is_dir());
        assert!(unrelated.is_dir());
        assert!(link.is_symlink());
        assert!(src_rootfs.join("etc/marker").is_file());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn idle_reclaim_monitor_refuses_provider_machines_during_start_and_afterward() {
        let root = short_temp_dir("hvm-idle");
        let mut spec = create_machine(&base_create_req(&root, "idle")).unwrap();
        let socket = root.join("agent.sock");
        let policy = IdleReclaimPolicy::from_values(Some("1"), Some("2"), Some("1"));
        let start = acquire_machine_lifecycle_lock(&root, "idle").unwrap();
        assert!(spawn_idle_reclaim_monitor(&spec, socket.clone(), policy).is_none());
        drop(start);
        assert!(spawn_idle_reclaim_monitor(&spec, socket.clone(), policy).is_none());
        spec.labels.remove(OWNER_TOKEN_LABEL);
        assert!(spawn_idle_reclaim_monitor(&spec, socket.clone(), None).is_none());
        assert!(spawn_idle_reclaim_monitor(&spec, socket, policy).is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn idle_reclaim_policy_parses_balloon_and_idle_env_controls() {
        assert_eq!(IdleReclaimPolicy::from_values(None, None, None), None);
        assert_eq!(
            IdleReclaimPolicy::from_values(Some("0"), Some("2"), None),
            None
        );
        assert_eq!(
            IdleReclaimPolicy::from_values(Some("false"), Some("2"), Some("10")),
            None
        );
        assert_eq!(
            IdleReclaimPolicy::from_values(Some("1"), Some("0"), None),
            None
        );
        assert_eq!(
            IdleReclaimPolicy::from_values(Some("1"), Some("2"), Some("0")),
            None
        );

        let default_two_min =
            IdleReclaimPolicy::from_values(Some("1"), Some("2"), None).expect("enabled");
        assert_eq!(default_two_min.quiet_duration, Duration::from_secs(120));
        assert_eq!(default_two_min.poll_interval, Duration::from_secs(10));

        let custom_secs =
            IdleReclaimPolicy::from_values(Some("1"), Some("2"), Some("5")).expect("override");
        assert_eq!(custom_secs.quiet_duration, Duration::from_secs(5));
        assert_eq!(custom_secs.poll_interval, Duration::from_secs(5));
    }

    #[test]
    fn idle_reclaim_tracker_debounces_resets_on_activity_and_rearms_after_trim() {
        let mut tracker = IdleReclaimTracker::new(Duration::from_secs(30));

        // 2 quiet windows (2% CPU) accumulate 20 s — not due yet.
        assert!(!tracker.observe_window(Duration::from_secs(10), Duration::from_millis(200)));
        assert!(!tracker.observe_window(Duration::from_secs(10), Duration::from_millis(200)));

        // Active burst (20% CPU) resets the quiet timer so active workloads keep page cache.
        assert!(!tracker.observe_window(Duration::from_secs(10), Duration::from_secs(2)));

        // 3 consecutive quiet windows reach 30 s and fire once.
        assert!(!tracker.observe_window(Duration::from_secs(10), Duration::from_millis(100)));
        assert!(!tracker.observe_window(Duration::from_secs(10), Duration::from_millis(100)));
        assert!(tracker.observe_window(Duration::from_secs(10), Duration::from_millis(100)));
        tracker.mark_trimmed();

        // While staying quiet, never fires again.
        for _ in 0..5 {
            assert!(!tracker.observe_window(Duration::from_secs(10), Duration::from_millis(50)));
        }

        // Renewed workload (>= 10% CPU) re-arms, then 3 quiet windows fire again.
        assert!(!tracker.observe_window(Duration::from_secs(10), Duration::from_millis(1500)));
        assert!(!tracker.observe_window(Duration::from_secs(10), Duration::from_millis(100)));
        assert!(!tracker.observe_window(Duration::from_secs(10), Duration::from_millis(100)));
        assert!(tracker.observe_window(Duration::from_secs(10), Duration::from_millis(100)));
    }

    #[test]
    fn try_reclaim_idle_guest_memory_skips_low_cache_and_reclaims_high_cache_over_agent_socket() {
        let root = short_temp_dir("hvm-irc");
        let proc_root = root.join("proc");
        fs::create_dir_all(proc_root.join("sys/vm")).unwrap();
        let drop_caches = proc_root.join("sys/vm/drop_caches");
        let compact_memory = proc_root.join("sys/vm/compact_memory");
        fs::write(&drop_caches, "").unwrap();
        fs::write(&compact_memory, "").unwrap();

        // Start with low cache (16 MiB cached + 4 MiB reclaimable < 64 MiB threshold).
        fs::write(
            proc_root.join("meminfo"),
            "MemTotal:       4194304 kB\nMemFree:        3500000 kB\nMemAvailable:   3600000 kB\nBuffers:          1024 kB\nCached:          16384 kB\nSReclaimable:     4096 kB\n",
        )
        .unwrap();

        let sock_path = root.join("agent.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        let sys_proc = proc_root.clone();
        let server = thread::spawn(move || {
            let agent = Arc::new(Agent::new(
                "00000000-0000-4000-8000-000000000201".to_owned(),
                "00000000-0000-4000-8000-000000000202".to_owned(),
                "6.18.60".to_owned(),
                Arc::new(FakeSystem {
                    proc_root: sys_proc,
                }),
            ));
            let _ = serve_listener(listener, agent);
        });

        let first = try_reclaim_idle_guest_memory(&sock_path, Duration::from_secs(2))
            .expect("low-cache check succeeds");
        assert!(!first, "should skip reclaim when cache is below 64 MiB");
        assert_eq!(fs::read_to_string(&drop_caches).unwrap(), "");
        assert_eq!(fs::read_to_string(&compact_memory).unwrap(), "");

        // Raise guest cache to 1.2 GiB with non-zero PSI pressure -> must skip to preserve headroom.
        fs::create_dir_all(proc_root.join("pressure")).unwrap();
        fs::write(
            proc_root.join("meminfo"),
            "MemTotal:       4194304 kB\nMemFree:         500000 kB\nMemAvailable:   2000000 kB\nBuffers:          8192 kB\nCached:        1200000 kB\nSReclaimable:   100000 kB\n",
        )
        .unwrap();
        fs::write(
            proc_root.join("pressure/memory"),
            "some avg10=1.25 avg60=0.00 avg300=0.00 total=10\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
        )
        .unwrap();
        let under_pressure = try_reclaim_idle_guest_memory(&sock_path, Duration::from_secs(2))
            .expect("psi-gated check succeeds");
        assert!(
            !under_pressure,
            "should skip reclaim when guest memory PSI is non-zero"
        );
        assert_eq!(fs::read_to_string(&drop_caches).unwrap(), "");
        assert_eq!(fs::read_to_string(&compact_memory).unwrap(), "");

        // Clear guest memory PSI -> should run MemoryReclaim (drop_caches=3 + compact=1).
        fs::write(
            proc_root.join("pressure/memory"),
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=10\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
        )
        .unwrap();

        let second = try_reclaim_idle_guest_memory(&sock_path, Duration::from_secs(2))
            .expect("high-cache reclaim succeeds");
        assert!(
            second,
            "should execute reclaim when cache >= 64 MiB and PSI is zero"
        );
        assert_eq!(fs::read_to_string(&drop_caches).unwrap(), "3\n");
        assert_eq!(fs::read_to_string(&compact_memory).unwrap(), "1\n");

        let stop_stream = UnixStream::connect(&sock_path).unwrap();
        let mut stop_session = Session::ready(&stop_stream, Duration::from_secs(2)).unwrap();
        let _ = stop_session.shutdown(false);
        drop(stop_stream);
        server.join().unwrap();
        let _ = fs::remove_dir_all(&root);
    }
}
