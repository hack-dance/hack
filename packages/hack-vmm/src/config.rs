//! Typed elastic small-start VM configuration, strict validation, and RAII
//! context configuration launcher.
//!
//! # Invariants
//!
//! - Validation runs completely before any `libkrun` context is allocated.
//! - [`VmmLauncher::configure`] performs **zero** pre-boot filesystem tree
//!   walks on VirtioFS share paths: it validates path strings and registers
//!   each share directly via `krun_add_virtiofs`.
//! - If any `krun_*` configuration call fails after `krun_create_ctx`, an
//!   internal RAII guard immediately calls `krun_free_ctx` before returning
//!   the error so no context ID leaks.

use crate::{
    VmmError,
    krun::{AbiInspection, DiskFormat, KRUN_TSI_HIJACK_INET, KernelFormat, KrunApi, to_c_string},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

/// Default small-start vCPU count.
pub const DEFAULT_INITIAL_VCPUS: u8 = 2;
/// Default maximum elastic vCPU ceiling.
pub const DEFAULT_MAX_VCPUS: u8 = 4;
/// Default small-start guest memory allocation in MiB.
pub const DEFAULT_INITIAL_MEMORY_MIB: u32 = 2048;
/// Default maximum elastic guest memory ceiling in MiB.
pub const DEFAULT_MAX_MEMORY_MIB: u32 = 6144;
/// Minimum allowed guest memory in MiB.
pub const MIN_MEMORY_MIB: u32 = 128;
/// Default clean process umask applied for VirtioFS and socket creation (`0o077`).
pub const DEFAULT_SHARE_UMASK: u32 = 0o077;
/// Maximum byte length of a Unix domain socket path on macOS
/// (`sizeof(sockaddr_un.sun_path) - 1 == 103`).
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 103;
/// Default PID 1 guest agent path inside the microVM.
pub const DEFAULT_AGENT_EXEC_PATH: &str = "/sbin/hack-vm-agent";
/// Default guest working directory.
pub const DEFAULT_GUEST_WORKDIR: &str = "/";
/// Recommended kernel command line fragment for arm64 16 KiB page kernels.
pub const ARM64_16K_DEFAULT_CMDLINE: &str =
    "console=hvc0 reboot=k panic=1 quiet init=/sbin/hack-vm-agent";
/// VirtioFS mount tag used by `libkrun` builds without `krun_set_root` to mount
/// a host directory as the Linux root filesystem (`rootfstype=virtiofs`).
pub const KRUN_VIRTIOFS_ROOT_TAG: &str = "/dev/root";

/// Hard upper bounds on untrusted config collections to keep allocation bounded.
pub const MAX_DISKS: usize = 32;
pub const MAX_SHARES: usize = 64;
pub const MAX_VSOCK_BRIDGES: usize = 64;
pub const MAX_PORT_MAPS: usize = 256;
pub const MAX_AGENT_ARGS: usize = 128;
pub const MAX_AGENT_ENV: usize = 256;
pub const MAX_RLIMITS: usize = 32;
pub const MAX_CMDLINE_BYTES: usize = 4096;
pub const MAX_KRUN_LOG_LEVEL: u32 = 5;

fn default_initial_vcpus() -> u8 {
    DEFAULT_INITIAL_VCPUS
}

fn default_max_vcpus() -> u8 {
    DEFAULT_MAX_VCPUS
}

fn default_initial_memory_mib() -> u32 {
    DEFAULT_INITIAL_MEMORY_MIB
}

fn default_max_memory_mib() -> u32 {
    DEFAULT_MAX_MEMORY_MIB
}

fn default_share_umask() -> u32 {
    DEFAULT_SHARE_UMASK
}

fn default_kernel_format() -> KernelFormat {
    KernelFormat::Raw
}

fn default_agent_exec_path() -> String {
    DEFAULT_AGENT_EXEC_PATH.to_owned()
}

fn default_guest_workdir() -> String {
    DEFAULT_GUEST_WORKDIR.to_owned()
}

/// External Linux kernel, initramfs, and command line specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelSpec {
    /// Host path to the Linux kernel image (e.g. 16 KiB arm64 `Image`).
    pub path: PathBuf,
    /// Binary format passed to `krun_set_kernel`.
    #[serde(default = "default_kernel_format")]
    pub format: KernelFormat,
    /// Optional host path to an initramfs archive.
    #[serde(default)]
    pub initramfs: Option<PathBuf>,
    /// Optional kernel command line string.
    #[serde(default)]
    pub cmdline: Option<String>,
}

impl KernelSpec {
    /// Construct a raw 16 KiB arm64 kernel specification with sensible defaults.
    pub fn arm64_16k(
        path: impl Into<PathBuf>,
        initramfs: Option<PathBuf>,
        cmdline: Option<String>,
    ) -> Self {
        Self {
            path: path.into(),
            format: KernelFormat::Raw,
            initramfs,
            cmdline: cmdline.or_else(|| Some(ARM64_16K_DEFAULT_CMDLINE.to_owned())),
        }
    }
}

/// Virtio-blk disk image attachment specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskSpec {
    /// Unique block device identifier (e.g. `"root"`, `"data"`).
    pub id: String,
    /// Host path to the disk image (raw EROFS/ext4, qcow2, or vmdk).
    pub path: PathBuf,
    /// Disk image format (defaults to [`DiskFormat::Raw`]).
    #[serde(default)]
    pub format: DiskFormat,
    /// Mount disk read-only when true.
    #[serde(default)]
    pub read_only: bool,
}

/// VirtioFS host directory share specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareSpec {
    /// Unique VirtioFS mount tag exposed inside the guest.
    pub tag: String,
    /// Host directory path exposed via VirtioFS (never walked before boot).
    pub host_path: PathBuf,
    /// Set when the VM worker must watch `host_path` for host edits: the project directory
    /// that owns the hot-reload skip rules. `machine` workers select their own shares.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hot_reload_root: Option<PathBuf>,
}

/// Guest vsock port bridged to a host Unix domain socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VsockBridge {
    /// Guest vsock port number (must be non-zero).
    pub port: u32,
    /// Host Unix socket path (must be `<= 103` bytes for macOS `sockaddr_un`).
    pub host_socket_path: PathBuf,
    /// True when `libkrun` binds and listens on `host_socket_path`; false when
    /// it connects to an already-listening host socket.
    #[serde(default = "default_true")]
    pub listen: bool,
}

fn default_true() -> bool {
    true
}

/// PID 1 `hack-vm-agent` launch specification inside the microVM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentLaunchSpec {
    /// Absolute path to `hack-vm-agent` inside the guest rootfs.
    #[serde(default = "default_agent_exec_path")]
    pub exec_path: String,
    /// Command-line arguments passed after `exec_path`.
    #[serde(default)]
    pub argv: Vec<String>,
    /// Explicit environment entries (`"KEY=VALUE"`).
    #[serde(default)]
    pub env: Vec<String>,
    /// Working directory inside the guest (must be absolute).
    #[serde(default = "default_guest_workdir")]
    pub workdir: String,
    /// Optional guest `rlimits` entries (`"RESOURCE=SOFT:HARD"`).
    #[serde(default)]
    pub rlimits: Vec<String>,
}

impl Default for AgentLaunchSpec {
    fn default() -> Self {
        Self {
            exec_path: default_agent_exec_path(),
            argv: Vec::new(),
            env: Vec::new(),
            workdir: default_guest_workdir(),
            rlimits: Vec::new(),
        }
    }
}

/// Outbound TSI egress filtering policy passed to `krun_set_egress_policy`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressPolicySpec {
    /// Allowed destination CIDRs (e.g. `"1.1.1.1/32"`, `"100.96.0.1/32"`).
    #[serde(default)]
    pub cidrs: Vec<String>,
    /// Allowed DNS hostnames intercepted on UDP/53 (`krun_set_egress_policy`).
    #[serde(default)]
    pub egress_hosts: Vec<String>,
    /// Trusted upstream DNS resolver IPs used when `egress_hosts` is non-empty.
    #[serde(default)]
    pub dns_resolvers: Vec<String>,
}

/// Complete typed configuration for a Hack-owned `libkrun` microVM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmConfig {
    /// Initial small-start vCPU count configured at boot.
    #[serde(default = "default_initial_vcpus")]
    pub initial_vcpus: u8,
    /// Maximum elastic vCPU ceiling allowed during burst scaling.
    #[serde(default = "default_max_vcpus")]
    pub max_vcpus: u8,
    /// Initial small-start guest memory in MiB (default `2048`).
    #[serde(default = "default_initial_memory_mib")]
    pub initial_memory_mib: u32,
    /// Maximum elastic guest memory in MiB (default `6144`).
    #[serde(default = "default_max_memory_mib")]
    pub max_memory_mib: u32,
    /// Optional `libkrun` log level (`0..=5`).
    #[serde(default)]
    pub log_level: Option<u32>,
    /// Optional host rootfs directory (mutually exclusive with `root_disk`).
    ///
    /// Uses `krun_set_root` when exported by `libkrun`, or falls back to
    /// `krun_add_virtiofs(ctx, "/dev/root", root_dir)` on `libkrun` builds
    /// (such as Hack's patched `smol-machines/libkrun`) that mount virtiofs
    /// root directories directly.
    #[serde(default)]
    pub root_dir: Option<PathBuf>,
    /// Optional deprecated single root disk path (mutually exclusive with `root_dir`).
    #[serde(default)]
    pub root_disk: Option<PathBuf>,
    /// Optional external kernel, initramfs, and command line.
    #[serde(default)]
    pub kernel: Option<KernelSpec>,
    /// Virtio-blk disks attached to the microVM.
    #[serde(default)]
    pub disks: Vec<DiskSpec>,
    /// VirtioFS host directory shares exposed to the microVM.
    #[serde(default)]
    pub shares: Vec<ShareSpec>,
    /// Subset of `shares` tags that should be exposed read-only at the
    /// hypervisor virtio-fs layer via `krun_add_virtiofs3(..., shm_size=0, read_only=true)`
    /// whenever the loaded `libkrun` exports `krun_add_virtiofs3`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_only_share_tags: Vec<String>,
    /// Process umask applied for VirtioFS shares and vsock sockets (default `0o077`).
    #[serde(default = "default_share_umask")]
    pub share_umask: u32,
    /// Guest vsock ports bridged to host Unix sockets.
    #[serde(default)]
    pub vsock_bridges: Vec<VsockBridge>,
    /// Optional TSI feature bitmask passed to `krun_add_vsock` (0 = isolated,
    /// `KRUN_TSI_HIJACK_INET` = outbound `AF_INET` networking).
    #[serde(default)]
    pub tsi_features: u32,
    /// Optional TSI egress filtering policy passed to `krun_set_egress_policy`.
    #[serde(default)]
    pub egress_policy: Option<EgressPolicySpec>,
    /// Optional host-to-guest TCP port mappings (`"host:guest"`).
    #[serde(default)]
    pub port_map: Vec<String>,
    /// PID 1 `hack-vm-agent` launch specification.
    #[serde(default)]
    pub agent_launch: AgentLaunchSpec,
    /// Optional Unix stream socket path for `libkrun` runtime control
    /// (`krun_set_control_socket`, supporting `PAUSE`/`RESUME`/`STATUS`).
    ///
    /// Only invoked when configured and exported by the loaded `libkrun` library.
    #[serde(default)]
    pub control_socket: Option<PathBuf>,
    /// Enable `libkrun` fresh-boot live CPU/RAM resize (`krun_set_live_resize`).
    ///
    /// Only invoked when `true` and exported by the loaded `libkrun` library.
    #[serde(default)]
    pub live_resize: bool,
    /// Optional snapshot directory for `libkrun` fork/restore (`krun_set_snapshot`).
    ///
    /// Only invoked when configured and exported by the loaded `libkrun` library.
    #[serde(default)]
    pub snapshot_dir: Option<PathBuf>,
    /// Disable `libkrun`'s implicit `/init.krun` shim so the Linux kernel executes
    /// `agent_launch.exec_path` directly as PID 1 (`krun_disable_implicit_init`).
    #[serde(default)]
    pub disable_implicit_init: bool,
    /// Optional host file path capturing guest console output during live boot.
    #[serde(default)]
    pub console_log: Option<PathBuf>,
}

impl Default for VmConfig {
    fn default() -> Self {
        Self {
            initial_vcpus: DEFAULT_INITIAL_VCPUS,
            max_vcpus: DEFAULT_MAX_VCPUS,
            initial_memory_mib: DEFAULT_INITIAL_MEMORY_MIB,
            max_memory_mib: DEFAULT_MAX_MEMORY_MIB,
            log_level: None,
            root_dir: None,
            root_disk: None,
            kernel: None,
            disks: Vec::new(),
            shares: Vec::new(),
            read_only_share_tags: Vec::new(),
            share_umask: DEFAULT_SHARE_UMASK,
            vsock_bridges: Vec::new(),
            tsi_features: 0,
            egress_policy: None,
            port_map: Vec::new(),
            agent_launch: AgentLaunchSpec::default(),
            control_socket: None,
            live_resize: false,
            snapshot_dir: None,
            disable_implicit_init: false,
            console_log: None,
        }
    }
}

impl VmConfig {
    /// Start a fluent [`VmmBuilder`] initialized with elastic small-start defaults.
    pub fn builder() -> VmmBuilder {
        VmmBuilder::new()
    }

    /// Validate all structural, numeric, path-length, uniqueness, and C-ABI
    /// NUL-safety invariants.
    pub fn validate(&self) -> Result<(), VmmError> {
        if self.initial_vcpus == 0 {
            return Err(VmmError::invalid_input(
                "initial_vcpus",
                "must be at least 1",
            ));
        }
        if self.max_vcpus == 0 {
            return Err(VmmError::invalid_input("max_vcpus", "must be at least 1"));
        }
        if self.initial_vcpus > self.max_vcpus {
            return Err(VmmError::invalid_input(
                "initial_vcpus",
                format!(
                    "initial_vcpus ({}) must be <= max_vcpus ({})",
                    self.initial_vcpus, self.max_vcpus
                ),
            ));
        }

        if self.initial_memory_mib < MIN_MEMORY_MIB {
            return Err(VmmError::invalid_input(
                "initial_memory_mib",
                format!("must be at least {MIN_MEMORY_MIB} MiB"),
            ));
        }
        if self.initial_memory_mib > self.max_memory_mib {
            return Err(VmmError::invalid_input(
                "initial_memory_mib",
                format!(
                    "initial_memory_mib ({}) must be <= max_memory_mib ({})",
                    self.initial_memory_mib, self.max_memory_mib
                ),
            ));
        }

        if let Some(level) = self.log_level
            && level > MAX_KRUN_LOG_LEVEL
        {
            return Err(VmmError::invalid_input(
                "log_level",
                format!("must be <= {MAX_KRUN_LOG_LEVEL}"),
            ));
        }

        if self.share_umask > 0o777 {
            return Err(VmmError::invalid_input(
                "share_umask",
                "must be a valid 9-bit POSIX permission mask (<= 0o777)",
            ));
        }

        if self.root_dir.is_some() && self.root_disk.is_some() {
            return Err(VmmError::invalid_input(
                "root_dir",
                "root_dir and root_disk are mutually exclusive",
            ));
        }
        if let Some(root_dir) = &self.root_dir {
            validate_non_empty_path("root_dir", root_dir)?;
        }
        if let Some(root_disk) = &self.root_disk {
            validate_non_empty_path("root_disk", root_disk)?;
        }

        if let Some(kernel) = &self.kernel {
            validate_non_empty_path("kernel.path", &kernel.path)?;
            if let Some(initramfs) = &kernel.initramfs {
                validate_non_empty_path("kernel.initramfs", initramfs)?;
            }
            if let Some(cmdline) = &kernel.cmdline {
                if cmdline.len() > MAX_CMDLINE_BYTES {
                    return Err(VmmError::invalid_input(
                        "kernel.cmdline",
                        format!("exceeds maximum length of {MAX_CMDLINE_BYTES} bytes"),
                    ));
                }
                let _ = to_c_string("kernel.cmdline", cmdline)?;
            }
        }

        if self.disks.len() > MAX_DISKS {
            return Err(VmmError::invalid_input(
                "disks",
                format!("exceeds maximum of {MAX_DISKS} disks"),
            ));
        }
        let mut disk_ids = BTreeSet::new();
        for disk in &self.disks {
            validate_non_empty_str("disks.id", &disk.id)?;
            validate_non_empty_path("disks.path", &disk.path)?;
            if !disk_ids.insert(disk.id.as_str()) {
                return Err(VmmError::invalid_input(
                    "disks.id",
                    format!("duplicate disk id '{}'", disk.id),
                ));
            }
        }

        if self.shares.len() > MAX_SHARES {
            return Err(VmmError::invalid_input(
                "shares",
                format!("exceeds maximum of {MAX_SHARES} shares"),
            ));
        }
        let mut share_tags = BTreeSet::new();
        for share in &self.shares {
            validate_non_empty_str("shares.tag", &share.tag)?;
            validate_non_empty_path("shares.host_path", &share.host_path)?;
            if self.root_dir.is_some() && share.tag == KRUN_VIRTIOFS_ROOT_TAG {
                return Err(VmmError::invalid_input(
                    "shares.tag",
                    format!(
                        "share tag '{KRUN_VIRTIOFS_ROOT_TAG}' conflicts with root_dir virtiofs root mount"
                    ),
                ));
            }
            if !share_tags.insert(share.tag.as_str()) {
                return Err(VmmError::invalid_input(
                    "shares.tag",
                    format!("duplicate share tag '{}'", share.tag),
                ));
            }
        }
        if self.read_only_share_tags.len() > MAX_SHARES {
            return Err(VmmError::invalid_input(
                "read_only_share_tags",
                format!("exceeds maximum of {MAX_SHARES} read-only share tags"),
            ));
        }
        let mut seen_ro_tags = BTreeSet::new();
        for tag in &self.read_only_share_tags {
            validate_non_empty_str("read_only_share_tags", tag)?;
            if !share_tags.contains(tag.as_str()) {
                return Err(VmmError::invalid_input(
                    "read_only_share_tags",
                    format!("read-only share tag '{tag}' does not match any configured share"),
                ));
            }
            if !seen_ro_tags.insert(tag.as_str()) {
                return Err(VmmError::invalid_input(
                    "read_only_share_tags",
                    format!("duplicate read-only share tag '{tag}'"),
                ));
            }
        }

        if self.vsock_bridges.len() > MAX_VSOCK_BRIDGES {
            return Err(VmmError::invalid_input(
                "vsock_bridges",
                format!("exceeds maximum of {MAX_VSOCK_BRIDGES} vsock bridges"),
            ));
        }
        let mut vsock_ports = BTreeSet::new();
        for bridge in &self.vsock_bridges {
            if bridge.port == 0 {
                return Err(VmmError::invalid_input(
                    "vsock_bridges.port",
                    "vsock port 0 is reserved",
                ));
            }
            if !vsock_ports.insert(bridge.port) {
                return Err(VmmError::invalid_input(
                    "vsock_bridges.port",
                    format!("duplicate vsock port {}", bridge.port),
                ));
            }
            let sock_str = validate_non_empty_path(
                "vsock_bridges.host_socket_path",
                &bridge.host_socket_path,
            )?;
            if sock_str.len() > MAX_UNIX_SOCKET_PATH_BYTES {
                return Err(VmmError::invalid_input(
                    "vsock_bridges.host_socket_path",
                    format!(
                        "Unix socket path length {} exceeds macOS limit of {} bytes",
                        sock_str.len(),
                        MAX_UNIX_SOCKET_PATH_BYTES
                    ),
                ));
            }
        }

        if let Some(policy) = &self.egress_policy {
            if policy.cidrs.is_empty() && policy.egress_hosts.is_empty() {
                return Err(VmmError::invalid_input(
                    "egress_policy",
                    "egress_policy requires at least one CIDR or egress_host",
                ));
            }
            for cidr in &policy.cidrs {
                validate_non_empty_str("egress_policy.cidrs", cidr)?;
            }
            for host in &policy.egress_hosts {
                validate_non_empty_str("egress_policy.egress_hosts", host)?;
            }
            for resolver in &policy.dns_resolvers {
                validate_non_empty_str("egress_policy.dns_resolvers", resolver)?;
            }
            if !policy.egress_hosts.is_empty() && policy.dns_resolvers.is_empty() {
                return Err(VmmError::invalid_input(
                    "egress_policy.dns_resolvers",
                    "dns_resolvers is required when egress_hosts is non-empty",
                ));
            }
        }

        if self.port_map.len() > MAX_PORT_MAPS {
            return Err(VmmError::invalid_input(
                "port_map",
                format!("exceeds maximum of {MAX_PORT_MAPS} port mappings"),
            ));
        }
        for entry in &self.port_map {
            validate_non_empty_str("port_map", entry)?;
        }

        validate_non_empty_str("agent_launch.exec_path", &self.agent_launch.exec_path)?;
        if !self.agent_launch.exec_path.starts_with('/') {
            return Err(VmmError::invalid_input(
                "agent_launch.exec_path",
                "must be an absolute guest path starting with '/'",
            ));
        }
        validate_non_empty_str("agent_launch.workdir", &self.agent_launch.workdir)?;
        if !self.agent_launch.workdir.starts_with('/') {
            return Err(VmmError::invalid_input(
                "agent_launch.workdir",
                "must be an absolute guest path starting with '/'",
            ));
        }
        if self.agent_launch.argv.len() > MAX_AGENT_ARGS {
            return Err(VmmError::invalid_input(
                "agent_launch.argv",
                format!("exceeds maximum of {MAX_AGENT_ARGS} arguments"),
            ));
        }
        for arg in &self.agent_launch.argv {
            let _ = to_c_string("agent_launch.argv", arg)?;
        }
        if self.agent_launch.env.len() > MAX_AGENT_ENV {
            return Err(VmmError::invalid_input(
                "agent_launch.env",
                format!("exceeds maximum of {MAX_AGENT_ENV} environment entries"),
            ));
        }
        for env_entry in &self.agent_launch.env {
            validate_non_empty_str("agent_launch.env", env_entry)?;
        }
        if self.agent_launch.rlimits.len() > MAX_RLIMITS {
            return Err(VmmError::invalid_input(
                "agent_launch.rlimits",
                format!("exceeds maximum of {MAX_RLIMITS} rlimit entries"),
            ));
        }
        for rlimit in &self.agent_launch.rlimits {
            validate_non_empty_str("agent_launch.rlimits", rlimit)?;
        }

        if let Some(control_socket) = &self.control_socket {
            let sock_str = validate_non_empty_path("control_socket", control_socket)?;
            if sock_str.len() > MAX_UNIX_SOCKET_PATH_BYTES {
                return Err(VmmError::invalid_input(
                    "control_socket",
                    format!(
                        "Unix socket path length {} exceeds macOS limit of {} bytes",
                        sock_str.len(),
                        MAX_UNIX_SOCKET_PATH_BYTES
                    ),
                ));
            }
        }

        if let Some(snapshot_dir) = &self.snapshot_dir {
            let _ = validate_non_empty_path("snapshot_dir", snapshot_dir)?;
        }

        if let Some(console_log) = &self.console_log {
            let _ = validate_non_empty_path("console_log", console_log)?;
        }

        Ok(())
    }
}

fn validate_non_empty_str(field: &'static str, value: &str) -> Result<(), VmmError> {
    if value.trim().is_empty() {
        return Err(VmmError::invalid_input(field, "must not be empty"));
    }
    let _ = to_c_string(field, value)?;
    Ok(())
}

fn validate_non_empty_path<'a>(field: &'static str, path: &'a Path) -> Result<&'a str, VmmError> {
    let path_str = path
        .to_str()
        .ok_or_else(|| VmmError::invalid_input(field, "path must be valid UTF-8"))?;
    if path_str.trim().is_empty() {
        return Err(VmmError::invalid_input(field, "path must not be empty"));
    }
    let _ = to_c_string(field, path_str)?;
    Ok(path_str)
}

/// Fluent builder producing a validated [`VmConfig`].
#[derive(Debug, Clone)]
pub struct VmmBuilder {
    config: VmConfig,
}

impl Default for VmmBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl VmmBuilder {
    /// Create a new builder with Hack v5.1 elastic small-start defaults.
    pub fn new() -> Self {
        Self {
            config: VmConfig::default(),
        }
    }

    /// Set the initial small-start vCPU count.
    pub fn initial_vcpus(mut self, vcpus: u8) -> Self {
        self.config.initial_vcpus = vcpus;
        self
    }

    /// Set the maximum elastic vCPU ceiling.
    pub fn max_vcpus(mut self, vcpus: u8) -> Self {
        self.config.max_vcpus = vcpus;
        self
    }

    /// Set the initial small-start guest memory in MiB.
    pub fn initial_memory_mib(mut self, mib: u32) -> Self {
        self.config.initial_memory_mib = mib;
        self
    }

    /// Set the maximum elastic guest memory ceiling in MiB.
    pub fn max_memory_mib(mut self, mib: u32) -> Self {
        self.config.max_memory_mib = mib;
        self
    }

    /// Set an optional `libkrun` log verbosity level (`0..=5`).
    pub fn log_level(mut self, level: u32) -> Self {
        self.config.log_level = Some(level);
        self
    }

    /// Set a host directory root filesystem (`krun_set_root`).
    pub fn root_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.config.root_dir = Some(path.into());
        self
    }

    /// Set a legacy root disk image (`krun_set_root_disk`).
    pub fn root_disk(mut self, path: impl Into<PathBuf>) -> Self {
        self.config.root_disk = Some(path.into());
        self
    }

    /// Configure an external kernel, initramfs, and command line.
    pub fn kernel(mut self, kernel: KernelSpec) -> Self {
        self.config.kernel = Some(kernel);
        self
    }

    /// Attach a raw virtio-blk disk image.
    pub fn add_disk(
        self,
        id: impl Into<String>,
        path: impl Into<PathBuf>,
        read_only: bool,
    ) -> Self {
        self.add_disk_with_format(id, path, DiskFormat::Raw, read_only)
    }

    /// Attach a virtio-blk disk image with an explicit [`DiskFormat`].
    pub fn add_disk_with_format(
        mut self,
        id: impl Into<String>,
        path: impl Into<PathBuf>,
        format: DiskFormat,
        read_only: bool,
    ) -> Self {
        self.config.disks.push(DiskSpec {
            id: id.into(),
            path: path.into(),
            format,
            read_only,
        });
        self
    }

    /// Attach a VirtioFS host directory share (never walked before boot).
    pub fn add_share(mut self, tag: impl Into<String>, host_path: impl Into<PathBuf>) -> Self {
        self.config.shares.push(ShareSpec {
            tag: tag.into(),
            host_path: host_path.into(),
            hot_reload_root: None,
        });
        self
    }

    /// Attach a read-only VirtioFS host directory share (uses
    /// `krun_add_virtiofs3(..., shm_size=0, read_only=true)` when exported by
    /// `libkrun`, falling back cleanly to `krun_add_virtiofs` otherwise).
    pub fn add_readonly_share(
        mut self,
        tag: impl Into<String>,
        host_path: impl Into<PathBuf>,
    ) -> Self {
        let tag = tag.into();
        self.config.shares.push(ShareSpec {
            tag: tag.clone(),
            host_path: host_path.into(),
            hot_reload_root: None,
        });
        self.config.read_only_share_tags.push(tag);
        self
    }

    /// Override the share/socket process umask policy (default `0o077`).
    pub fn share_umask(mut self, mask: u32) -> Self {
        self.config.share_umask = mask;
        self
    }

    /// Attach a guest vsock port bridged to a host Unix socket.
    pub fn add_vsock_bridge(
        mut self,
        port: u32,
        host_socket_path: impl Into<PathBuf>,
        listen: bool,
    ) -> Self {
        self.config.vsock_bridges.push(VsockBridge {
            port,
            host_socket_path: host_socket_path.into(),
            listen,
        });
        self
    }

    /// Add a host-to-guest TCP port mapping (`"host:guest"`).
    pub fn add_port_map(mut self, mapping: impl Into<String>) -> Self {
        self.config.port_map.push(mapping.into());
        self
    }

    /// Configure the PID 1 `hack-vm-agent` launch specification.
    pub fn agent_launch(mut self, launch: AgentLaunchSpec) -> Self {
        self.config.agent_launch = launch;
        self
    }

    /// Configure an optional `libkrun` runtime control socket (`krun_set_control_socket`).
    pub fn control_socket(mut self, path: impl Into<PathBuf>) -> Self {
        self.config.control_socket = Some(path.into());
        self
    }

    /// Enable or disable `libkrun` live CPU/RAM resize (`krun_set_live_resize`).
    pub fn live_resize(mut self, enabled: bool) -> Self {
        self.config.live_resize = enabled;
        self
    }

    /// Configure an optional `libkrun` snapshot directory (`krun_set_snapshot`).
    pub fn snapshot_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.config.snapshot_dir = Some(path.into());
        self
    }

    /// Disable `libkrun`'s implicit `/init.krun` shim so the kernel executes
    /// `agent_launch.exec_path` directly as PID 1.
    pub fn disable_implicit_init(mut self, disabled: bool) -> Self {
        self.config.disable_implicit_init = disabled;
        self
    }

    /// Capture guest console output to a host file during live boot.
    pub fn console_log(mut self, path: impl Into<PathBuf>) -> Self {
        self.config.console_log = Some(path.into());
        self
    }

    /// Validate and return the constructed [`VmConfig`].
    pub fn build(self) -> Result<VmConfig, VmmError> {
        self.config.validate()?;
        Ok(self.config)
    }
}

/// RAII guard owning a live `libkrun` context ID.
///
/// Automatically invokes [`KrunApi::krun_free_ctx`] on drop (which also releases
/// any duplicated console descriptors retained for the context) unless
/// explicitly transferred via [`Self::into_raw_ctx_id`] or freed via
/// [`Self::free`].
pub struct KrunContext<'a> {
    api: &'a dyn KrunApi,
    ctx_id: u32,
    armed: bool,
}

impl<'a> KrunContext<'a> {
    /// Wrap a newly allocated `libkrun` context ID in an RAII cleanup guard.
    pub fn new(api: &'a dyn KrunApi, ctx_id: u32) -> Self {
        Self {
            api,
            ctx_id,
            armed: true,
        }
    }

    /// Return the underlying `libkrun` context ID.
    pub const fn ctx_id(&self) -> u32 {
        self.ctx_id
    }

    /// Explicitly free the owned `libkrun` context and surface any error.
    pub fn free(mut self) -> Result<(), VmmError> {
        self.armed = false;
        self.api.krun_free_ctx(self.ctx_id)
    }

    /// Disarm RAII cleanup and return the raw `libkrun` context ID.
    pub fn into_raw_ctx_id(mut self) -> u32 {
        self.armed = false;
        self.ctx_id
    }
}

impl Drop for KrunContext<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.api.krun_free_ctx(self.ctx_id);
        }
    }
}

/// RAII guard applying a restricted POSIX process umask (e.g. `0o077`) in a
/// dedicated single-threaded VM launcher process and restoring the prior mask
/// on drop.
///
/// Because `umask(2)` is process-wide, callers must only use this guard in a
/// dedicated VMM process before entering `krun_start_enter`, never concurrently
/// across unrelated threads.
#[derive(Debug)]
pub struct UmaskGuard {
    previous: libc::mode_t,
}

impl UmaskGuard {
    /// Apply `mask` (masked to the low 9 permission bits) and capture the
    /// previous process umask for restoration on drop.
    pub fn apply(mask: u32) -> Self {
        let masked = (mask & 0o777) as libc::mode_t;
        // SAFETY: `umask(2)` is an async-signal-safe POSIX syscall taking a
        // scalar permission mask with no pointer arguments.
        let previous = unsafe { libc::umask(masked) };
        Self { previous }
    }

    /// Return the previous umask that will be restored when this guard drops.
    pub fn previous_mask(&self) -> u32 {
        // `libc::mode_t` is `u16` on macOS and `u32` on Linux.
        #[allow(clippy::useless_conversion)]
        u32::from(self.previous)
    }
}

impl Drop for UmaskGuard {
    fn drop(&mut self) {
        // SAFETY: Restores the exact scalar mask previously returned by `umask(2)`.
        unsafe {
            let _ = libc::umask(self.previous);
        }
    }
}

/// Applies a validated [`VmConfig`] onto any [`KrunApi`] implementation.
#[derive(Debug, Default, Clone, Copy)]
pub struct VmmLauncher;

impl VmmLauncher {
    /// Create a new stateless [`VmmLauncher`].
    pub const fn new() -> Self {
        Self
    }

    /// Validate `cfg`, create a `libkrun` context, and apply all configuration
    /// calls in deterministic order, returning an RAII [`KrunContext`] guard
    /// that keeps cleanup armed across subsequent setup (such as console
    /// registration) and `krun_start_enter` failure paths.
    ///
    /// Note: VirtioFS shares are registered directly with `krun_add_virtiofs`
    /// without traversing or touching host directories before boot.
    pub fn configure_context<'a>(
        &self,
        api: &'a dyn KrunApi,
        cfg: &VmConfig,
    ) -> Result<KrunContext<'a>, VmmError> {
        cfg.validate()?;

        if let Some(level) = cfg.log_level {
            api.krun_set_log_level(level)?;
        }

        let ctx_id = api.krun_create_ctx()?;
        let guard = KrunContext::new(api, ctx_id);

        api.krun_set_vm_config(guard.ctx_id(), cfg.initial_vcpus, cfg.initial_memory_mib)?;

        if cfg.live_resize && api.supports_live_resize() {
            api.set_live_resize(guard.ctx_id(), true)?;
        }

        if let Some(control_socket) = &cfg.control_socket
            && api.supports_control_socket()
        {
            api.set_control_socket(guard.ctx_id(), control_socket)?;
        }

        if let Some(snapshot_dir) = &cfg.snapshot_dir
            && api.supports_snapshot()
        {
            api.set_snapshot(guard.ctx_id(), snapshot_dir)?;
        }

        if let Some(root_dir) = &cfg.root_dir {
            let root_str = validate_non_empty_path("root_dir", root_dir)?;
            if api.supports_set_root() {
                api.krun_set_root(guard.ctx_id(), root_str)?;
            } else {
                api.krun_add_virtiofs(guard.ctx_id(), KRUN_VIRTIOFS_ROOT_TAG, root_str)?;
            }
        }

        if let Some(root_disk) = &cfg.root_disk {
            let disk_str = validate_non_empty_path("root_disk", root_disk)?;
            api.krun_set_root_disk(guard.ctx_id(), disk_str)?;
        }

        if cfg.disable_implicit_init && api.supports_disable_implicit_init() {
            api.disable_implicit_init(guard.ctx_id())?;
        }

        if let Some(kernel) = &cfg.kernel {
            let kernel_str = validate_non_empty_path("kernel.path", &kernel.path)?;
            let initramfs_str = match &kernel.initramfs {
                Some(path) => Some(validate_non_empty_path("kernel.initramfs", path)?),
                None => None,
            };
            api.krun_set_kernel(
                guard.ctx_id(),
                kernel_str,
                kernel.format,
                initramfs_str,
                kernel.cmdline.as_deref(),
            )?;
        }

        for disk in &cfg.disks {
            let disk_str = validate_non_empty_path("disks.path", &disk.path)?;
            if disk.format == DiskFormat::Raw {
                api.krun_add_disk(guard.ctx_id(), &disk.id, disk_str, disk.read_only)?;
            } else {
                api.add_disk2(
                    guard.ctx_id(),
                    &disk.id,
                    disk_str,
                    disk.format,
                    disk.read_only,
                )?;
            }
        }

        for share in &cfg.shares {
            let share_str = validate_non_empty_path("shares.host_path", &share.host_path)?;
            let is_read_only = cfg.read_only_share_tags.iter().any(|tag| tag == &share.tag);
            if is_read_only && api.supports_add_virtiofs3() {
                api.add_virtiofs3(guard.ctx_id(), &share.tag, share_str, 0, true)?;
            } else {
                api.krun_add_virtiofs(guard.ctx_id(), &share.tag, share_str)?;
            }
        }

        if cfg.tsi_features != 0 {
            api.add_vsock(guard.ctx_id(), cfg.tsi_features)?;
        } else if !cfg.vsock_bridges.is_empty() && api.supports_add_vsock() {
            api.add_vsock(guard.ctx_id(), 0)?;
        }

        if let Some(policy) = &cfg.egress_policy {
            let cidrs = (!policy.cidrs.is_empty()).then_some(policy.cidrs.as_slice());
            let hosts = (!policy.egress_hosts.is_empty()).then_some(policy.egress_hosts.as_slice());
            let resolvers =
                (!policy.dns_resolvers.is_empty()).then_some(policy.dns_resolvers.as_slice());
            api.set_egress_policy(guard.ctx_id(), cidrs, hosts, resolvers)?;
        }

        for bridge in &cfg.vsock_bridges {
            let sock_str = validate_non_empty_path(
                "vsock_bridges.host_socket_path",
                &bridge.host_socket_path,
            )?;
            api.krun_add_vsock_port2(guard.ctx_id(), bridge.port, sock_str, bridge.listen)?;
        }

        if !cfg.port_map.is_empty() || (cfg.tsi_features & KRUN_TSI_HIJACK_INET) != 0 {
            api.krun_set_port_map(guard.ctx_id(), &cfg.port_map)?;
        }

        if !cfg.agent_launch.rlimits.is_empty() {
            api.krun_set_rlimits(guard.ctx_id(), &cfg.agent_launch.rlimits)?;
        }

        api.krun_set_workdir(guard.ctx_id(), &cfg.agent_launch.workdir)?;
        api.krun_set_exec(
            guard.ctx_id(),
            &cfg.agent_launch.exec_path,
            &cfg.agent_launch.argv,
            &cfg.agent_launch.env,
        )?;

        Ok(guard)
    }

    /// Validate `cfg`, create a `libkrun` context, and apply all configuration
    /// calls in deterministic order, returning the raw context ID.
    ///
    /// Prefer [`Self::configure_context`] when additional fallible steps (such
    /// as console attachment or `krun_start_enter`) follow configuration.
    pub fn configure(&self, api: &dyn KrunApi, cfg: &VmConfig) -> Result<u32, VmmError> {
        self.configure_context(api, cfg)
            .map(KrunContext::into_raw_ctx_id)
    }
}

/// Availability check for one optional `libkrun` feature configured on [`VmConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootFeatureCheck {
    /// Logical feature name (e.g. `"live_resize"`, `"control_socket"`, `"snapshot_dir"`).
    pub feature: String,
    /// Exact optional `libkrun` C symbol required when `enabled` is true.
    pub symbol: String,
    /// True when the [`VmConfig`] requests this feature.
    pub enabled: bool,
    /// True when the inspected `libkrun` shared library exports `symbol`.
    pub available: bool,
    /// True when `!enabled || available`.
    pub satisfied: bool,
}

/// Structured dry-run boot-readiness report produced without invoking `krun_start_enter`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootReadinessReport {
    /// True when the [`VmConfig`] is valid, all required `libkrun` symbols are
    /// present, and every optional symbol needed by enabled config features is present.
    pub ready: bool,
    /// True when produced by `--dry-run` (never allocates a VM or enters hypervisor).
    pub dry_run: bool,
    /// Path to the validated [`VmConfig`] JSON file.
    pub config_path: String,
    /// Path to the inspected `libkrun` shared library.
    pub libkrun_path: String,
    /// True when every symbol in [`crate::krun::REQUIRED_SYMBOLS`] is exported.
    pub all_required_symbols_present: bool,
    /// Ordered list of missing required `krun_*` symbols (empty when ready).
    pub missing_required_symbols: Vec<String>,
    /// Per-feature optional symbol availability table for `VmConfig` features.
    pub features: Vec<BootFeatureCheck>,
    /// Configured small-start vCPU count.
    pub initial_vcpus: u8,
    /// Configured elastic maximum vCPU count.
    pub max_vcpus: u8,
    /// Configured small-start RAM in MiB.
    pub initial_memory_mib: u32,
    /// Configured elastic maximum RAM in MiB.
    pub max_memory_mib: u32,
    /// Number of configured virtio-blk disks.
    pub disks: usize,
    /// Number of configured VirtioFS shares.
    pub shares: usize,
    /// Number of configured vsock bridges.
    pub vsock_bridges: usize,
    /// True when an external kernel image is configured.
    pub has_kernel: bool,
    /// True when an external initramfs archive is configured.
    pub has_initramfs: bool,
}

/// Evaluate boot readiness for a validated [`VmConfig`] against a read-only
/// [`AbiInspection`] without creating a `libkrun` context or spawning a VM.
pub fn evaluate_boot_readiness(
    cfg: &VmConfig,
    inspection: &AbiInspection,
    config_path: &Path,
    dry_run: bool,
) -> Result<BootReadinessReport, VmmError> {
    cfg.validate()?;

    let root_dir_symbol = if inspection.has_symbol("krun_set_root") {
        "krun_set_root"
    } else {
        "krun_add_virtiofs"
    };
    let has_non_raw_disk = cfg.disks.iter().any(|disk| disk.format != DiskFormat::Raw);

    let feature_specs: [(&str, &str, bool); 9] = [
        ("live_resize", "krun_set_live_resize", cfg.live_resize),
        (
            "control_socket",
            "krun_set_control_socket",
            cfg.control_socket.is_some(),
        ),
        (
            "snapshot_dir",
            "krun_set_snapshot",
            cfg.snapshot_dir.is_some(),
        ),
        ("root_dir", root_dir_symbol, cfg.root_dir.is_some()),
        ("root_disk", "krun_set_root_disk", cfg.root_disk.is_some()),
        (
            "disable_implicit_init",
            "krun_disable_implicit_init",
            cfg.disable_implicit_init,
        ),
        ("non_raw_disk_format", "krun_add_disk2", has_non_raw_disk),
        ("tsi_networking", "krun_add_vsock", cfg.tsi_features != 0),
        (
            "egress_policy",
            "krun_set_egress_policy",
            cfg.egress_policy.is_some(),
        ),
    ];

    let features: Vec<BootFeatureCheck> = feature_specs
        .into_iter()
        .map(|(feature, symbol, enabled)| {
            let available = inspection.has_symbol(symbol);
            BootFeatureCheck {
                feature: feature.to_owned(),
                symbol: symbol.to_owned(),
                enabled,
                available,
                satisfied: !enabled || available,
            }
        })
        .collect();

    let missing_required_symbols: Vec<String> = inspection
        .missing_required()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let all_features_satisfied = features.iter().all(|f| f.satisfied);
    let ready = inspection.all_required_present && all_features_satisfied;

    Ok(BootReadinessReport {
        ready,
        dry_run,
        config_path: config_path.display().to_string(),
        libkrun_path: inspection.library_path.clone(),
        all_required_symbols_present: inspection.all_required_present,
        missing_required_symbols,
        features,
        initial_vcpus: cfg.initial_vcpus,
        max_vcpus: cfg.max_vcpus,
        initial_memory_mib: cfg.initial_memory_mib,
        max_memory_mib: cfg.max_memory_mib,
        disks: cfg.disks.len(),
        shares: cfg.shares.len(),
        vsock_bridges: cfg.vsock_bridges.len(),
        has_kernel: cfg.kernel.is_some(),
        has_initramfs: cfg
            .kernel
            .as_ref()
            .is_some_and(|kernel| kernel.initramfs.is_some()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::krun::{KrunCallRecord, MockKrunApi};

    fn sample_valid_config() -> VmConfig {
        VmmBuilder::new()
            .initial_vcpus(2)
            .max_vcpus(6)
            .initial_memory_mib(2048)
            .max_memory_mib(6144)
            .log_level(2)
            .kernel(KernelSpec::arm64_16k(
                "/opt/hack/Image-16k",
                Some(PathBuf::from("/opt/hack/initramfs.cpio.zst")),
                None,
            ))
            .add_disk("root", "/var/lib/hack/root.img", true)
            .add_disk("state", "/var/lib/hack/state.img", false)
            .add_share("workspace", "/nonexistent/unwalked/workspace")
            .add_vsock_bridge(5000, "/tmp/hack-agent.sock", true)
            .add_port_map("8080:80")
            .agent_launch(AgentLaunchSpec {
                exec_path: "/sbin/hack-vm-agent".to_owned(),
                argv: vec!["--vsock-port".to_owned(), "5000".to_owned()],
                env: vec!["PATH=/usr/sbin:/usr/bin:/sbin:/bin".to_owned()],
                workdir: "/".to_owned(),
                rlimits: vec!["RLIMIT_NOFILE=65536:65536".to_owned()],
            })
            .build()
            .expect("sample config should be valid")
    }

    #[test]
    fn defaults_match_elastic_small_start_contract() {
        let cfg = VmConfig::default();
        assert_eq!(cfg.initial_memory_mib, 2048);
        assert_eq!(cfg.max_memory_mib, 6144);
        assert_eq!(cfg.share_umask, 0o077);
        assert_eq!(cfg.agent_launch.exec_path, "/sbin/hack-vm-agent");
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn configure_applies_all_settings_without_walking_shares() {
        let cfg = sample_valid_config();
        let mock = MockKrunApi::new();
        let launcher = VmmLauncher::new();

        let ctx_id = launcher.configure(&mock, &cfg).expect("configure succeeds");
        assert_eq!(ctx_id, 1);
        assert_eq!(mock.live_contexts(), vec![1]);

        let calls = mock.calls();
        assert_eq!(calls[0], KrunCallRecord::SetLogLevel { level: 2 });
        assert_eq!(calls[1], KrunCallRecord::CreateCtx { ctx_id: 1 });
        assert_eq!(
            calls[2],
            KrunCallRecord::SetVmConfig {
                ctx_id: 1,
                num_vcpus: 2,
                ram_mib: 2048,
            }
        );
        assert!(matches!(
            &calls[3],
            KrunCallRecord::SetKernel {
                ctx_id: 1,
                kernel_path,
                kernel_format: KernelFormat::Raw,
                initramfs: Some(_),
                cmdline: Some(_),
            } if kernel_path == "/opt/hack/Image-16k"
        ));
        assert!(calls.iter().any(|c| matches!(
            c,
            KrunCallRecord::AddVirtiofs { tag, path, .. }
                if tag == "workspace" && path == "/nonexistent/unwalked/workspace"
        )));
        assert!(calls.iter().any(|c| matches!(
            c,
            KrunCallRecord::AddVsockPort2 {
                port: 5000,
                listen: true,
                ..
            }
        )));
        assert!(calls.iter().any(|c| matches!(
            c,
            KrunCallRecord::SetExec { exec_path, .. } if exec_path == "/sbin/hack-vm-agent"
        )));
    }

    #[test]
    fn configure_frees_context_via_raii_on_any_krun_error() {
        let cfg = sample_valid_config();
        let launcher = VmmLauncher::new();

        for failing_symbol in [
            "krun_set_vm_config",
            "krun_set_kernel",
            "krun_add_disk",
            "krun_add_virtiofs",
            "krun_add_vsock_port2",
            "krun_set_port_map",
            "krun_set_rlimits",
            "krun_set_workdir",
            "krun_set_exec",
        ] {
            let mock = MockKrunApi::new();
            mock.inject_error(failing_symbol, -libc::EIO);

            let err = launcher
                .configure(&mock, &cfg)
                .expect_err("injected error must fail configure");
            assert!(
                matches!(err, VmmError::KrunCall { symbol, .. } if symbol == failing_symbol),
                "unexpected error for {failing_symbol}: {err:?}"
            );
            assert!(
                mock.live_contexts().is_empty(),
                "context leaked when {failing_symbol} failed"
            );
            assert!(
                matches!(
                    mock.calls().last(),
                    Some(KrunCallRecord::FreeCtx { ctx_id: 1 })
                ),
                "expected trailing FreeCtx when {failing_symbol} failed"
            );
        }
    }

    #[test]
    fn validation_rejects_invalid_bounds_duplicates_and_long_socket_paths() {
        let bad_mem = VmmBuilder::new()
            .initial_memory_mib(8192)
            .max_memory_mib(4096)
            .build();
        assert!(matches!(
            bad_mem,
            Err(VmmError::InvalidInput {
                field: "initial_memory_mib",
                ..
            })
        ));

        let bad_cpu = VmmBuilder::new().initial_vcpus(8).max_vcpus(4).build();
        assert!(matches!(
            bad_cpu,
            Err(VmmError::InvalidInput {
                field: "initial_vcpus",
                ..
            })
        ));

        let dup_disk = VmmBuilder::new()
            .add_disk("root", "/a.img", false)
            .add_disk("root", "/b.img", false)
            .build();
        assert!(matches!(
            dup_disk,
            Err(VmmError::InvalidInput {
                field: "disks.id",
                ..
            })
        ));

        let dup_share = VmmBuilder::new()
            .add_share("work", "/tmp/a")
            .add_share("work", "/tmp/b")
            .build();
        assert!(matches!(
            dup_share,
            Err(VmmError::InvalidInput {
                field: "shares.tag",
                ..
            })
        ));

        let empty_tag = VmmBuilder::new().add_share("", "/tmp/a").build();
        assert!(matches!(
            empty_tag,
            Err(VmmError::InvalidInput {
                field: "shares.tag",
                ..
            })
        ));

        let dup_port = VmmBuilder::new()
            .add_vsock_bridge(5000, "/tmp/a.sock", true)
            .add_vsock_bridge(5000, "/tmp/b.sock", true)
            .build();
        assert!(matches!(
            dup_port,
            Err(VmmError::InvalidInput {
                field: "vsock_bridges.port",
                ..
            })
        ));

        let exact_103 = format!("/{}", "a".repeat(102));
        assert_eq!(exact_103.len(), 103);
        assert!(
            VmmBuilder::new()
                .add_vsock_bridge(5000, &exact_103, true)
                .build()
                .is_ok()
        );

        let too_long_104 = format!("/{}", "a".repeat(103));
        assert_eq!(too_long_104.len(), 104);
        let err = VmmBuilder::new()
            .add_vsock_bridge(5000, &too_long_104, true)
            .build();
        assert!(matches!(
            err,
            Err(VmmError::InvalidInput {
                field: "vsock_bridges.host_socket_path",
                ..
            })
        ));

        let mock = MockKrunApi::new();
        let invalid = VmConfig {
            initial_vcpus: 0,
            ..VmConfig::default()
        };
        assert!(VmmLauncher::new().configure(&mock, &invalid).is_err());
        assert!(
            mock.calls().is_empty(),
            "validation failure must not touch libkrun"
        );
    }

    #[test]
    fn json_round_trip_preserves_validated_config() {
        let cfg = sample_valid_config();
        let json = serde_json::to_string_pretty(&cfg).unwrap();
        let parsed: VmConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, cfg);
        assert!(parsed.validate().is_ok());
    }

    #[test]
    fn configure_applies_optional_control_socket_live_resize_and_snapshot_when_present() {
        let cfg = VmmBuilder::new()
            .control_socket("/tmp/hack-vmm-ctrl.sock")
            .live_resize(true)
            .snapshot_dir("/tmp/hack-vmm-snap")
            .build()
            .expect("optional extensions config must validate");
        let launcher = VmmLauncher::new();

        // When symbols are supported, all three are invoked and recorded.
        let supported_mock = MockKrunApi::new();
        let ctx_id = launcher
            .configure(&supported_mock, &cfg)
            .expect("configure succeeds when optional symbols present");
        let calls = supported_mock.calls();
        assert!(calls.contains(&KrunCallRecord::SetLiveResize {
            ctx_id,
            enabled: true,
            flags: crate::krun::default_live_resize_flags(),
        }));
        assert!(calls.contains(&KrunCallRecord::SetControlSocket {
            ctx_id,
            socket_path: PathBuf::from("/tmp/hack-vmm-ctrl.sock"),
        }));
        assert!(calls.contains(&KrunCallRecord::SetSnapshot {
            ctx_id,
            snapshot_dir: PathBuf::from("/tmp/hack-vmm-snap"),
        }));

        // When optional symbols are absent in an older libkrun, configure skips them cleanly.
        let minimal_mock = MockKrunApi::new();
        minimal_mock.disable_optional_symbol("krun_set_live_resize");
        minimal_mock.disable_optional_symbol("krun_set_control_socket");
        minimal_mock.disable_optional_symbol("krun_set_snapshot");
        let _ = launcher
            .configure(&minimal_mock, &cfg)
            .expect("configure skips unsupported optional symbols cleanly");
        let minimal_calls = minimal_mock.calls();
        assert!(
            !minimal_calls
                .iter()
                .any(|c| matches!(c, KrunCallRecord::SetLiveResize { .. }))
        );
        assert!(
            !minimal_calls
                .iter()
                .any(|c| matches!(c, KrunCallRecord::SetControlSocket { .. }))
        );
        assert!(
            !minimal_calls
                .iter()
                .any(|c| matches!(c, KrunCallRecord::SetSnapshot { .. }))
        );

        // Injected error on an optional symbol still triggers RAII krun_free_ctx.
        let failing_mock = MockKrunApi::new();
        failing_mock.inject_error("krun_set_control_socket", -libc::EINVAL);
        let err = launcher
            .configure(&failing_mock, &cfg)
            .expect_err("injected error must fail");
        assert!(matches!(
            err,
            VmmError::KrunCall {
                symbol: "krun_set_control_socket",
                ..
            }
        ));
        assert!(failing_mock.live_contexts().is_empty());

        // Control socket longer than 103 bytes is rejected at validation time.
        let too_long = format!("/{}", "c".repeat(103));
        let err = VmmBuilder::new().control_socket(&too_long).build();
        assert!(matches!(
            err,
            Err(VmmError::InvalidInput {
                field: "control_socket",
                ..
            })
        ));
    }

    #[test]
    fn configure_falls_back_to_virtiofs_dev_root_when_set_root_is_absent() {
        let cfg = VmmBuilder::new()
            .root_dir("/tmp/hack-minimal-rootfs")
            .disable_implicit_init(true)
            .add_disk_with_format("erofs0", "/tmp/layer.erofs", DiskFormat::Raw, true)
            .add_disk_with_format("overlay", "/tmp/overlay.qcow2", DiskFormat::Qcow2, false)
            .build()
            .expect("config must validate");
        let launcher = VmmLauncher::new();

        // Simulate Hack's libkrun.dylib where krun_set_root is not exported.
        let mock = MockKrunApi::new();
        mock.disable_optional_symbol("krun_set_root");
        let ctx_id = launcher
            .configure(&mock, &cfg)
            .expect("configure must fall back to krun_add_virtiofs(\"/dev/root\", ...)");
        let calls = mock.calls();
        assert!(calls.contains(&KrunCallRecord::AddVirtiofs {
            ctx_id,
            tag: KRUN_VIRTIOFS_ROOT_TAG.to_owned(),
            path: "/tmp/hack-minimal-rootfs".to_owned(),
        }));
        assert!(
            !calls
                .iter()
                .any(|c| matches!(c, KrunCallRecord::SetRoot { .. }))
        );
        assert!(calls.contains(&KrunCallRecord::DisableImplicitInit { ctx_id }));
        assert!(calls.contains(&KrunCallRecord::AddDisk {
            ctx_id,
            block_id: "erofs0".to_owned(),
            disk_path: "/tmp/layer.erofs".to_owned(),
            read_only: true,
        }));
        assert!(calls.contains(&KrunCallRecord::AddDisk2 {
            ctx_id,
            block_id: "overlay".to_owned(),
            disk_path: "/tmp/overlay.qcow2".to_owned(),
            format: DiskFormat::Qcow2,
            read_only: false,
        }));

        // Explicit "/dev/root" share conflicts with root_dir and is rejected.
        let conflict = VmmBuilder::new()
            .root_dir("/tmp/rootfs")
            .add_share(KRUN_VIRTIOFS_ROOT_TAG, "/tmp/other")
            .build();
        assert!(matches!(
            conflict,
            Err(VmmError::InvalidInput {
                field: "shares.tag",
                ..
            })
        ));
    }

    #[test]
    fn boot_readiness_accepts_root_dir_via_virtiofs_when_set_root_missing() {
        use crate::krun::{AbiSymbolStatus, OPTIONAL_SYMBOLS, REQUIRED_SYMBOLS};

        let mut symbols: Vec<AbiSymbolStatus> = REQUIRED_SYMBOLS
            .iter()
            .map(|&name| AbiSymbolStatus {
                name: name.to_owned(),
                required: true,
                present: true,
            })
            .collect();
        for &name in OPTIONAL_SYMBOLS {
            symbols.push(AbiSymbolStatus {
                name: name.to_owned(),
                required: false,
                present: name != "krun_set_root" && name != "krun_set_root_disk",
            });
        }
        let inspection = AbiInspection {
            library_path: "/opt/hack/libkrun.dylib".to_owned(),
            required_present: REQUIRED_SYMBOLS.len(),
            required_total: REQUIRED_SYMBOLS.len(),
            optional_present: OPTIONAL_SYMBOLS.len() - 2,
            optional_total: OPTIONAL_SYMBOLS.len(),
            all_required_present: true,
            krunfw_loadable: true,
            symbols,
        };

        let cfg = VmmBuilder::new()
            .root_dir("/tmp/staged-rootfs")
            .disable_implicit_init(true)
            .build()
            .unwrap();
        let report = evaluate_boot_readiness(&cfg, &inspection, Path::new("/tmp/vm.json"), true)
            .expect("evaluation must succeed");
        assert!(report.ready);
        let root_check = report
            .features
            .iter()
            .find(|f| f.feature == "root_dir")
            .unwrap();
        assert_eq!(root_check.symbol, "krun_add_virtiofs");
        assert!(root_check.enabled);
        assert!(root_check.available);
        assert!(root_check.satisfied);
    }

    #[test]
    fn readonly_shares_use_krun_add_virtiofs3_when_available_and_fall_back_otherwise() {
        let cfg = VmmBuilder::new()
            .add_share("workspace", "/tmp/work")
            .add_readonly_share("rosetta", "/mnt/rosetta")
            .build()
            .expect("valid config with rw and ro shares");

        // JSON roundtrip preserves read_only_share_tags.
        let json = serde_json::to_string(&cfg).expect("serialize VmConfig");
        assert!(json.contains("\"read_only_share_tags\":[\"rosetta\"]"));
        let decoded: VmConfig = serde_json::from_str(&json).expect("deserialize VmConfig");
        assert_eq!(decoded, cfg);

        // When krun_add_virtiofs3 is supported, read-only share uses it with shm_size=0, read_only=true.
        let mock = MockKrunApi::new();
        let launcher = VmmLauncher::new();
        let ctx_id = launcher.configure(&mock, &cfg).expect("configure succeeds");
        let calls = mock.calls();
        assert!(calls.contains(&KrunCallRecord::AddVirtiofs {
            ctx_id,
            tag: "workspace".to_owned(),
            path: "/tmp/work".to_owned(),
        }));
        assert!(calls.contains(&KrunCallRecord::AddVirtiofs3 {
            ctx_id,
            tag: "rosetta".to_owned(),
            path: "/mnt/rosetta".to_owned(),
            shm_size: 0,
            read_only: true,
        }));

        // When krun_add_virtiofs3 is absent, falls back cleanly to krun_add_virtiofs.
        let mock_fallback = MockKrunApi::new();
        mock_fallback.disable_optional_symbol("krun_add_virtiofs3");
        let ctx2 = launcher
            .configure(&mock_fallback, &cfg)
            .expect("configure falls back cleanly");
        let fallback_calls = mock_fallback.calls();
        assert!(fallback_calls.contains(&KrunCallRecord::AddVirtiofs {
            ctx_id: ctx2,
            tag: "rosetta".to_owned(),
            path: "/mnt/rosetta".to_owned(),
        }));
        assert!(
            !fallback_calls
                .iter()
                .any(|c| matches!(c, KrunCallRecord::AddVirtiofs3 { .. }))
        );
    }

    #[test]
    fn validation_rejects_unknown_or_duplicate_readonly_share_tags() {
        let mut unknown = VmmBuilder::new()
            .add_share("workspace", "/tmp/work")
            .build()
            .unwrap();
        unknown.read_only_share_tags.push("missing".to_owned());
        assert!(matches!(
            unknown.validate(),
            Err(VmmError::InvalidInput {
                field: "read_only_share_tags",
                ..
            })
        ));

        let mut duplicate = VmmBuilder::new()
            .add_readonly_share("rosetta", "/mnt/rosetta")
            .build()
            .unwrap();
        duplicate.read_only_share_tags.push("rosetta".to_owned());
        assert!(matches!(
            duplicate.validate(),
            Err(VmmError::InvalidInput {
                field: "read_only_share_tags",
                ..
            })
        ));
    }

    #[test]
    fn egress_policy_and_tsi_networking_fail_closed_when_symbols_missing() {
        use crate::krun::{AbiSymbolStatus, OPTIONAL_SYMBOLS, REQUIRED_SYMBOLS};

        // 1. Empty egress_policy is rejected during validation.
        let empty_policy_cfg = VmConfig {
            tsi_features: KRUN_TSI_HIJACK_INET,
            egress_policy: Some(EgressPolicySpec {
                cidrs: Vec::new(),
                egress_hosts: Vec::new(),
                dns_resolvers: Vec::new(),
            }),
            ..VmConfig::default()
        };
        assert!(matches!(
            empty_policy_cfg.validate(),
            Err(VmmError::InvalidInput {
                field: "egress_policy",
                ..
            })
        ));

        // 2. Non-empty egress_policy fails closed during configure_context when krun_set_egress_policy is absent.
        let policy_cfg = VmConfig {
            tsi_features: KRUN_TSI_HIJACK_INET,
            egress_policy: Some(EgressPolicySpec {
                cidrs: vec!["100.96.0.1/32".to_owned()],
                egress_hosts: Vec::new(),
                dns_resolvers: Vec::new(),
            }),
            ..VmConfig::default()
        };
        let api_no_egress = MockKrunApi::new();
        api_no_egress.disable_optional_symbol("krun_set_egress_policy");
        let err = VmmLauncher::new()
            .configure(&api_no_egress, &policy_cfg)
            .expect_err(
                "must refuse booting with egress_policy when krun_set_egress_policy is missing",
            );
        assert!(
            err.to_string().contains("krun_set_egress_policy"),
            "unexpected error: {err}"
        );
        assert!(api_no_egress.live_contexts().is_empty());

        // 3. Non-zero tsi_features fails closed when krun_add_vsock is absent.
        let net_cfg = VmConfig {
            tsi_features: KRUN_TSI_HIJACK_INET,
            ..VmConfig::default()
        };
        let api_no_vsock = MockKrunApi::new();
        api_no_vsock.disable_optional_symbol("krun_add_vsock");
        let err = VmmLauncher::new()
            .configure(&api_no_vsock, &net_cfg)
            .expect_err("must refuse booting with tsi_features when krun_add_vsock is missing");
        assert!(
            err.to_string().contains("krun_add_vsock"),
            "unexpected error: {err}"
        );
        assert!(api_no_vsock.live_contexts().is_empty());

        // 4. Dry-run boot readiness reports ready=false when egress_policy symbol is missing.
        let mut symbols: Vec<AbiSymbolStatus> = REQUIRED_SYMBOLS
            .iter()
            .map(|&name| AbiSymbolStatus {
                name: name.to_owned(),
                required: true,
                present: true,
            })
            .collect();
        for &name in OPTIONAL_SYMBOLS {
            symbols.push(AbiSymbolStatus {
                name: name.to_owned(),
                required: false,
                present: name != "krun_set_egress_policy",
            });
        }
        let inspection = AbiInspection {
            library_path: "/opt/hack/libkrun.dylib".to_owned(),
            required_present: REQUIRED_SYMBOLS.len(),
            required_total: REQUIRED_SYMBOLS.len(),
            optional_present: OPTIONAL_SYMBOLS.len() - 1,
            optional_total: OPTIONAL_SYMBOLS.len(),
            all_required_present: true,
            krunfw_loadable: true,
            symbols,
        };
        let report =
            evaluate_boot_readiness(&policy_cfg, &inspection, Path::new("/tmp/vm.json"), true)
                .expect("readiness evaluation succeeds");
        assert!(!report.ready);
        let egress_check = report
            .features
            .iter()
            .find(|f| f.feature == "egress_policy")
            .expect("egress_policy feature check present");
        assert!(egress_check.enabled);
        assert!(!egress_check.available);
        assert!(!egress_check.satisfied);
    }
}
