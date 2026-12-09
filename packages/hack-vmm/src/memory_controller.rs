//! Deterministic elastic live memory return and vCPU scaling controller.
//!
//! Consumes guest memory telemetry mirroring `hack-vm-protocol` v2
//! [`Response::MemoryStats`], host
//! memory pressure, active workload count, and monotonic timestamps to emit
//! concrete [`MemoryAction`] decisions without performing I/O inside the state
//! machine.
//!
//! # Invariants
//!
//! - **15-second quiet-grace debounce**: after `active_workloads` drops to `0`
//!   under [`HostMemoryPressure::Normal`], no cache drop or balloon inflation
//!   is emitted until `quiet_grace_ms` (default `15_000 ms`) has elapsed. If
//!   `active_workloads` becomes non-zero before the grace window expires, the
//!   timer resets and hot guest page cache remains intact.
//! - **Host pressure escalation**: [`HostMemoryPressure::Warn`] and
//!   [`HostMemoryPressure::Critical`] immediately bypass the quiet grace window
//!   and emit `drop_caches = 3, compact = true` plus aggressive balloon
//!   inflation.
//! - **Active workload expansion**: when `active_workloads > 0` under normal
//!   host pressure and either `psi_some_avg10_x100 >= 500`,
//!   `psi_full_avg10_x100 > 0`, or `available_kib` falls below the low
//!   watermark, the controller immediately deflates the balloon in 512 MiB
//!   steps up to `max_memory_mib` and scales online vCPUs up to `max_vcpus`.

use crate::config::{
    DEFAULT_INITIAL_MEMORY_MIB, DEFAULT_INITIAL_VCPUS, DEFAULT_MAX_MEMORY_MIB, DEFAULT_MAX_VCPUS,
    VmConfig,
};
use hack_vm_protocol::{Request, Response};
use serde::{Deserialize, Serialize};

/// Default quiet-grace debounce duration after `active_workloads` reaches `0`.
pub const DEFAULT_QUIET_GRACE_MS: u64 = 15_000;
/// Default minimum interval between repeated reclaim RPCs at the same level.
pub const DEFAULT_RECLAIM_COOLDOWN_MS: u64 = 10_000;
/// Default active guest RAM floor when idle under normal host pressure (MiB).
pub const DEFAULT_IDLE_FLOOR_MIB: u32 = 256;
/// Default active guest RAM floor under critical host memory pressure (MiB).
pub const DEFAULT_CRITICAL_FLOOR_MIB: u32 = 192;
/// Default balloon deflation step under active guest memory pressure (MiB).
pub const DEFAULT_BALLOON_DEFLATE_STEP_MIB: u32 = 512;
/// Default smooth balloon inflation step under normal quiet pressure (MiB).
pub const DEFAULT_BALLOON_INFLATE_STEP_MIB: u32 = 512;
/// Default PSI `some` avg10 threshold (5.00% = `500` hundredths of a percent).
pub const DEFAULT_PSI_SOME_EXPAND_THRESHOLD_X100: u32 = 500;
/// Default low guest `MemAvailable` expansion watermark (MiB).
pub const DEFAULT_LOW_AVAILABLE_WATERMARK_MIB: u32 = 256;
/// Minimum cached page cache (MiB) before issuing page-cache reclaim at idle.
pub const DEFAULT_RECLAIMABLE_CACHE_THRESHOLD_MIB: u32 = 64;

/// Host free+inactive memory ratio thresholds in basis points (`0..=10_000`).
pub const HOST_PRESSURE_CRITICAL_BPS: u32 = 800; // < 8.00%
pub const HOST_PRESSURE_WARN_BPS: u32 = 1_500; // < 15.00%

/// Guest memory telemetry sample mirroring `hack-vm-protocol` v2 `MemoryStats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestMemorySample {
    /// Total guest RAM in KiB.
    pub total_kib: u64,
    /// Estimated available guest RAM in KiB (`MemAvailable`).
    pub available_kib: u64,
    /// Page cache memory in KiB (`Cached`).
    pub cached_kib: u64,
    /// Reclaimable kernel slab memory in KiB (`SReclaimable`).
    pub reclaimable_kib: u64,
    /// 10-second memory PSI `some` average in hundredths of a percent (`0..=10_000`).
    pub psi_some_avg10_x100: u32,
    /// 10-second memory PSI `full` average in hundredths of a percent (`0..=10_000`).
    pub psi_full_avg10_x100: u32,
}

impl GuestMemorySample {
    /// Extract a [`GuestMemorySample`] from a `hack-vm-protocol` v2
    /// [`Response::MemoryStats`] reply.
    pub const fn from_protocol_response(response: &Response) -> Option<Self> {
        match *response {
            Response::MemoryStats {
                total_kib,
                available_kib,
                cached_kib,
                reclaimable_kib,
                psi_some_avg10_x100,
                psi_full_avg10_x100,
                ..
            } => Some(Self {
                total_kib,
                available_kib,
                cached_kib,
                reclaimable_kib,
                psi_some_avg10_x100,
                psi_full_avg10_x100,
            }),
            _ => None,
        }
    }
}

/// Host memory pressure classification ordered by increasing severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostMemoryPressure {
    /// Plenty of free/inactive host RAM; follow normal grace and stepping rules.
    Normal,
    /// Host memory is constrained; reclaim caches and shrink guest aggressively.
    Warn,
    /// Host memory is critically low; reclaim aggressively to critical floor.
    Critical,
}

/// Concrete host/guest control action emitted by [`MemoryController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum MemoryAction {
    /// No state transition or RPC needed on this tick.
    None,
    /// Issue a `CAP_MEMORY` `MemoryReclaim` RPC to `hack-vm-agent`.
    Reclaim {
        /// Flush dirty buffers before dropping caches.
        sync_first: bool,
        /// Linux `vm.drop_caches` level (`1` page cache, `3` page cache + slab).
        drop_caches: u8,
        /// Trigger `vm.compact_memory` after dropping caches.
        compact: bool,
    },
    /// Set the virtio-balloon target inflation size in MiB.
    ///
    /// Active guest RAM equals `max_memory_mib - target_balloon_mib`.
    AdjustBalloon {
        /// Desired balloon size in MiB (`0..=max_memory_mib`).
        target_balloon_mib: u32,
    },
    /// Adjust the count of online guest vCPUs (`initial_vcpus..=max_vcpus`).
    ScaleVcpus {
        /// Desired online vCPU count.
        target_online_vcpus: u8,
    },
}

impl MemoryAction {
    /// Convert [`MemoryAction::Reclaim`] into a `hack-vm-protocol` v2
    /// [`Request::MemoryReclaim`] message.
    pub const fn to_protocol_reclaim(self) -> Option<Request> {
        match self {
            Self::Reclaim {
                sync_first,
                drop_caches,
                compact,
            } => Some(Request::MemoryReclaim {
                sync_first,
                drop_caches,
                compact,
            }),
            _ => None,
        }
    }
}

/// Tunable bounds and thresholds for [`MemoryController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryControllerConfig {
    /// Baseline small-start vCPU count.
    pub initial_vcpus: u8,
    /// Maximum elastic vCPU ceiling.
    pub max_vcpus: u8,
    /// Baseline small-start guest RAM in MiB.
    pub initial_memory_mib: u32,
    /// Maximum elastic guest RAM ceiling in MiB.
    pub max_memory_mib: u32,
    /// Target active guest RAM floor when idle under normal pressure (MiB).
    pub idle_floor_mib: u32,
    /// Target active guest RAM floor under critical host pressure (MiB).
    pub critical_floor_mib: u32,
    /// Balloon deflation step under active guest pressure (MiB).
    pub balloon_deflate_step_mib: u32,
    /// Balloon inflation step when quiet under normal pressure (MiB).
    pub balloon_inflate_step_mib: u32,
    /// Debounce delay in milliseconds after `active_workloads` drops to `0`.
    pub quiet_grace_ms: u64,
    /// Cooldown in milliseconds between repeated reclaim RPCs at the same level.
    pub reclaim_cooldown_ms: u64,
    /// PSI `some` avg10 threshold (hundredths of a percent) triggering expansion.
    pub psi_some_expand_threshold_x100: u32,
    /// Low `MemAvailable` watermark (MiB) triggering immediate expansion.
    pub low_available_watermark_mib: u32,
    /// Minimum guest page cache (MiB) before issuing quiet page-cache reclaim.
    pub reclaimable_cache_threshold_mib: u32,
}

impl Default for MemoryControllerConfig {
    fn default() -> Self {
        Self {
            initial_vcpus: DEFAULT_INITIAL_VCPUS,
            max_vcpus: DEFAULT_MAX_VCPUS,
            initial_memory_mib: DEFAULT_INITIAL_MEMORY_MIB,
            max_memory_mib: DEFAULT_MAX_MEMORY_MIB,
            idle_floor_mib: DEFAULT_IDLE_FLOOR_MIB,
            critical_floor_mib: DEFAULT_CRITICAL_FLOOR_MIB,
            balloon_deflate_step_mib: DEFAULT_BALLOON_DEFLATE_STEP_MIB,
            balloon_inflate_step_mib: DEFAULT_BALLOON_INFLATE_STEP_MIB,
            quiet_grace_ms: DEFAULT_QUIET_GRACE_MS,
            reclaim_cooldown_ms: DEFAULT_RECLAIM_COOLDOWN_MS,
            psi_some_expand_threshold_x100: DEFAULT_PSI_SOME_EXPAND_THRESHOLD_X100,
            low_available_watermark_mib: DEFAULT_LOW_AVAILABLE_WATERMARK_MIB,
            reclaimable_cache_threshold_mib: DEFAULT_RECLAIMABLE_CACHE_THRESHOLD_MIB,
        }
    }
}

impl MemoryControllerConfig {
    /// Derive a [`MemoryControllerConfig`] from a [`VmConfig`]'s elastic bounds.
    pub fn from_vm_config(vm: &VmConfig) -> Self {
        Self {
            initial_vcpus: vm.initial_vcpus,
            max_vcpus: vm.max_vcpus,
            initial_memory_mib: vm.initial_memory_mib,
            max_memory_mib: vm.max_memory_mib,
            ..Self::default()
        }
    }

    fn normalized(mut self) -> Self {
        self.initial_vcpus = self.initial_vcpus.max(1);
        self.max_vcpus = self.max_vcpus.max(self.initial_vcpus);
        self.max_memory_mib = self.max_memory_mib.max(128);
        self.initial_memory_mib = self.initial_memory_mib.clamp(128, self.max_memory_mib);
        self.idle_floor_mib = self.idle_floor_mib.min(self.initial_memory_mib);
        self.critical_floor_mib = self.critical_floor_mib.min(self.idle_floor_mib);
        self.balloon_deflate_step_mib = self.balloon_deflate_step_mib.max(64);
        self.balloon_inflate_step_mib = self.balloon_inflate_step_mib.max(64);
        self
    }

    fn initial_balloon_mib(self) -> u32 {
        self.max_memory_mib.saturating_sub(self.initial_memory_mib)
    }
}

/// Pure deterministic state machine controlling live memory return and elastic
/// balloon / vCPU scaling.
///
/// Desired targets computed by [`Self::evaluate`] are kept strictly distinct
/// from applied host/guest state. Callers must acknowledge each completed side
/// effect via [`Self::commit_reclaim`], [`Self::commit_memory_resize`] (or
/// [`Self::commit_balloon_target`]), and [`Self::commit_vcpu_scale`] so partial
/// RPC failures preserve accurate applied state and retry still-needed actions
/// on the next tick.
#[derive(Debug, Clone)]
pub struct MemoryController {
    config: MemoryControllerConfig,
    applied_balloon_mib: u32,
    applied_online_vcpus: u8,
    desired_balloon_mib: u32,
    desired_online_vcpus: u8,
    quiet_since_ms: Option<u64>,
    last_reclaim_ms: Option<u64>,
    last_reclaim_level: u8,
}

impl MemoryController {
    /// Construct a controller initialized at small-start RAM and vCPUs.
    pub fn new(config: MemoryControllerConfig) -> Self {
        let config = config.normalized();
        let initial_balloon = config.initial_balloon_mib();
        Self {
            applied_balloon_mib: initial_balloon,
            applied_online_vcpus: config.initial_vcpus,
            desired_balloon_mib: initial_balloon,
            desired_online_vcpus: config.initial_vcpus,
            quiet_since_ms: None,
            last_reclaim_ms: None,
            last_reclaim_level: 0,
            config,
        }
    }

    /// Return the normalized configuration.
    pub const fn config(&self) -> MemoryControllerConfig {
        self.config
    }

    /// Return the currently applied virtio-balloon size in MiB.
    pub const fn current_balloon_mib(&self) -> u32 {
        self.applied_balloon_mib
    }

    /// Return the currently applied active guest RAM (`max_memory_mib - current_balloon_mib`).
    pub const fn active_memory_mib(&self) -> u32 {
        self.config
            .max_memory_mib
            .saturating_sub(self.applied_balloon_mib)
    }

    /// Return the currently applied online vCPU count.
    pub const fn online_vcpus(&self) -> u8 {
        self.applied_online_vcpus
    }

    /// Return the most recently evaluated desired virtio-balloon target in MiB.
    pub const fn desired_balloon_mib(&self) -> u32 {
        self.desired_balloon_mib
    }

    /// Return the most recently evaluated desired active guest RAM in MiB.
    pub const fn desired_active_memory_mib(&self) -> u32 {
        self.config
            .max_memory_mib
            .saturating_sub(self.desired_balloon_mib)
    }

    /// Return the most recently evaluated desired online vCPU count.
    pub const fn desired_online_vcpus(&self) -> u8 {
        self.desired_online_vcpus
    }

    /// Return the monotonic timestamp when the current quiet grace window began.
    pub const fn quiet_since_ms(&self) -> Option<u64> {
        self.quiet_since_ms
    }

    /// Return the monotonic timestamp of the last acknowledged reclaim RPC, if any.
    pub const fn last_reclaim_ms(&self) -> Option<u64> {
        self.last_reclaim_ms
    }

    /// Commit an acknowledged `CAP_MEMORY` `MemoryReclaim` RPC at `now_ms`.
    pub fn commit_reclaim(&mut self, drop_caches: u8, now_ms: u64) {
        self.last_reclaim_ms = Some(now_ms);
        self.last_reclaim_level = drop_caches;
    }

    /// Commit an acknowledged active guest RAM size in MiB (e.g. after
    /// `ControlTransport::resize_memory_mib` succeeds).
    pub fn commit_memory_resize(&mut self, applied_active_mib: u32) {
        let clamped_active = applied_active_mib.min(self.config.max_memory_mib);
        self.applied_balloon_mib = self.config.max_memory_mib.saturating_sub(clamped_active);
    }

    /// Commit an acknowledged virtio-balloon target in MiB.
    pub fn commit_balloon_target(&mut self, applied_balloon_mib: u32) {
        self.applied_balloon_mib = applied_balloon_mib.min(self.config.max_memory_mib);
    }

    /// Commit an acknowledged online vCPU count (e.g. after
    /// `ControlTransport::resize_vcpus` succeeds).
    pub fn commit_vcpu_scale(&mut self, applied_online_vcpus: u8) {
        self.applied_online_vcpus = applied_online_vcpus.clamp(1, self.config.max_vcpus);
    }

    /// Convenience helper committing all actions in a batch as acknowledged.
    pub fn commit_actions(&mut self, actions: &[MemoryAction], now_ms: u64) {
        for &action in actions {
            match action {
                MemoryAction::None => {}
                MemoryAction::Reclaim { drop_caches, .. } => {
                    self.commit_reclaim(drop_caches, now_ms);
                }
                MemoryAction::AdjustBalloon { target_balloon_mib } => {
                    self.commit_balloon_target(target_balloon_mib);
                }
                MemoryAction::ScaleVcpus {
                    target_online_vcpus,
                } => {
                    self.commit_vcpu_scale(target_online_vcpus);
                }
            }
        }
    }

    /// Evaluate one telemetry tick against the currently applied targets and
    /// emit one or more deterministic [`MemoryAction`] values
    /// (`[MemoryAction::None]` when no change is needed).
    ///
    /// Does **not** mutate applied memory/vCPU targets or reclaim cooldown
    /// timestamps; callers must call [`Self::commit_reclaim`],
    /// [`Self::commit_memory_resize`] / [`Self::commit_balloon_target`], and
    /// [`Self::commit_vcpu_scale`] only after each corresponding RPC succeeds.
    pub fn evaluate(
        &mut self,
        sample: GuestMemorySample,
        host_pressure: HostMemoryPressure,
        active_workloads: u32,
        now_ms: u64,
    ) -> Vec<MemoryAction> {
        let mut actions = Vec::new();
        self.desired_balloon_mib = self.applied_balloon_mib;
        self.desired_online_vcpus = self.applied_online_vcpus;

        match host_pressure {
            HostMemoryPressure::Warn | HostMemoryPressure::Critical => {
                self.evaluate_host_pressure(
                    sample,
                    host_pressure,
                    active_workloads,
                    now_ms,
                    &mut actions,
                );
            }
            HostMemoryPressure::Normal if active_workloads == 0 => {
                self.evaluate_normal_quiet(sample, now_ms, &mut actions);
            }
            HostMemoryPressure::Normal => {
                self.evaluate_normal_active(sample, &mut actions);
            }
        }

        if actions.is_empty() {
            actions.push(MemoryAction::None);
        }
        actions
    }

    fn evaluate_host_pressure(
        &mut self,
        sample: GuestMemorySample,
        pressure: HostMemoryPressure,
        active_workloads: u32,
        now_ms: u64,
        actions: &mut Vec<MemoryAction>,
    ) {
        if active_workloads > 0 {
            self.quiet_since_ms = None;
        }

        let reclaimable_total_kib = sample.cached_kib.saturating_add(sample.reclaimable_kib);
        let should_reclaim = reclaimable_total_kib > 0
            && (self.last_reclaim_level < 3 || self.reclaim_cooldown_elapsed(now_ms));
        if should_reclaim {
            actions.push(MemoryAction::Reclaim {
                sync_first: true,
                drop_caches: 3,
                compact: true,
            });
        }

        let non_reclaimable_mib =
            kib_to_mib_ceil(sample.total_kib.saturating_sub(sample.available_kib));
        let (floor_mib, headroom_mib) = match (pressure, active_workloads == 0) {
            (HostMemoryPressure::Warn, true) => (self.config.idle_floor_mib, 48),
            (HostMemoryPressure::Critical, true) => (self.config.critical_floor_mib, 32),
            (HostMemoryPressure::Warn, false) => (
                (self.config.initial_memory_mib / 2).max(self.config.idle_floor_mib),
                96,
            ),
            (HostMemoryPressure::Critical, false) => (self.config.idle_floor_mib, 48),
            (HostMemoryPressure::Normal, _) => (self.config.idle_floor_mib, 64),
        };

        let desired_active_mib = floor_mib
            .max(non_reclaimable_mib.saturating_add(headroom_mib))
            .min(self.config.max_memory_mib);
        let desired_balloon_mib = self
            .config
            .max_memory_mib
            .saturating_sub(desired_active_mib);
        if desired_balloon_mib > self.applied_balloon_mib {
            self.desired_balloon_mib = desired_balloon_mib;
            actions.push(MemoryAction::AdjustBalloon {
                target_balloon_mib: desired_balloon_mib,
            });
        }

        if active_workloads == 0 && self.applied_online_vcpus > self.config.initial_vcpus {
            self.desired_online_vcpus = self.config.initial_vcpus;
            actions.push(MemoryAction::ScaleVcpus {
                target_online_vcpus: self.config.initial_vcpus,
            });
        }
    }

    fn evaluate_normal_quiet(
        &mut self,
        sample: GuestMemorySample,
        now_ms: u64,
        actions: &mut Vec<MemoryAction>,
    ) {
        let since = *self.quiet_since_ms.get_or_insert(now_ms);
        if now_ms.saturating_sub(since) < self.config.quiet_grace_ms {
            return;
        }

        let cached_mib = kib_to_mib_floor(sample.cached_kib);
        if cached_mib >= self.config.reclaimable_cache_threshold_mib
            && self.reclaim_cooldown_elapsed(now_ms)
        {
            actions.push(MemoryAction::Reclaim {
                sync_first: false,
                drop_caches: 1,
                compact: true,
            });
        }

        let non_reclaimable_mib =
            kib_to_mib_ceil(sample.total_kib.saturating_sub(sample.available_kib));
        let desired_active_mib = self
            .config
            .idle_floor_mib
            .max(non_reclaimable_mib.saturating_add(64))
            .min(self.config.max_memory_mib);
        let desired_balloon_mib = self
            .config
            .max_memory_mib
            .saturating_sub(desired_active_mib);
        if desired_balloon_mib > self.applied_balloon_mib {
            let next_balloon = self
                .applied_balloon_mib
                .saturating_add(self.config.balloon_inflate_step_mib)
                .min(desired_balloon_mib);
            self.desired_balloon_mib = next_balloon;
            actions.push(MemoryAction::AdjustBalloon {
                target_balloon_mib: next_balloon,
            });
        }

        if self.applied_online_vcpus > self.config.initial_vcpus {
            self.desired_online_vcpus = self.config.initial_vcpus;
            actions.push(MemoryAction::ScaleVcpus {
                target_online_vcpus: self.config.initial_vcpus,
            });
        }
    }

    fn evaluate_normal_active(
        &mut self,
        sample: GuestMemorySample,
        actions: &mut Vec<MemoryAction>,
    ) {
        self.quiet_since_ms = None;
        self.last_reclaim_level = 0;

        let watermark_kib = u64::from(self.config.low_available_watermark_mib) * 1024;
        let under_pressure = sample.psi_some_avg10_x100
            >= self.config.psi_some_expand_threshold_x100
            || sample.psi_full_avg10_x100 > 0
            || sample.available_kib < watermark_kib;

        let initial_balloon = self.config.initial_balloon_mib();

        if under_pressure {
            if self.applied_balloon_mib > 0 {
                let stepped = self
                    .applied_balloon_mib
                    .saturating_sub(self.config.balloon_deflate_step_mib);
                let target_balloon_mib = if self.applied_balloon_mib > initial_balloon {
                    initial_balloon.min(stepped)
                } else {
                    stepped
                };
                self.desired_balloon_mib = target_balloon_mib;
                actions.push(MemoryAction::AdjustBalloon { target_balloon_mib });
            }

            if self.applied_online_vcpus < self.config.max_vcpus {
                self.desired_online_vcpus = self.config.max_vcpus;
                actions.push(MemoryAction::ScaleVcpus {
                    target_online_vcpus: self.config.max_vcpus,
                });
            }
        } else if self.applied_balloon_mib > initial_balloon {
            // Restore baseline small-start RAM immediately when a workload wakes
            // from an idle-shrunk guest.
            self.desired_balloon_mib = initial_balloon;
            actions.push(MemoryAction::AdjustBalloon {
                target_balloon_mib: initial_balloon,
            });
        }
    }

    fn reclaim_cooldown_elapsed(&self, now_ms: u64) -> bool {
        match self.last_reclaim_ms {
            None => true,
            Some(last) => now_ms.saturating_sub(last) >= self.config.reclaim_cooldown_ms,
        }
    }
}

fn kib_to_mib_floor(kib: u64) -> u32 {
    u32::try_from(kib / 1024).unwrap_or(u32::MAX)
}

fn kib_to_mib_ceil(kib: u64) -> u32 {
    u32::try_from(kib.saturating_add(1023) / 1024).unwrap_or(u32::MAX)
}

/// Classify host available (free + inactive) memory ratio in basis points
/// (`0..=10_000`) into [`HostMemoryPressure`].
pub const fn classify_available_ratio_bps(available_bps: u32) -> HostMemoryPressure {
    if available_bps < HOST_PRESSURE_CRITICAL_BPS {
        HostMemoryPressure::Critical
    } else if available_bps < HOST_PRESSURE_WARN_BPS {
        HostMemoryPressure::Warn
    } else {
        HostMemoryPressure::Normal
    }
}

/// Sample Mach VM statistics on macOS, or Linux memory availability and PSI.
/// Unavailable telemetry falls back to [`HostMemoryPressure::Normal`].
pub fn sample_host_pressure() -> HostMemoryPressure {
    #[cfg(target_os = "macos")]
    {
        sample_host_pressure_macos().unwrap_or(HostMemoryPressure::Normal)
    }
    #[cfg(target_os = "linux")]
    {
        let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let pressure = std::fs::read_to_string("/proc/pressure/memory").unwrap_or_default();
        linux_host_pressure(&meminfo, &pressure)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        HostMemoryPressure::Normal
    }
}

/// Combine Linux `MemAvailable / MemTotal` with ten-second PSI averages.
/// At least 10% partial stalls warn; at least 5% full stalls are critical.
/// Either signal can raise pressure; missing PSI never hides low available memory.
/// These are host-wide signals, not a replacement for a launcher's cgroup limits.
pub fn linux_host_pressure(meminfo: &str, pressure: &str) -> HostMemoryPressure {
    fn kib(input: &str, name: &str) -> Option<u64> {
        let mut fields = input
            .lines()
            .find_map(|line| line.strip_prefix(name))?
            .split_whitespace();
        let value = fields.next()?.parse::<u64>().ok()?;
        (fields.next()? == "kB" && fields.next().is_none()).then_some(value)
    }
    fn average(input: &str, name: &str) -> Option<f64> {
        let line = input.lines().find_map(|line| line.strip_prefix(name))?;
        let value = line
            .split_whitespace()
            .find_map(|field| field.strip_prefix("avg10="))?
            .parse::<f64>()
            .ok()?;
        (value.is_finite() && (0.0..=100.0).contains(&value)).then_some(value)
    }
    let available = kib(meminfo, "MemAvailable:");
    let total = kib(meminfo, "MemTotal:");
    let ratio = match (available, total) {
        (Some(available), Some(total)) if total > 0 && available <= total => {
            ((u128::from(available) * 10_000) / u128::from(total)) as u32
        }
        _ => 10_000,
    };
    let available_pressure = classify_available_ratio_bps(ratio);
    if available_pressure == HostMemoryPressure::Critical
        || average(pressure, "full ").is_some_and(|value| value >= 5.0)
    {
        HostMemoryPressure::Critical
    } else if available_pressure == HostMemoryPressure::Warn
        || average(pressure, "some ").is_some_and(|value| value >= 10.0)
    {
        HostMemoryPressure::Warn
    } else {
        HostMemoryPressure::Normal
    }
}

#[cfg(test)]
mod linux_pressure_tests {
    use super::{HostMemoryPressure, linux_host_pressure};

    #[test]
    fn availability_and_stalls_independently_raise_pressure() {
        let normal = "MemTotal: 10000 kB\nMemAvailable: 7000 kB\n";
        assert_eq!(linux_host_pressure(normal, ""), HostMemoryPressure::Normal);
        assert_eq!(
            linux_host_pressure("MemTotal: 10000 kB\nMemAvailable: 1499 kB", ""),
            HostMemoryPressure::Warn
        );
        assert_eq!(
            linux_host_pressure("MemTotal: 10000 kB\nMemAvailable: 799 kB", ""),
            HostMemoryPressure::Critical
        );
        assert_eq!(
            linux_host_pressure(normal, "some avg10=10.00 avg60=0.00 total=42"),
            HostMemoryPressure::Warn
        );
        assert_eq!(
            linux_host_pressure(normal, "full avg10=5.00 avg60=0.00 total=42"),
            HostMemoryPressure::Critical
        );
        assert_eq!(
            linux_host_pressure("", "full avg10=5.00"),
            HostMemoryPressure::Critical
        );
    }

    #[test]
    fn malformed_or_unavailable_metrics_do_not_invent_pressure() {
        for meminfo in [
            "",
            "MemTotal: 0 kB\nMemAvailable: 0 kB",
            "MemTotal: 1 kB\nMemAvailable: 2 kB",
            "MemTotal: 100 bytes\nMemAvailable: 1 bytes",
        ] {
            for pressure in [
                "",
                "full avg10=NaN",
                "full avg10=inf",
                "full avg10=-1",
                "full avg10=101",
                "full avg60=100",
            ] {
                assert_eq!(
                    linux_host_pressure(meminfo, pressure),
                    HostMemoryPressure::Normal
                );
            }
        }
        let maximum = format!("MemTotal: {} kB\nMemAvailable: {} kB", u64::MAX, u64::MAX);
        assert_eq!(
            linux_host_pressure(&maximum, ""),
            HostMemoryPressure::Normal
        );
    }
}

#[cfg(target_os = "macos")]
fn sample_host_pressure_macos() -> Option<HostMemoryPressure> {
    use std::mem::MaybeUninit;

    // `libSystem.B.dylib` is always linked on macOS; declaring the three Mach
    // port functions directly avoids `libc`'s deprecated wrappers and ensures
    // we release the host port send right via `mach_port_deallocate`.
    unsafe extern "C" {
        static mach_task_self_: libc::mach_port_t;
        fn mach_host_self() -> libc::mach_port_t;
        fn mach_port_deallocate(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
        ) -> libc::kern_return_t;
    }

    // SAFETY: `mach_host_self` returns a Mach send right for the host port that
    // we explicitly release with `mach_port_deallocate` before returning.
    let host_port = unsafe { mach_host_self() };
    let mut stats = MaybeUninit::<libc::vm_statistics64>::zeroed();
    let mut count = libc::HOST_VM_INFO64_COUNT;

    // SAFETY: `stats` is valid writable storage sized for `vm_statistics64`,
    // `count` is initialized to `HOST_VM_INFO64_COUNT` in `integer_t` units,
    // and `host_port` is released immediately afterward.
    let kr = unsafe {
        let rc = libc::host_statistics64(
            host_port,
            libc::HOST_VM_INFO64,
            stats.as_mut_ptr().cast::<libc::integer_t>(),
            &mut count,
        );
        let _ = mach_port_deallocate(mach_task_self_, host_port);
        rc
    };

    if kr != libc::KERN_SUCCESS {
        return None;
    }

    // SAFETY: `host_statistics64` returned `KERN_SUCCESS` and populated `stats`.
    let vm = unsafe { stats.assume_init() };
    let free = u64::from(vm.free_count);
    let inactive = u64::from(vm.inactive_count);
    let active = u64::from(vm.active_count);
    let wired = u64::from(vm.wire_count);
    let speculative = u64::from(vm.speculative_count);
    let compressed = u64::from(vm.compressor_page_count);

    let available = free.saturating_add(inactive);
    let total = available
        .saturating_add(active)
        .saturating_add(wired)
        .saturating_add(speculative)
        .saturating_add(compressed);

    if total == 0 {
        return None;
    }

    let ratio_bps = available.saturating_mul(10_000) / total;
    let ratio_bps_u32 = u32::try_from(ratio_bps).unwrap_or(10_000);
    Some(classify_available_ratio_bps(ratio_bps_u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle_sample(cached_mib: u64, used_non_reclaimable_mib: u64) -> GuestMemorySample {
        let total_kib: u64 = 2048 * 1024;
        let available_kib = total_kib.saturating_sub(used_non_reclaimable_mib * 1024);
        GuestMemorySample {
            total_kib,
            available_kib,
            cached_kib: cached_mib * 1024,
            reclaimable_kib: 64 * 1024,
            psi_some_avg10_x100: 0,
            psi_full_avg10_x100: 0,
        }
    }

    #[test]
    fn enforces_15_second_quiet_grace_and_cancels_on_workload_restart() {
        let mut ctrl = MemoryController::new(MemoryControllerConfig::default());
        let sample = idle_sample(512, 128);

        // t=1_000ms: workloads drop to 0, grace begins.
        assert_eq!(
            ctrl.evaluate(sample, HostMemoryPressure::Normal, 0, 1_000),
            vec![MemoryAction::None]
        );
        assert_eq!(ctrl.quiet_since_ms(), Some(1_000));

        // t=15_999ms: still 1ms shy of 15s grace -> hot page cache untouched.
        assert_eq!(
            ctrl.evaluate(sample, HostMemoryPressure::Normal, 0, 15_999),
            vec![MemoryAction::None]
        );

        // Workload restarts before grace expires -> cancels quiet timer cleanly.
        assert_eq!(
            ctrl.evaluate(sample, HostMemoryPressure::Normal, 1, 15_999),
            vec![MemoryAction::None]
        );
        assert_eq!(ctrl.quiet_since_ms(), None);

        // Dropping back to 0 starts a fresh 15s grace window at t=20_000ms.
        assert_eq!(
            ctrl.evaluate(sample, HostMemoryPressure::Normal, 0, 20_000),
            vec![MemoryAction::None]
        );
        assert_eq!(
            ctrl.evaluate(sample, HostMemoryPressure::Normal, 0, 34_999),
            vec![MemoryAction::None]
        );

        // t=35_000ms: 15s elapsed -> page-cache reclaim + balloon inflation step.
        let actions = ctrl.evaluate(sample, HostMemoryPressure::Normal, 0, 35_000);
        assert_eq!(
            actions,
            vec![
                MemoryAction::Reclaim {
                    sync_first: false,
                    drop_caches: 1,
                    compact: true,
                },
                MemoryAction::AdjustBalloon {
                    target_balloon_mib: 4096 + 512,
                },
            ]
        );
        // Applied state has not changed yet until committed; desired reflects the new target.
        assert_eq!(ctrl.active_memory_mib(), 2048);
        assert_eq!(ctrl.desired_active_memory_mib(), 1536);

        ctrl.commit_actions(&actions, 35_000);
        assert_eq!(ctrl.active_memory_mib(), 1536);
    }

    #[test]
    fn normal_quiet_inflates_balloon_down_to_idle_floor() {
        let mut ctrl = MemoryController::new(MemoryControllerConfig::default());
        let sample = idle_sample(256, 120);

        ctrl.evaluate(sample, HostMemoryPressure::Normal, 0, 0);
        let mut t = 15_000;
        for _ in 0..10 {
            let actions = ctrl.evaluate(sample, HostMemoryPressure::Normal, 0, t);
            ctrl.commit_actions(&actions, t);
            t += 1_000;
        }
        assert_eq!(ctrl.active_memory_mib(), DEFAULT_IDLE_FLOOR_MIB);
        assert_eq!(ctrl.current_balloon_mib(), 6144 - DEFAULT_IDLE_FLOOR_MIB);
    }

    #[test]
    fn warn_and_critical_pressure_escalate_immediately_bypassing_grace() {
        let mut ctrl = MemoryController::new(MemoryControllerConfig::default());
        let sample = idle_sample(512, 120);

        // Start quiet at t=1000, then immediately hit Warn at t=1500 (inside grace!).
        assert_eq!(
            ctrl.evaluate(sample, HostMemoryPressure::Normal, 0, 1_000),
            vec![MemoryAction::None]
        );
        let warn_actions = ctrl.evaluate(sample, HostMemoryPressure::Warn, 0, 1_500);
        assert_eq!(
            warn_actions,
            vec![
                MemoryAction::Reclaim {
                    sync_first: true,
                    drop_caches: 3,
                    compact: true,
                },
                MemoryAction::AdjustBalloon {
                    target_balloon_mib: 6144 - DEFAULT_IDLE_FLOOR_MIB,
                },
            ]
        );
        ctrl.commit_actions(&warn_actions, 1_500);

        // Further escalation to Critical shrinks to critical_floor_mib.
        let crit_actions = ctrl.evaluate(sample, HostMemoryPressure::Critical, 0, 2_000);
        assert!(crit_actions.contains(&MemoryAction::AdjustBalloon {
            target_balloon_mib: 6144 - DEFAULT_CRITICAL_FLOOR_MIB,
        }));
        ctrl.commit_actions(&crit_actions, 2_000);
        assert_eq!(ctrl.active_memory_mib(), DEFAULT_CRITICAL_FLOOR_MIB);
    }

    #[test]
    fn active_workload_pressure_deflates_balloon_in_512_mib_steps_and_scales_vcpus() {
        let mut ctrl = MemoryController::new(MemoryControllerConfig::default());
        assert_eq!(ctrl.current_balloon_mib(), 4096);
        assert_eq!(ctrl.online_vcpus(), 2);

        let pressured = GuestMemorySample {
            total_kib: 2048 * 1024,
            available_kib: 512 * 1024,
            cached_kib: 128 * 1024,
            reclaimable_kib: 32 * 1024,
            psi_some_avg10_x100: 500,
            psi_full_avg10_x100: 0,
        };

        let first = ctrl.evaluate(pressured, HostMemoryPressure::Normal, 2, 1_000);
        assert_eq!(
            first,
            vec![
                MemoryAction::AdjustBalloon {
                    target_balloon_mib: 3584,
                },
                MemoryAction::ScaleVcpus {
                    target_online_vcpus: 4,
                },
            ]
        );
        ctrl.commit_actions(&first, 1_000);

        // Low available watermark also drives deflation in 512 MiB steps until 0 (max_memory_mib).
        let low_avail = GuestMemorySample {
            total_kib: 2048 * 1024,
            available_kib: 128 * 1024,
            cached_kib: 64 * 1024,
            reclaimable_kib: 16 * 1024,
            psi_some_avg10_x100: 0,
            psi_full_avg10_x100: 0,
        };
        let mut expected = 3584u32;
        while expected > 0 {
            expected = expected.saturating_sub(512);
            let step = ctrl.evaluate(low_avail, HostMemoryPressure::Normal, 2, 2_000);
            assert_eq!(
                step,
                vec![MemoryAction::AdjustBalloon {
                    target_balloon_mib: expected,
                }]
            );
            ctrl.commit_actions(&step, 2_000);
        }
        assert_eq!(ctrl.active_memory_mib(), 6144);
        assert_eq!(
            ctrl.evaluate(low_avail, HostMemoryPressure::Normal, 2, 3_000),
            vec![MemoryAction::None]
        );
    }

    #[test]
    fn partial_failures_preserve_applied_state_and_retry_uncommitted_actions() {
        let mut ctrl = MemoryController::new(MemoryControllerConfig::default());
        // First scale up to 2560 MiB / 4 vCPUs and commit both.
        let pressured = GuestMemorySample {
            total_kib: 2048 * 1024,
            available_kib: 128 * 1024,
            cached_kib: 512 * 1024,
            reclaimable_kib: 64 * 1024,
            psi_some_avg10_x100: 600,
            psi_full_avg10_x100: 0,
        };
        let up = ctrl.evaluate(pressured, HostMemoryPressure::Normal, 1, 1_000);
        // Simulate memory resize failing before vCPU scale: commit nothing.
        assert_eq!(ctrl.active_memory_mib(), 2048);
        assert_eq!(ctrl.online_vcpus(), 2);
        assert_eq!(ctrl.desired_active_memory_mib(), 2560);
        assert_eq!(ctrl.desired_online_vcpus(), 4);
        // Next tick retries exact same 512 MiB step (2560, not skipped to 3072) + vCPU scale.
        assert_eq!(
            ctrl.evaluate(pressured, HostMemoryPressure::Normal, 1, 1_100),
            up
        );

        // Now simulate memory resize succeeding, vCPU scale failing.
        ctrl.commit_memory_resize(2560);
        assert_eq!(ctrl.active_memory_mib(), 2560);
        assert_eq!(ctrl.online_vcpus(), 2);
        // Next tick retries vCPU scale without losing track of 2 -> 4.
        let retry_vcpu = ctrl.evaluate(pressured, HostMemoryPressure::Normal, 1, 1_200);
        assert!(retry_vcpu.contains(&MemoryAction::ScaleVcpus {
            target_online_vcpus: 4,
        }));
        ctrl.commit_vcpu_scale(4);
        assert_eq!(ctrl.online_vcpus(), 4);

        // Now go idle under Warn pressure: emits Reclaim + AdjustBalloon + ScaleVcpus.
        let sample = idle_sample(512, 120);
        let warn1 = ctrl.evaluate(sample, HostMemoryPressure::Warn, 0, 2_000);
        assert_eq!(warn1.len(), 3);
        // Simulate Reclaim failing -> nothing committed, including reclaim cooldown.
        assert_eq!(ctrl.last_reclaim_ms(), None);
        assert_eq!(
            ctrl.evaluate(sample, HostMemoryPressure::Warn, 0, 2_100),
            warn1
        );

        // Simulate Reclaim succeeding, AdjustBalloon failing.
        ctrl.commit_reclaim(3, 2_100);
        assert_eq!(ctrl.last_reclaim_ms(), Some(2_100));
        let warn2 = ctrl.evaluate(sample, HostMemoryPressure::Warn, 0, 2_200);
        assert_eq!(
            warn2,
            vec![
                MemoryAction::AdjustBalloon {
                    target_balloon_mib: 6144 - DEFAULT_IDLE_FLOOR_MIB,
                },
                MemoryAction::ScaleVcpus {
                    target_online_vcpus: 2,
                },
            ]
        );

        // Simulate AdjustBalloon succeeding, ScaleVcpus failing.
        ctrl.commit_memory_resize(DEFAULT_IDLE_FLOOR_MIB);
        assert_eq!(ctrl.active_memory_mib(), DEFAULT_IDLE_FLOOR_MIB);
        assert_eq!(ctrl.online_vcpus(), 4);
        let warn3 = ctrl.evaluate(sample, HostMemoryPressure::Warn, 0, 2_300);
        assert_eq!(
            warn3,
            vec![MemoryAction::ScaleVcpus {
                target_online_vcpus: 2,
            }]
        );

        // Commit vCPU scale -> fully converged.
        ctrl.commit_vcpu_scale(2);
        assert_eq!(ctrl.online_vcpus(), 2);
        assert_eq!(
            ctrl.evaluate(sample, HostMemoryPressure::Warn, 0, 2_400),
            vec![MemoryAction::None]
        );
    }

    #[test]
    fn protocol_conversion_helpers_bridge_cap_memory() {
        let response = Response::MemoryStats {
            total_kib: 2_097_152,
            available_kib: 1_048_576,
            free_kib: 524_288,
            buffers_kib: 65_536,
            cached_kib: 393_216,
            reclaimable_kib: 65_536,
            psi_some_avg10_x100: 625,
            psi_full_avg10_x100: 10,
        };
        let sample = GuestMemorySample::from_protocol_response(&response).unwrap();
        assert_eq!(sample.psi_some_avg10_x100, 625);
        assert_eq!(sample.cached_kib, 393_216);

        let reclaim = MemoryAction::Reclaim {
            sync_first: true,
            drop_caches: 3,
            compact: true,
        };
        assert_eq!(
            reclaim.to_protocol_reclaim(),
            Some(Request::MemoryReclaim {
                sync_first: true,
                drop_caches: 3,
                compact: true,
            })
        );
    }

    #[test]
    fn host_pressure_classifier_and_sampler_behave_cleanly() {
        assert_eq!(
            classify_available_ratio_bps(500),
            HostMemoryPressure::Critical
        );
        assert_eq!(
            classify_available_ratio_bps(1_000),
            HostMemoryPressure::Warn
        );
        assert_eq!(
            classify_available_ratio_bps(2_500),
            HostMemoryPressure::Normal
        );

        let sampled = sample_host_pressure();
        assert!(matches!(
            sampled,
            HostMemoryPressure::Normal | HostMemoryPressure::Warn | HostMemoryPressure::Critical
        ));
    }
}
