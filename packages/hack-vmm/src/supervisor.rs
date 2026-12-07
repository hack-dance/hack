//! End-to-end [`VmmSupervisor`] orchestrating the Hack v5.1 owned-VMM control
//! plane over a negotiated `hack-vm-protocol` v2 [`Session`].
//!
//! Connects the pure host state machines ([`MemoryController`] and
//! [`PowerController`]) to live `hack-vm-agent` v2 RPCs across all six v2
//! capabilities:
//!
//! - `CAP_BOOTSTRAP`: owner verification, virtiofs/EROFS mounts, guest network
//!   MTU + `/etc/resolv.conf`, and optional Rosetta `binfmt_misc` registration.
//! - `CAP_SOCKETS`: exposing or mounting Unix sockets with verified non-world
//!   permissions (`0o600..=0o770`).
//! - `CAP_DAEMON`: starting, checking, and gracefully quiescing managed
//!   container runtime daemons (`containerd`, `dockerd`, `buildkitd`).
//! - `CAP_MEMORY`: polling `/proc/meminfo` + PSI telemetry, enforcing the 15s
//!   quiet-grace debounce, executing page-cache/slab reclaim RPCs, and tracking
//!   balloon and elastic vCPU targets.
//! - `CAP_FS_NOTIFY`: forwarding host file change invalidations to guest
//!   virtiofs mount tags.
//! - `CAP_POWER`: idle quiesce/freeze, wake-on-activity thaw + `SyncClock`,
//!   and graceful daemon quiesce + guest shutdown.

use crate::{
    VmmError,
    config::VmConfig,
    control_client::{ControlReply, ControlTransport},
    memory_controller::{
        GuestMemorySample, HostMemoryPressure, MemoryAction, MemoryController,
        MemoryControllerConfig,
    },
    power::{PowerAction, PowerController, PowerControllerConfig, PowerState},
};
use hack_vm_protocol::{
    ALL_CAPABILITIES, CAP_BOOTSTRAP, CAP_DAEMON, CAP_FS_NOTIFY, CAP_MEMORY, CAP_POWER, CAP_SOCKETS,
    DaemonKind, DaemonLifecycle,
    client::{DaemonState, Session, SocketReady},
};
use serde::{Deserialize, Serialize};
use std::{fmt, path::Path, sync::Arc};

/// VirtioFS or EROFS mount configured during guest bootstrap (`CAP_BOOTSTRAP`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountBootstrap {
    /// VirtioFS mount tag exposed to the microVM.
    pub tag: String,
    /// Absolute mountpoint inside the guest.
    pub guest_path: String,
    /// Mount read-only when true (e.g. immutable EROFS/engine shares).
    #[serde(default)]
    pub readonly: bool,
}

/// Guest network MTU and DNS resolver bootstrap parameters (`CAP_BOOTSTRAP`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkBootstrap {
    /// Primary interface MTU (`576..=65535`).
    pub mtu: u16,
    /// Ordered DNS nameservers written to `/etc/resolv.conf`.
    #[serde(default)]
    pub nameservers: Vec<String>,
    /// Optional DNS search domains written to `/etc/resolv.conf`.
    #[serde(default)]
    pub search_domains: Vec<String>,
}

/// Direction of a Unix socket bridge across the vsock boundary (`CAP_SOCKETS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SocketBridgeDirection {
    /// Expose a guest Unix socket to the host over a vsock port.
    Expose,
    /// Mount a host vsock service as a guest Unix socket.
    Mount,
}

/// Unix socket bridge specification configured during bootstrap (`CAP_SOCKETS`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SocketBridgeSpec {
    /// Whether the guest exposes an existing socket or mounts a host service.
    pub direction: SocketBridgeDirection,
    /// Absolute Unix socket path inside the guest.
    pub guest_path: String,
    /// Guest vsock port bound to the bridge (must be non-zero).
    pub vsock_port: u32,
    /// Required POSIX permission bits (`0o600..=0o770`, never world-accessible).
    pub mode: u32,
}

/// Managed guest container daemon launch specification (`CAP_DAEMON`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonBootstrap {
    /// Container runtime daemon kind (`Containerd`, `Dockerd`, or `Buildkitd`).
    pub kind: DaemonKind,
    /// Absolute guest Unix socket path listened on by the daemon.
    pub socket_path: String,
    /// Absolute guest data-root directory for runtime state.
    pub data_root: String,
    /// Additional discrete command-line arguments (passed directly without a shell).
    pub args: Vec<String>,
}

/// Complete declarative plan executed by [`VmmSupervisor::boot_and_bootstrap`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapPlan {
    /// Minimum v2 capability bitmask required on the negotiated session.
    ///
    /// Defaults to [`ALL_CAPABILITIES`]. Any capabilities implied by populated
    /// fields in this plan are automatically unioned with this mask.
    pub required_capabilities: u64,
    /// Optional owner token verified via `CAP_BOOTSTRAP` `VerifyOwner`.
    pub owner_token: Option<String>,
    /// VirtioFS / EROFS mounts configured via `CAP_BOOTSTRAP` `ConfigureMount`.
    pub mounts: Vec<MountBootstrap>,
    /// Optional guest network MTU and DNS configuration via `CAP_BOOTSTRAP` `ConfigureNetwork`.
    pub network: Option<NetworkBootstrap>,
    /// Optional Rosetta x86_64 interpreter path registered via `CAP_BOOTSTRAP` `EnableRosetta`.
    pub rosetta_binfmt_path: Option<String>,
    /// Unix socket bridges configured via `CAP_SOCKETS`.
    pub sockets: Vec<SocketBridgeSpec>,
    /// Optional managed container daemon started and verified via `CAP_DAEMON`.
    pub daemon: Option<DaemonBootstrap>,
}

impl Default for BootstrapPlan {
    fn default() -> Self {
        Self::new()
    }
}

impl BootstrapPlan {
    /// Create an empty bootstrap plan requiring [`ALL_CAPABILITIES`] by default.
    pub const fn new() -> Self {
        Self {
            required_capabilities: ALL_CAPABILITIES,
            owner_token: None,
            mounts: Vec::new(),
            network: None,
            rosetta_binfmt_path: None,
            sockets: Vec::new(),
            daemon: None,
        }
    }

    /// Override the minimum required v2 capability bitmask.
    pub fn with_required_capabilities(mut self, capabilities: u64) -> Self {
        self.required_capabilities = capabilities;
        self
    }

    /// Set the expected owner token verified via `VerifyOwner`.
    pub fn with_owner_token(mut self, token: impl Into<String>) -> Self {
        self.owner_token = Some(token.into());
        self
    }

    /// Add a VirtioFS or EROFS mount to configure during bootstrap.
    pub fn add_mount(
        mut self,
        tag: impl Into<String>,
        guest_path: impl Into<String>,
        readonly: bool,
    ) -> Self {
        self.mounts.push(MountBootstrap {
            tag: tag.into(),
            guest_path: guest_path.into(),
            readonly,
        });
        self
    }

    /// Configure guest network MTU and `/etc/resolv.conf`.
    pub fn with_network(
        mut self,
        mtu: u16,
        nameservers: Vec<String>,
        search_domains: Vec<String>,
    ) -> Self {
        self.network = Some(NetworkBootstrap {
            mtu,
            nameservers,
            search_domains,
        });
        self
    }

    /// Enable Rosetta x86_64 ELF translation using `binfmt_path`.
    pub fn with_rosetta(mut self, binfmt_path: impl Into<String>) -> Self {
        self.rosetta_binfmt_path = Some(binfmt_path.into());
        self
    }

    /// Expose a guest Unix socket over `vsock_port` with verified `mode`.
    pub fn expose_socket(
        mut self,
        guest_path: impl Into<String>,
        vsock_port: u32,
        mode: u32,
    ) -> Self {
        self.sockets.push(SocketBridgeSpec {
            direction: SocketBridgeDirection::Expose,
            guest_path: guest_path.into(),
            vsock_port,
            mode,
        });
        self
    }

    /// Mount a host vsock service as a guest Unix socket with verified `mode`.
    pub fn mount_socket(
        mut self,
        guest_path: impl Into<String>,
        vsock_port: u32,
        mode: u32,
    ) -> Self {
        self.sockets.push(SocketBridgeSpec {
            direction: SocketBridgeDirection::Mount,
            guest_path: guest_path.into(),
            vsock_port,
            mode,
        });
        self
    }

    /// Start and check a managed container runtime daemon during bootstrap.
    pub fn with_daemon(
        mut self,
        kind: DaemonKind,
        socket_path: impl Into<String>,
        data_root: impl Into<String>,
        args: Vec<String>,
    ) -> Self {
        self.daemon = Some(DaemonBootstrap {
            kind,
            socket_path: socket_path.into(),
            data_root: data_root.into(),
            args,
        });
        self
    }

    /// Compute the effective required capability bitmask implied by both
    /// `required_capabilities` and all populated steps in this plan.
    pub fn effective_required_capabilities(&self) -> u64 {
        let mut required = self.required_capabilities;
        if self.owner_token.is_some()
            || !self.mounts.is_empty()
            || self.network.is_some()
            || self.rosetta_binfmt_path.is_some()
        {
            required |= CAP_BOOTSTRAP;
        }
        if !self.sockets.is_empty() {
            required |= CAP_SOCKETS;
        }
        if self.daemon.is_some() {
            required |= CAP_DAEMON;
        }
        required
    }
}

/// Structured outcome returned by [`VmmSupervisor::boot_and_bootstrap`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapReport {
    /// Negotiated `hack-vm-protocol` wire version (guaranteed `>= 2`).
    pub protocol_version: u16,
    /// Negotiated v2 capability bitmask on the session.
    pub negotiated_capabilities: u64,
    /// Guest Linux boot UUID confirmed during handshake.
    pub boot_id: String,
    /// Guest-agent incarnation UUID confirmed during handshake.
    pub incarnation: String,
    /// Detail string returned by `VerifyOwner`, if requested.
    pub owner_detail: Option<String>,
    /// Ordered `(tag, detail)` responses from `ConfigureMount`.
    pub mount_details: Vec<(String, String)>,
    /// Detail string returned by `ConfigureNetwork`, if requested.
    pub network_detail: Option<String>,
    /// Detail string returned by `EnableRosetta`, if requested.
    pub rosetta_detail: Option<String>,
    /// Verified socket metadata returned by `ExposeUnixSocket`/`MountUnixSocket`.
    pub sockets_ready: Vec<SocketReady>,
    /// Immediate state returned by `DaemonStart`, if configured.
    pub daemon_start_state: Option<DaemonState>,
    /// Follow-up state confirmed by `DaemonStatus`, if configured.
    pub daemon_status_state: Option<DaemonState>,
}

/// Record of a `CAP_MEMORY` `MemoryReclaim` RPC executed during a memory tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutedReclaim {
    /// Whether `sync(2)` was requested before dropping caches.
    pub sync_first: bool,
    /// Linux `vm.drop_caches` level executed (`1` or `3`).
    pub drop_caches: u8,
    /// Whether `vm.compact_memory` was requested after dropping caches.
    pub compact: bool,
    /// Observed increase in guest `MemAvailable` in KiB.
    pub reclaimed_kib: u64,
    /// Observed guest `MemAvailable` in KiB immediately after reclaim.
    pub available_after_kib: u64,
}

/// Structured outcome of a single [`VmmSupervisor::tick_memory`] cycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryTickOutcome {
    /// Guest memory and PSI sample observed via `Session::memory_stats`.
    pub sample: GuestMemorySample,
    /// All actions emitted by [`MemoryController::evaluate`] on this tick.
    pub actions: Vec<MemoryAction>,
    /// Details of the `MemoryReclaim` RPC if one was executed on this tick.
    pub reclaim_executed: Option<ExecutedReclaim>,
    /// Updated virtio-balloon target in MiB if [`MemoryAction::AdjustBalloon`] was emitted.
    pub balloon_target_mib: Option<u32>,
    /// Updated online vCPU count if [`MemoryAction::ScaleVcpus`] was emitted.
    pub vcpu_target: Option<u8>,
    /// Current controller balloon size in MiB after applying this tick.
    pub current_balloon_mib: u32,
    /// Current active guest RAM (`max_memory_mib - current_balloon_mib`) in MiB.
    pub active_memory_mib: u32,
    /// Current online vCPU target after applying this tick.
    pub online_vcpus: u8,
    /// Control-socket reply from `resize_memory_mib`, if a [`ControlTransport`] was dispatched.
    #[serde(default)]
    pub control_memory_reply: Option<ControlReply>,
    /// Control-socket reply from `resize_vcpus`, if a [`ControlTransport`] was dispatched.
    #[serde(default)]
    pub control_vcpu_reply: Option<ControlReply>,
}

/// Host-side supervisor orchestrating bootstrap, elastic memory return,
/// filesystem invalidation, idle freeze/thaw, and graceful shutdown against a
/// live `hack-vm-agent` v2 [`Session`] and optional `libkrun` [`ControlTransport`].
#[derive(Clone)]
pub struct VmmSupervisor {
    memory: MemoryController,
    power: PowerController,
    control_transport: Option<Arc<dyn ControlTransport>>,
    bootstrapped: bool,
    last_balloon_target_mib: u32,
    last_online_vcpus: u8,
    vcpus_frozen: bool,
    freeze_count: u64,
    thaw_count: u64,
    last_activity_ms: Option<u64>,
    last_synced_guest_unix_ns: Option<u64>,
    last_quiesce_state: Option<DaemonState>,
}

impl fmt::Debug for VmmSupervisor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VmmSupervisor")
            .field("memory", &self.memory)
            .field("power", &self.power)
            .field("has_control_transport", &self.control_transport.is_some())
            .field("bootstrapped", &self.bootstrapped)
            .field("last_balloon_target_mib", &self.last_balloon_target_mib)
            .field("last_online_vcpus", &self.last_online_vcpus)
            .field("vcpus_frozen", &self.vcpus_frozen)
            .field("freeze_count", &self.freeze_count)
            .field("thaw_count", &self.thaw_count)
            .field("last_activity_ms", &self.last_activity_ms)
            .field("last_synced_guest_unix_ns", &self.last_synced_guest_unix_ns)
            .field("last_quiesce_state", &self.last_quiesce_state)
            .finish()
    }
}

impl Default for VmmSupervisor {
    fn default() -> Self {
        Self::new(
            MemoryControllerConfig::default(),
            PowerControllerConfig::default(),
        )
    }
}

impl VmmSupervisor {
    /// Construct a new [`VmmSupervisor`] from explicit memory and power configs.
    pub fn new(memory_config: MemoryControllerConfig, power_config: PowerControllerConfig) -> Self {
        let memory = MemoryController::new(memory_config);
        let last_balloon_target_mib = memory.current_balloon_mib();
        let last_online_vcpus = memory.online_vcpus();
        Self {
            memory,
            power: PowerController::new(power_config),
            control_transport: None,
            bootstrapped: false,
            last_balloon_target_mib,
            last_online_vcpus,
            vcpus_frozen: false,
            freeze_count: 0,
            thaw_count: 0,
            last_activity_ms: None,
            last_synced_guest_unix_ns: None,
            last_quiesce_state: None,
        }
    }

    /// Construct a [`VmmSupervisor`] deriving elastic memory and vCPU bounds
    /// directly from a [`VmConfig`].
    pub fn from_vm_config(vm: &VmConfig, power_config: PowerControllerConfig) -> Self {
        Self::new(MemoryControllerConfig::from_vm_config(vm), power_config)
    }

    /// Attach a live `libkrun` [`ControlTransport`] used automatically during
    /// memory/vCPU scaling, freeze/thaw, and graceful shutdown.
    pub fn with_control_transport(mut self, transport: Arc<dyn ControlTransport>) -> Self {
        self.control_transport = Some(transport);
        self
    }

    /// Replace or clear the attached [`ControlTransport`].
    pub fn set_control_transport(&mut self, transport: Option<Arc<dyn ControlTransport>>) {
        self.control_transport = transport;
    }

    /// Return whether a default [`ControlTransport`] is attached to this supervisor.
    pub fn has_control_transport(&self) -> bool {
        self.control_transport.is_some()
    }

    /// Return a shared reference to the underlying [`MemoryController`].
    pub const fn memory_controller(&self) -> &MemoryController {
        &self.memory
    }

    /// Return a shared reference to the underlying [`PowerController`].
    pub const fn power_controller(&self) -> &PowerController {
        &self.power
    }

    /// Return the current [`PowerState`].
    pub const fn power_state(&self) -> PowerState {
        self.power.state()
    }

    /// Return whether [`Self::boot_and_bootstrap`] has completed cleanly.
    pub const fn is_bootstrapped(&self) -> bool {
        self.bootstrapped
    }

    /// Return whether guest vCPUs are currently marked frozen.
    pub const fn is_vcpus_frozen(&self) -> bool {
        self.vcpus_frozen
    }

    /// Return the most recently recorded virtio-balloon target in MiB.
    pub const fn last_balloon_target_mib(&self) -> u32 {
        self.last_balloon_target_mib
    }

    /// Return the most recently recorded online vCPU target.
    pub const fn last_online_vcpus(&self) -> u8 {
        self.last_online_vcpus
    }

    /// Return the number of times guest vCPUs have transitioned to frozen.
    pub const fn freeze_count(&self) -> u64 {
        self.freeze_count
    }

    /// Return the number of times guest vCPUs have been thawed on activity.
    pub const fn thaw_count(&self) -> u64 {
        self.thaw_count
    }

    /// Return the most recent monotonic activity timestamp passed to [`Self::wake_on_activity`].
    pub const fn last_activity_ms(&self) -> Option<u64> {
        self.last_activity_ms
    }

    /// Return the most recent guest wall-clock Unix nanosecond timestamp returned by `SyncClock`.
    pub const fn last_synced_guest_unix_ns(&self) -> Option<u64> {
        self.last_synced_guest_unix_ns
    }

    /// Return the last [`DaemonState`] observed during [`Self::graceful_shutdown`].
    pub const fn last_quiesce_state(&self) -> Option<DaemonState> {
        self.last_quiesce_state
    }

    fn require_capabilities(session: &Session<'_>, required: u64) -> Result<(), VmmError> {
        if session.version < 2 || !session.has_capability(required) {
            return Err(VmmError::MissingCapability {
                required,
                negotiated: if session.version >= 2 {
                    session.capabilities
                } else {
                    0
                },
            });
        }
        Ok(())
    }

    /// Validate negotiated v2 capabilities and execute the guest bootstrap plan
    /// (`VerifyOwner`, `ConfigureMount`, `ConfigureNetwork`, optional
    /// `EnableRosetta`, `CAP_SOCKETS` bridges, and `CAP_DAEMON` start + status).
    pub fn boot_and_bootstrap(
        &mut self,
        session: &mut Session<'_>,
        bootstrap: &BootstrapPlan,
    ) -> Result<BootstrapReport, VmmError> {
        let required = bootstrap.effective_required_capabilities();
        Self::require_capabilities(session, required)?;

        let owner_detail = if let Some(token) = &bootstrap.owner_token {
            let detail =
                session
                    .verify_owner(token.clone())
                    .map_err(|source| VmmError::Protocol {
                        context: "verifying guest owner token",
                        source,
                    })?;
            Some(detail)
        } else {
            None
        };

        let mut mount_details = Vec::with_capacity(bootstrap.mounts.len());
        for mount in &bootstrap.mounts {
            let detail = session
                .configure_mount(mount.tag.clone(), mount.guest_path.clone(), mount.readonly)
                .map_err(|source| VmmError::Protocol {
                    context: "configuring guest virtiofs/EROFS mount",
                    source,
                })?;
            mount_details.push((mount.tag.clone(), detail));
        }

        let network_detail = if let Some(net) = &bootstrap.network {
            let detail = session
                .configure_network(net.mtu, net.nameservers.clone(), net.search_domains.clone())
                .map_err(|source| VmmError::Protocol {
                    context: "configuring guest network",
                    source,
                })?;
            Some(detail)
        } else {
            None
        };

        let rosetta_detail = if let Some(binfmt_path) = &bootstrap.rosetta_binfmt_path {
            let detail = session
                .enable_rosetta(binfmt_path.clone())
                .map_err(|source| VmmError::Protocol {
                    context: "enabling Rosetta binfmt_misc",
                    source,
                })?;
            Some(detail)
        } else {
            None
        };

        let mut sockets_ready = Vec::with_capacity(bootstrap.sockets.len());
        for spec in &bootstrap.sockets {
            let ready = match spec.direction {
                SocketBridgeDirection::Expose => session
                    .expose_unix_socket(spec.guest_path.clone(), spec.vsock_port, spec.mode)
                    .map_err(|source| VmmError::Protocol {
                        context: "exposing guest Unix socket",
                        source,
                    })?,
                SocketBridgeDirection::Mount => session
                    .mount_unix_socket(spec.guest_path.clone(), spec.vsock_port, spec.mode)
                    .map_err(|source| VmmError::Protocol {
                        context: "mounting guest Unix socket",
                        source,
                    })?,
            };
            if ready.mode != spec.mode || (ready.mode & 0o007) != 0 {
                return Err(VmmError::supervisor(
                    "verifying bridged socket permissions",
                    format!(
                        "socket '{}' returned mode {:04o}, expected {:04o} with no world bits",
                        ready.guest_path, ready.mode, spec.mode
                    ),
                ));
            }
            sockets_ready.push(ready);
        }

        let (daemon_start_state, daemon_status_state) = if let Some(daemon) = &bootstrap.daemon {
            let started = session
                .daemon_start(
                    daemon.kind,
                    daemon.socket_path.clone(),
                    daemon.data_root.clone(),
                    daemon.args.clone(),
                )
                .map_err(|source| VmmError::Protocol {
                    context: "starting managed guest daemon",
                    source,
                })?;
            let status =
                session
                    .daemon_status(daemon.kind)
                    .map_err(|source| VmmError::Protocol {
                        context: "checking managed guest daemon status",
                        source,
                    })?;
            if status.state == DaemonLifecycle::Stopped {
                return Err(VmmError::supervisor(
                    "verifying managed guest daemon startup",
                    format!(
                        "daemon {:?} exited immediately after start (pid={})",
                        daemon.kind, started.pid
                    ),
                ));
            }
            (Some(started), Some(status))
        } else {
            (None, None)
        };

        self.bootstrapped = true;

        Ok(BootstrapReport {
            protocol_version: session.version,
            negotiated_capabilities: session.capabilities,
            boot_id: session.boot.clone(),
            incarnation: session.incarnation.clone(),
            owner_detail,
            mount_details,
            network_detail,
            rosetta_detail,
            sockets_ready,
            daemon_start_state,
            daemon_status_state,
        })
    }

    /// Query guest memory telemetry (`CAP_MEMORY`), evaluate [`MemoryController`],
    /// execute any emitted `MemoryReclaim` RPC, and dispatch live control-socket
    /// resize operations if a [`ControlTransport`] is attached.
    pub fn tick_memory(
        &mut self,
        session: &mut Session<'_>,
        host_pressure: HostMemoryPressure,
        active_workloads: u32,
        now_ms: u64,
    ) -> Result<MemoryTickOutcome, VmmError> {
        self.tick_memory_with_control(session, None, host_pressure, active_workloads, now_ms)
    }

    /// Same as [`Self::tick_memory`], allowing an explicit per-call
    /// `&dyn ControlTransport` hook (falling back to any transport attached via
    /// [`Self::with_control_transport`]).
    ///
    /// When [`MemoryController`] emits [`MemoryAction::AdjustBalloon`], the
    /// live VMM control socket receives `resize_memory_mib(active_memory_mib)`.
    /// When it emits [`MemoryAction::ScaleVcpus`], the live VMM control socket
    /// receives `resize_vcpus(target_online_vcpus)`.
    pub fn tick_memory_with_control(
        &mut self,
        session: &mut Session<'_>,
        control: Option<&dyn ControlTransport>,
        host_pressure: HostMemoryPressure,
        active_workloads: u32,
        now_ms: u64,
    ) -> Result<MemoryTickOutcome, VmmError> {
        Self::require_capabilities(session, CAP_MEMORY)?;

        let stats = session
            .memory_stats()
            .map_err(|source| VmmError::Protocol {
                context: "querying guest memory stats",
                source,
            })?;
        let sample = GuestMemorySample {
            total_kib: stats.total_kib,
            available_kib: stats.available_kib,
            cached_kib: stats.cached_kib,
            reclaimable_kib: stats.reclaimable_kib,
            psi_some_avg10_x100: stats.psi_some_avg10_x100,
            psi_full_avg10_x100: stats.psi_full_avg10_x100,
        };

        let actions = self
            .memory
            .evaluate(sample, host_pressure, active_workloads, now_ms);

        let attached = self.control_transport.clone();
        let effective_control = control.or(attached.as_deref());

        let mut reclaim_executed = None;
        let mut balloon_target_mib = None;
        let mut vcpu_target = None;
        let mut control_memory_reply = None;
        let mut control_vcpu_reply = None;

        for &action in &actions {
            match action {
                MemoryAction::None => {}
                MemoryAction::Reclaim {
                    sync_first,
                    drop_caches,
                    compact,
                } => {
                    let reply = session
                        .memory_reclaim(sync_first, drop_caches, compact)
                        .map_err(|source| VmmError::Protocol {
                            context: "executing guest memory reclaim",
                            source,
                        })?;
                    self.memory.commit_reclaim(drop_caches, now_ms);
                    reclaim_executed = Some(ExecutedReclaim {
                        sync_first,
                        drop_caches,
                        compact,
                        reclaimed_kib: reply.reclaimed_kib,
                        available_after_kib: reply.available_after_kib,
                    });
                }
                MemoryAction::AdjustBalloon { target_balloon_mib } => {
                    let target_active_mib = self
                        .memory
                        .config()
                        .max_memory_mib
                        .saturating_sub(target_balloon_mib);
                    if let Some(ctrl) = effective_control {
                        let reply = ctrl.resize_memory_mib(target_active_mib)?;
                        let applied_active_mib = reply
                            .memory_mib
                            .and_then(|mib| u32::try_from(mib).ok())
                            .unwrap_or(target_active_mib);
                        self.memory.commit_memory_resize(applied_active_mib);
                        control_memory_reply = Some(reply);
                        let committed_balloon = self.memory.current_balloon_mib();
                        self.last_balloon_target_mib = committed_balloon;
                        balloon_target_mib = Some(committed_balloon);
                    }
                }
                MemoryAction::ScaleVcpus {
                    target_online_vcpus,
                } => {
                    if let Some(ctrl) = effective_control {
                        let reply = ctrl.resize_vcpus(u32::from(target_online_vcpus))?;
                        let applied_vcpus = reply
                            .vcpus
                            .and_then(|vcpus| u8::try_from(vcpus).ok())
                            .unwrap_or(target_online_vcpus);
                        self.memory.commit_vcpu_scale(applied_vcpus);
                        control_vcpu_reply = Some(reply);
                        let committed_vcpus = self.memory.online_vcpus();
                        self.last_online_vcpus = committed_vcpus;
                        vcpu_target = Some(committed_vcpus);
                    }
                }
            }
        }

        Ok(MemoryTickOutcome {
            sample,
            actions,
            reclaim_executed,
            balloon_target_mib,
            vcpu_target,
            current_balloon_mib: self.memory.current_balloon_mib(),
            active_memory_mib: self.memory.active_memory_mib(),
            online_vcpus: self.memory.online_vcpus(),
            control_memory_reply,
            control_vcpu_reply,
        })
    }

    /// Forward host filesystem change notifications to guest virtiofs dentry
    /// revalidation (`CAP_FS_NOTIFY`).
    pub fn notify_host_paths(
        &mut self,
        session: &mut Session<'_>,
        mount_tag: &str,
        paths: &[String],
    ) -> Result<u32, VmmError> {
        Self::require_capabilities(session, CAP_FS_NOTIFY)?;
        if mount_tag.trim().is_empty() {
            return Err(VmmError::invalid_input("mount_tag", "must not be empty"));
        }
        if paths.is_empty() {
            return Ok(0);
        }
        session
            .invalidate_paths(mount_tag.to_owned(), paths.to_vec())
            .map_err(|source| VmmError::Protocol {
                context: "invalidating guest filesystem paths",
                source,
            })
    }

    /// Advance the idle freeze/thaw state machine (`CAP_POWER`).
    ///
    /// When the idle freeze threshold elapses and [`PowerAction::QuiesceGuest`]
    /// is emitted, flushes dirty guest buffers (via `MemoryReclaim { sync_first: true,
    /// drop_caches: 0, compact: false }` when `CAP_MEMORY` is negotiated),
    /// dispatches `pause()` to the attached [`ControlTransport`], and
    /// transitions cleanly to [`PowerState::Frozen`] only once `pause()`
    /// succeeds. Fails closed without claiming [`PowerState::Frozen`] if no
    /// [`ControlTransport`] is attached.
    pub fn tick_power(
        &mut self,
        session: &mut Session<'_>,
        active_workloads: u32,
        now_ms: u64,
    ) -> Result<PowerState, VmmError> {
        self.tick_power_with_control(session, None, active_workloads, now_ms)
    }

    /// Same as [`Self::tick_power`], allowing an explicit per-call
    /// `&dyn ControlTransport` hook (falling back to any transport attached via
    /// [`Self::with_control_transport`]).
    pub fn tick_power_with_control(
        &mut self,
        session: &mut Session<'_>,
        control: Option<&dyn ControlTransport>,
        active_workloads: u32,
        now_ms: u64,
    ) -> Result<PowerState, VmmError> {
        Self::require_capabilities(session, CAP_POWER)?;

        let attached = self.control_transport.clone();
        let effective_control = control.or(attached.as_deref());

        let actions = self.power.tick(active_workloads, now_ms);
        let queued_sync_ns = actions.iter().find_map(|action| match *action {
            PowerAction::SyncClock { host_unix_ns } => Some(host_unix_ns),
            _ => None,
        });

        for action in actions {
            match action {
                PowerAction::None => {}
                PowerAction::QuiesceGuest => {
                    if session.has_capability(CAP_MEMORY) {
                        let _ = session.memory_reclaim(true, 0, false).map_err(|source| {
                            VmmError::Protocol {
                                context: "flushing guest buffers before idle freeze",
                                source,
                            }
                        })?;
                    }
                    let freeze_actions = self.power.on_quiesce_complete();
                    if freeze_actions.contains(&PowerAction::FreezeVcpus) {
                        let ctrl = effective_control.ok_or_else(|| {
                            VmmError::supervisor(
                                "freezing vCPUs",
                                "no VMM control transport is attached",
                            )
                        })?;
                        let _ = ctrl.pause()?;
                        let _ = self.power.on_vcpus_frozen();
                        self.vcpus_frozen = true;
                        self.freeze_count = self.freeze_count.saturating_add(1);
                    }
                }
                PowerAction::FreezeVcpus => {
                    let ctrl = effective_control.ok_or_else(|| {
                        VmmError::supervisor(
                            "freezing vCPUs",
                            "no VMM control transport is attached",
                        )
                    })?;
                    let _ = ctrl.pause()?;
                    let _ = self.power.on_vcpus_frozen();
                    self.vcpus_frozen = true;
                    self.freeze_count = self.freeze_count.saturating_add(1);
                }
                PowerAction::ThawVcpus => {
                    let ctrl = effective_control.ok_or_else(|| {
                        VmmError::supervisor(
                            "thawing vCPUs",
                            "no VMM control transport is attached",
                        )
                    })?;
                    let _ = ctrl.resume()?;
                    self.vcpus_frozen = false;
                    self.thaw_count = self.thaw_count.saturating_add(1);
                    let _ = self.power.on_vcpus_thawed(queued_sync_ns);
                }
                PowerAction::SyncClock { host_unix_ns } => {
                    let guest_ns =
                        session
                            .sync_clock(host_unix_ns)
                            .map_err(|source| VmmError::Protocol {
                                context: "synchronizing guest wall clock",
                                source,
                            })?;
                    self.last_synced_guest_unix_ns = Some(guest_ns);
                    let _ = self.power.on_clock_synced();
                }
            }
        }

        Ok(self.power.state())
    }

    /// Wake the microVM on incoming socket or workload activity, thawing vCPUs
    /// (dispatching `resume()` to the attached [`ControlTransport`]) and
    /// issuing a `CAP_POWER` `SyncClock` RPC when transitioning out of
    /// [`PowerState::Frozen`] or retrying a pending [`PowerState::Thawing`].
    ///
    /// Returns the synchronized guest wall-clock Unix nanosecond timestamp.
    pub fn wake_on_activity(
        &mut self,
        session: &mut Session<'_>,
        host_unix_ns: u64,
        now_ms: u64,
    ) -> Result<u64, VmmError> {
        self.wake_on_activity_with_control(session, None, host_unix_ns, now_ms)
    }

    /// Same as [`Self::wake_on_activity`], allowing an explicit per-call
    /// `&dyn ControlTransport` hook (falling back to any transport attached via
    /// [`Self::with_control_transport`]).
    pub fn wake_on_activity_with_control(
        &mut self,
        session: &mut Session<'_>,
        control: Option<&dyn ControlTransport>,
        host_unix_ns: u64,
        now_ms: u64,
    ) -> Result<u64, VmmError> {
        Self::require_capabilities(session, CAP_POWER)?;
        self.last_activity_ms = Some(now_ms);

        let attached = self.control_transport.clone();
        let effective_control = control.or(attached.as_deref());

        let actions = self.power.on_socket_activity(host_unix_ns);
        let needs_sync_clock = actions
            .iter()
            .any(|action| matches!(action, PowerAction::SyncClock { .. }));
        let mut synced_guest_ns = None;

        for action in actions {
            match action {
                PowerAction::ThawVcpus => {
                    let ctrl = effective_control.ok_or_else(|| {
                        VmmError::supervisor(
                            "thawing vCPUs",
                            "no VMM control transport is attached",
                        )
                    })?;
                    let _ = ctrl.resume()?;
                    self.vcpus_frozen = false;
                    self.thaw_count = self.thaw_count.saturating_add(1);
                    let _ = self.power.on_vcpus_thawed(Some(host_unix_ns));
                }
                PowerAction::SyncClock { host_unix_ns } => {
                    let guest_ns =
                        session
                            .sync_clock(host_unix_ns)
                            .map_err(|source| VmmError::Protocol {
                                context: "synchronizing guest clock after thaw",
                                source,
                            })?;
                    self.last_synced_guest_unix_ns = Some(guest_ns);
                    let _ = self.power.on_clock_synced();
                    synced_guest_ns = Some(guest_ns);
                }
                PowerAction::None | PowerAction::QuiesceGuest | PowerAction::FreezeVcpus => {}
            }
        }

        if self.power.state() != PowerState::Running {
            return Err(VmmError::supervisor(
                "waking VM on activity",
                format!(
                    "VM did not reach Running state after wake (state={:?})",
                    self.power.state()
                ),
            ));
        }

        if needs_sync_clock {
            synced_guest_ns.ok_or_else(|| {
                VmmError::supervisor(
                    "waking VM on activity",
                    "guest clock sync did not produce a confirmed guest timestamp",
                )
            })
        } else {
            Ok(self.last_synced_guest_unix_ns.unwrap_or(host_unix_ns))
        }
    }

    /// Flush dirty guest buffers (when `CAP_MEMORY` is negotiated) and trigger
    /// a VMM snapshot via the provided or attached [`ControlTransport`].
    pub fn snapshot_vm(
        &mut self,
        session: &mut Session<'_>,
        control: Option<&dyn ControlTransport>,
        dir: &Path,
    ) -> Result<ControlReply, VmmError> {
        let attached = self.control_transport.clone();
        let ctrl = control.or(attached.as_deref()).ok_or_else(|| {
            VmmError::control_socket("snapshot", "no VMM control transport configured")
        })?;
        if session.has_capability(CAP_MEMORY) {
            let _ =
                session
                    .memory_reclaim(true, 0, false)
                    .map_err(|source| VmmError::Protocol {
                        context: "flushing guest buffers before VM snapshot",
                        source,
                    })?;
        }
        ctrl.snapshot(dir)
    }

    /// Gracefully quiesce the managed guest container daemon (`CAP_DAEMON`) and
    /// request clean buffer-flushed guest shutdown (`CAP_POWER`).
    pub fn graceful_shutdown(
        &mut self,
        session: &mut Session<'_>,
        daemon_kind: DaemonKind,
        quiesce_timeout_ms: u32,
    ) -> Result<(), VmmError> {
        self.graceful_shutdown_with_control(session, None, daemon_kind, quiesce_timeout_ms)
    }

    /// Same as [`Self::graceful_shutdown`], resuming frozen vCPUs over the
    /// provided or attached [`ControlTransport`] before quiescing the daemon.
    pub fn graceful_shutdown_with_control(
        &mut self,
        session: &mut Session<'_>,
        control: Option<&dyn ControlTransport>,
        daemon_kind: DaemonKind,
        quiesce_timeout_ms: u32,
    ) -> Result<(), VmmError> {
        Self::require_capabilities(session, CAP_DAEMON | CAP_POWER)?;

        let attached = self.control_transport.clone();
        let effective_control = control.or(attached.as_deref());

        if self.vcpus_frozen || self.power.is_pause_pending() {
            if let Some(ctrl) = effective_control {
                let _ = ctrl.resume()?;
            }
            self.vcpus_frozen = false;
            self.thaw_count = self.thaw_count.saturating_add(1);
            let _ = self.power.on_vcpus_thawed(None);
        }

        let quiesced = session
            .daemon_quiesce(daemon_kind, quiesce_timeout_ms)
            .map_err(|source| VmmError::Protocol {
                context: "quiescing managed guest daemon",
                source,
            })?;
        self.last_quiesce_state = Some(quiesced);

        session
            .shutdown(true)
            .map_err(|source| VmmError::Protocol {
                context: "requesting graceful guest shutdown",
                source,
            })?;
        self.bootstrapped = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_plan_computes_effective_required_capabilities() {
        let minimal = BootstrapPlan::new()
            .with_required_capabilities(0)
            .with_owner_token("owner-abc")
            .expose_socket("/run/containerd.sock", 5001, 0o600)
            .with_daemon(
                DaemonKind::Containerd,
                "/run/containerd.sock",
                "/var/lib/containerd",
                vec![],
            );

        assert_eq!(
            minimal.effective_required_capabilities(),
            CAP_BOOTSTRAP | CAP_SOCKETS | CAP_DAEMON
        );

        let full = BootstrapPlan::new();
        assert_eq!(full.effective_required_capabilities(), ALL_CAPABILITIES);
    }

    #[test]
    fn supervisor_inherits_vm_config_elastic_bounds() {
        let vm = VmConfig::builder()
            .initial_vcpus(2)
            .max_vcpus(6)
            .initial_memory_mib(1024)
            .max_memory_mib(4096)
            .build()
            .unwrap();
        let supervisor = VmmSupervisor::from_vm_config(&vm, PowerControllerConfig::default());
        assert_eq!(supervisor.memory_controller().active_memory_mib(), 1024);
        assert_eq!(supervisor.last_balloon_target_mib(), 3072);
        assert_eq!(supervisor.last_online_vcpus(), 2);
        assert_eq!(supervisor.power_state(), PowerState::Running);
        assert!(!supervisor.is_bootstrapped());
        assert!(!supervisor.is_vcpus_frozen());
    }
}
