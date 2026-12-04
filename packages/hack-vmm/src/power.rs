//! Deterministic idle freeze/thaw and post-thaw `CAP_POWER` clock sync state machine.
//!
//! Manages the microVM power lifecycle without performing I/O inside the state
//! machine:
//!
//! ```text
//! Running ──(idle >= idle_freeze_delay_ms)──> Quiescing ──(quiesced/timeout)──> Frozen
//!    ▲                                            │                               │
//!    ├──────(active_workloads > 0 or socket)──────┘                               │
//!    │                                                                            │
//!    └──────────(on_clock_synced)─────────── Thawing { sync_clock_ns } <─(socket)─┘
//! ```
//!
//! Incoming socket activity ([`PowerController::on_socket_activity`]) while
//! [`PowerState::Frozen`] immediately emits [`PowerAction::ThawVcpus`] followed
//! by [`PowerAction::SyncClock`], which converts directly to
//! `hack_vm_protocol::Request::SyncClock` (`CAP_POWER`).

use hack_vm_protocol::Request;
use serde::{Deserialize, Serialize};

/// Default idle duration before starting guest quiesce (`60 seconds`).
pub const DEFAULT_IDLE_FREEZE_DELAY_MS: u64 = 60_000;
/// Default maximum time to wait for guest quiesce acknowledgment before freezing (`5 seconds`).
pub const DEFAULT_QUIESCE_TIMEOUT_MS: u64 = 5_000;

/// Power lifecycle state of a Hack-owned microVM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PowerState {
    /// Guest vCPUs are scheduled and executing normally.
    Running,
    /// Guest is flushing buffers and preparing for vCPU pause.
    Quiescing,
    /// Guest vCPUs are frozen; host waits for socket wake or explicit thaw.
    Frozen,
    /// Guest vCPUs have resumed and await post-thaw `CLOCK_REALTIME` sync.
    Thawing {
        /// Host Unix timestamp in nanoseconds sent via `CAP_POWER` `SyncClock`.
        sync_clock_ns: u64,
    },
}

/// Concrete power management action emitted by [`PowerController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PowerAction {
    /// No transition or side effect required.
    None,
    /// Ask the guest agent to flush dirty filesystem state before freeze.
    QuiesceGuest,
    /// Pause all guest vCPUs via the hypervisor.
    FreezeVcpus,
    /// Resume all guest vCPUs via the hypervisor.
    ThawVcpus,
    /// Synchronize guest `CLOCK_REALTIME` to host wall clock (`CAP_POWER`).
    SyncClock {
        /// Host Unix wall-clock timestamp in nanoseconds.
        host_unix_ns: u64,
    },
}

impl PowerAction {
    /// Convert [`PowerAction::SyncClock`] into a `hack-vm-protocol` v2
    /// [`Request::SyncClock`] message.
    pub const fn to_protocol_request(self) -> Option<Request> {
        match self {
            Self::SyncClock { host_unix_ns } => Some(Request::SyncClock { host_unix_ns }),
            _ => None,
        }
    }
}

/// Configurable timeouts for [`PowerController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerControllerConfig {
    /// Continuous idle duration (0 active workloads) in milliseconds before quiesce.
    pub idle_freeze_delay_ms: u64,
    /// Fallback duration in milliseconds before freezing if quiesce ack is not received.
    pub quiesce_timeout_ms: u64,
}

impl Default for PowerControllerConfig {
    fn default() -> Self {
        Self {
            idle_freeze_delay_ms: DEFAULT_IDLE_FREEZE_DELAY_MS,
            quiesce_timeout_ms: DEFAULT_QUIESCE_TIMEOUT_MS,
        }
    }
}

/// Deterministic freeze/thaw and post-thaw clock synchronization controller.
#[derive(Debug, Clone)]
pub struct PowerController {
    config: PowerControllerConfig,
    state: PowerState,
    idle_since_ms: Option<u64>,
    quiescing_since_ms: Option<u64>,
}

impl PowerController {
    /// Construct a new [`PowerController`] starting in [`PowerState::Running`].
    pub const fn new(config: PowerControllerConfig) -> Self {
        Self {
            config,
            state: PowerState::Running,
            idle_since_ms: None,
            quiescing_since_ms: None,
        }
    }

    /// Return the current [`PowerState`].
    pub const fn state(&self) -> PowerState {
        self.state
    }

    /// Return the controller configuration.
    pub const fn config(&self) -> PowerControllerConfig {
        self.config
    }

    /// Return when the current continuous idle window started, if any.
    pub const fn idle_since_ms(&self) -> Option<u64> {
        self.idle_since_ms
    }

    /// Advance the power state machine on a periodic monotonic timer tick.
    pub fn tick(&mut self, active_workloads: u32, now_ms: u64) -> Vec<PowerAction> {
        match self.state {
            PowerState::Running => {
                if active_workloads > 0 {
                    self.idle_since_ms = None;
                    return vec![PowerAction::None];
                }
                let since = *self.idle_since_ms.get_or_insert(now_ms);
                if now_ms.saturating_sub(since) >= self.config.idle_freeze_delay_ms {
                    self.state = PowerState::Quiescing;
                    self.quiescing_since_ms = Some(now_ms);
                    vec![PowerAction::QuiesceGuest]
                } else {
                    vec![PowerAction::None]
                }
            }
            PowerState::Quiescing => {
                if active_workloads > 0 {
                    self.state = PowerState::Running;
                    self.idle_since_ms = None;
                    self.quiescing_since_ms = None;
                    return vec![PowerAction::None];
                }
                let since = *self.quiescing_since_ms.get_or_insert(now_ms);
                if now_ms.saturating_sub(since) >= self.config.quiesce_timeout_ms {
                    self.state = PowerState::Frozen;
                    self.quiescing_since_ms = None;
                    vec![PowerAction::FreezeVcpus]
                } else {
                    vec![PowerAction::None]
                }
            }
            PowerState::Frozen | PowerState::Thawing { .. } => vec![PowerAction::None],
        }
    }

    /// Notify the controller that guest quiesce completed cleanly.
    pub fn on_quiesce_complete(&mut self) -> Vec<PowerAction> {
        if self.state == PowerState::Quiescing {
            self.state = PowerState::Frozen;
            self.quiescing_since_ms = None;
            vec![PowerAction::FreezeVcpus]
        } else {
            vec![PowerAction::None]
        }
    }

    /// Handle incoming host socket / vsock activity requiring a live guest.
    ///
    /// - If [`PowerState::Frozen`], transitions to
    ///   [`PowerState::Thawing`] and emits [`PowerAction::ThawVcpus`] followed
    ///   by [`PowerAction::SyncClock`].
    /// - If [`PowerState::Quiescing`], aborts quiesce and returns immediately
    ///   to [`PowerState::Running`].
    /// - If [`PowerState::Running`], resets the idle timer.
    /// - If already [`PowerState::Thawing`], avoids duplicate thaw actions.
    pub fn on_socket_activity(&mut self, host_unix_ns: u64) -> Vec<PowerAction> {
        self.idle_since_ms = None;
        self.quiescing_since_ms = None;

        match self.state {
            PowerState::Running => vec![PowerAction::None],
            PowerState::Quiescing => {
                self.state = PowerState::Running;
                vec![PowerAction::None]
            }
            PowerState::Frozen => {
                self.state = PowerState::Thawing {
                    sync_clock_ns: host_unix_ns,
                };
                vec![
                    PowerAction::ThawVcpus,
                    PowerAction::SyncClock { host_unix_ns },
                ]
            }
            PowerState::Thawing { .. } => vec![PowerAction::None],
        }
    }

    /// Complete the thaw transition once `hack-vm-agent` replies with
    /// `Response::ClockSynced`.
    pub fn on_clock_synced(&mut self) -> PowerState {
        if matches!(self.state, PowerState::Thawing { .. }) {
            self.state = PowerState::Running;
            self.idle_since_ms = None;
        }
        self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_freeze_thaw_and_clock_sync_lifecycle() {
        let mut ctrl = PowerController::new(PowerControllerConfig {
            idle_freeze_delay_ms: 60_000,
            quiesce_timeout_ms: 5_000,
        });
        assert_eq!(ctrl.state(), PowerState::Running);

        // Idle starts at t=1_000.
        assert_eq!(ctrl.tick(0, 1_000), vec![PowerAction::None]);
        assert_eq!(ctrl.tick(0, 60_999), vec![PowerAction::None]);
        assert_eq!(ctrl.state(), PowerState::Running);

        // At t=61_000 (60s idle), transitions to Quiescing.
        assert_eq!(ctrl.tick(0, 61_000), vec![PowerAction::QuiesceGuest]);
        assert_eq!(ctrl.state(), PowerState::Quiescing);

        // Guest quiesce completes -> Frozen.
        assert_eq!(ctrl.on_quiesce_complete(), vec![PowerAction::FreezeVcpus]);
        assert_eq!(ctrl.state(), PowerState::Frozen);

        // Incoming socket activity wakes immediately and emits SyncClock (CAP_POWER).
        let wake_ns = 1_765_000_000_123_456_789u64;
        let wake_actions = ctrl.on_socket_activity(wake_ns);
        assert_eq!(
            wake_actions,
            vec![
                PowerAction::ThawVcpus,
                PowerAction::SyncClock {
                    host_unix_ns: wake_ns,
                },
            ]
        );
        assert_eq!(
            ctrl.state(),
            PowerState::Thawing {
                sync_clock_ns: wake_ns
            }
        );
        assert_eq!(
            wake_actions[1].to_protocol_request(),
            Some(Request::SyncClock {
                host_unix_ns: wake_ns
            })
        );

        // Duplicate socket activity while thawing does not emit duplicate ThawVcpus.
        assert_eq!(
            ctrl.on_socket_activity(wake_ns + 1_000),
            vec![PowerAction::None]
        );

        // Clock sync ack completes transition back to Running.
        assert_eq!(ctrl.on_clock_synced(), PowerState::Running);
    }

    #[test]
    fn quiesce_aborts_on_socket_activity_and_times_out_when_unacked() {
        let mut ctrl = PowerController::new(PowerControllerConfig {
            idle_freeze_delay_ms: 10_000,
            quiesce_timeout_ms: 2_000,
        });

        ctrl.tick(0, 0);
        assert_eq!(ctrl.tick(0, 10_000), vec![PowerAction::QuiesceGuest]);
        assert_eq!(ctrl.state(), PowerState::Quiescing);

        // Socket activity aborts quiesce cleanly.
        assert_eq!(ctrl.on_socket_activity(12345), vec![PowerAction::None]);
        assert_eq!(ctrl.state(), PowerState::Running);

        // Enter quiescing again and let quiesce timeout expire -> freezes cleanly.
        ctrl.tick(0, 20_000);
        assert_eq!(ctrl.tick(0, 30_000), vec![PowerAction::QuiesceGuest]);
        assert_eq!(ctrl.tick(0, 31_999), vec![PowerAction::None]);
        assert_eq!(ctrl.tick(0, 32_000), vec![PowerAction::FreezeVcpus]);
        assert_eq!(ctrl.state(), PowerState::Frozen);
    }

    #[test]
    fn socket_activity_while_running_resets_idle_timer() {
        let mut ctrl = PowerController::new(PowerControllerConfig::default());
        ctrl.tick(0, 1_000);
        assert_eq!(ctrl.idle_since_ms(), Some(1_000));

        assert_eq!(ctrl.on_socket_activity(999), vec![PowerAction::None]);
        assert_eq!(ctrl.idle_since_ms(), None);

        // Must wait a full 60s from the next idle observation.
        ctrl.tick(0, 50_000);
        assert_eq!(ctrl.tick(0, 109_999), vec![PowerAction::None]);
        assert_eq!(ctrl.tick(0, 110_000), vec![PowerAction::QuiesceGuest]);
    }
}
