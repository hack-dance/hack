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

/// Outstanding host/guest power side effect awaiting acknowledgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum PendingPowerStep {
    /// `FreezeVcpus` (`pause()`) was emitted and awaits [`PowerController::on_vcpus_frozen`].
    Pause,
    /// `ThawVcpus` (`resume()`) was emitted and awaits [`PowerController::on_vcpus_thawed`].
    Resume {
        /// Optional host Unix wall-clock timestamp queued for post-thaw `SyncClock`.
        sync_clock_ns: Option<u64>,
    },
    /// `SyncClock` was emitted after vCPU resume and awaits [`PowerController::on_clock_synced`].
    SyncClock {
        /// Host Unix wall-clock timestamp in nanoseconds.
        sync_clock_ns: u64,
    },
}

/// Deterministic freeze/thaw and post-thaw clock synchronization controller.
///
/// State transitions across host/guest RPC boundaries (`Quiescing -> Frozen`,
/// `Frozen -> Thawing`, `Thawing -> Running`) are only committed once the
/// caller acknowledges the underlying side effect via
/// [`Self::on_vcpus_frozen`], [`Self::on_vcpus_thawed`], or
/// [`Self::on_clock_synced`]. Transient transport or guest RPC errors therefore
/// leave the failed step pending so the next tick or wake retries it cleanly
/// rather than stranding the VM power state.
#[derive(Debug, Clone)]
pub struct PowerController {
    config: PowerControllerConfig,
    state: PowerState,
    pending_step: Option<PendingPowerStep>,
    idle_since_ms: Option<u64>,
    quiescing_since_ms: Option<u64>,
}

impl PowerController {
    /// Construct a new [`PowerController`] starting in [`PowerState::Running`].
    pub const fn new(config: PowerControllerConfig) -> Self {
        Self {
            config,
            state: PowerState::Running,
            pending_step: None,
            idle_since_ms: None,
            quiescing_since_ms: None,
        }
    }

    /// Return the current committed [`PowerState`].
    pub const fn state(&self) -> PowerState {
        self.state
    }

    /// Return the currently pending (unacknowledged) power transition step, if any.
    pub const fn pending_step(&self) -> Option<PendingPowerStep> {
        self.pending_step
    }

    /// Return whether a `FreezeVcpus` (`pause()`) attempt is currently pending acknowledgement.
    pub const fn is_pause_pending(&self) -> bool {
        matches!(self.pending_step, Some(PendingPowerStep::Pause))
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
                    self.idle_since_ms = None;
                    self.quiescing_since_ms = None;
                    return match self.pending_step {
                        None => {
                            self.state = PowerState::Running;
                            vec![PowerAction::None]
                        }
                        Some(PendingPowerStep::Pause) => {
                            // A prior pause attempt failed or was ambiguous; emit
                            // `ThawVcpus` to reconcile the VMM before returning to Running.
                            self.pending_step = Some(PendingPowerStep::Resume {
                                sync_clock_ns: None,
                            });
                            vec![PowerAction::ThawVcpus]
                        }
                        Some(PendingPowerStep::Resume {
                            sync_clock_ns: Some(host_unix_ns),
                        }) => vec![
                            PowerAction::ThawVcpus,
                            PowerAction::SyncClock { host_unix_ns },
                        ],
                        Some(PendingPowerStep::Resume {
                            sync_clock_ns: None,
                        }) => vec![PowerAction::ThawVcpus],
                        Some(PendingPowerStep::SyncClock { sync_clock_ns }) => {
                            vec![PowerAction::SyncClock {
                                host_unix_ns: sync_clock_ns,
                            }]
                        }
                    };
                }

                match self.pending_step {
                    Some(PendingPowerStep::Pause) => {
                        // Retry previously failed `FreezeVcpus` immediately.
                        return vec![PowerAction::FreezeVcpus];
                    }
                    Some(PendingPowerStep::Resume {
                        sync_clock_ns: Some(host_unix_ns),
                    }) => {
                        return vec![
                            PowerAction::ThawVcpus,
                            PowerAction::SyncClock { host_unix_ns },
                        ];
                    }
                    Some(PendingPowerStep::Resume {
                        sync_clock_ns: None,
                    }) => {
                        return vec![PowerAction::ThawVcpus];
                    }
                    Some(PendingPowerStep::SyncClock { sync_clock_ns }) => {
                        return vec![PowerAction::SyncClock {
                            host_unix_ns: sync_clock_ns,
                        }];
                    }
                    None => {}
                }

                let since = *self.quiescing_since_ms.get_or_insert(now_ms);
                if now_ms.saturating_sub(since) >= self.config.quiesce_timeout_ms {
                    self.quiescing_since_ms = None;
                    self.pending_step = Some(PendingPowerStep::Pause);
                    vec![PowerAction::FreezeVcpus]
                } else {
                    vec![PowerAction::None]
                }
            }
            PowerState::Frozen => match self.pending_step {
                Some(PendingPowerStep::Resume {
                    sync_clock_ns: Some(host_unix_ns),
                }) => vec![
                    PowerAction::ThawVcpus,
                    PowerAction::SyncClock { host_unix_ns },
                ],
                Some(PendingPowerStep::Resume {
                    sync_clock_ns: None,
                }) => vec![PowerAction::ThawVcpus],
                _ => vec![PowerAction::None],
            },
            PowerState::Thawing { .. } => vec![PowerAction::None],
        }
    }

    /// Notify the controller that guest quiesce completed cleanly and emit
    /// [`PowerAction::FreezeVcpus`].
    ///
    /// Does **not** transition to [`PowerState::Frozen`] until
    /// [`Self::on_vcpus_frozen`] acknowledges that the hypervisor `pause()` RPC
    /// succeeded.
    pub fn on_quiesce_complete(&mut self) -> Vec<PowerAction> {
        if self.state == PowerState::Quiescing
            && matches!(self.pending_step, None | Some(PendingPowerStep::Pause))
        {
            self.quiescing_since_ms = None;
            self.pending_step = Some(PendingPowerStep::Pause);
            vec![PowerAction::FreezeVcpus]
        } else {
            vec![PowerAction::None]
        }
    }

    /// Commit the transition to [`PowerState::Frozen`] after the hypervisor
    /// `pause()` RPC succeeds.
    pub fn on_vcpus_frozen(&mut self) -> PowerState {
        if self.state == PowerState::Quiescing && self.pending_step == Some(PendingPowerStep::Pause)
        {
            self.state = PowerState::Frozen;
            self.quiescing_since_ms = None;
            self.pending_step = None;
        }
        self.state
    }

    /// Handle incoming host socket / vsock activity requiring a live guest.
    ///
    /// - If [`PowerState::Frozen`], marks [`PendingPowerStep::Resume`] without
    ///   leaving [`PowerState::Frozen`] until [`Self::on_vcpus_thawed`] is
    ///   acknowledged, and emits [`PowerAction::ThawVcpus`] followed by
    ///   [`PowerAction::SyncClock`].
    /// - If [`PowerState::Quiescing`] with no pause attempted yet, aborts
    ///   quiesce and returns immediately to [`PowerState::Running`].
    /// - If [`PowerState::Quiescing`] after a failed/ambiguous pause attempt,
    ///   emits [`PowerAction::ThawVcpus`] + [`PowerAction::SyncClock`] to
    ///   reconcile the hypervisor state before returning to Running.
    /// - If [`PowerState::Running`], resets the idle timer.
    /// - If [`PowerState::Thawing`] (`resume()` already succeeded but
    ///   `SyncClock` has not been acknowledged yet), refreshes the target
    ///   timestamp and emits [`PowerAction::SyncClock`] (without duplicating
    ///   [`PowerAction::ThawVcpus`]).
    pub fn on_socket_activity(&mut self, host_unix_ns: u64) -> Vec<PowerAction> {
        self.idle_since_ms = None;
        self.quiescing_since_ms = None;

        match self.state {
            PowerState::Running => vec![PowerAction::None],
            PowerState::Quiescing => {
                if self.pending_step.is_none() {
                    self.state = PowerState::Running;
                    vec![PowerAction::None]
                } else {
                    self.pending_step = Some(PendingPowerStep::Resume {
                        sync_clock_ns: Some(host_unix_ns),
                    });
                    vec![
                        PowerAction::ThawVcpus,
                        PowerAction::SyncClock { host_unix_ns },
                    ]
                }
            }
            PowerState::Frozen => {
                self.pending_step = Some(PendingPowerStep::Resume {
                    sync_clock_ns: Some(host_unix_ns),
                });
                vec![
                    PowerAction::ThawVcpus,
                    PowerAction::SyncClock { host_unix_ns },
                ]
            }
            PowerState::Thawing {
                ref mut sync_clock_ns,
            } => {
                *sync_clock_ns = host_unix_ns;
                self.pending_step = Some(PendingPowerStep::SyncClock {
                    sync_clock_ns: host_unix_ns,
                });
                vec![PowerAction::SyncClock { host_unix_ns }]
            }
        }
    }

    /// Acknowledge that the hypervisor `resume()` RPC succeeded.
    ///
    /// When `sync_clock_ns` (or the pending resume's queued timestamp) is
    /// `Some(ns)`, transitions to [`PowerState::Thawing`] with
    /// [`PendingPowerStep::SyncClock`] pending. Otherwise transitions directly
    /// to [`PowerState::Running`].
    pub fn on_vcpus_thawed(&mut self, sync_clock_ns: Option<u64>) -> PowerState {
        let can_commit = matches!(self.pending_step, Some(PendingPowerStep::Resume { .. }))
            || self.state == PowerState::Frozen
            || (self.state == PowerState::Quiescing
                && self.pending_step == Some(PendingPowerStep::Pause));
        if !can_commit {
            return self.state;
        }

        let effective_ns = match self.pending_step {
            Some(PendingPowerStep::Resume {
                sync_clock_ns: pending_ns,
            }) => sync_clock_ns.or(pending_ns),
            _ => sync_clock_ns,
        };

        if let Some(ns) = effective_ns {
            self.state = PowerState::Thawing { sync_clock_ns: ns };
            self.pending_step = Some(PendingPowerStep::SyncClock { sync_clock_ns: ns });
        } else {
            self.state = PowerState::Running;
            self.pending_step = None;
            self.idle_since_ms = None;
            self.quiescing_since_ms = None;
        }
        self.state
    }

    /// Complete the thaw transition once `hack-vm-agent` replies with
    /// `Response::ClockSynced`.
    pub fn on_clock_synced(&mut self) -> PowerState {
        if matches!(self.state, PowerState::Thawing { .. }) {
            self.state = PowerState::Running;
            self.pending_step = None;
            self.idle_since_ms = None;
            self.quiescing_since_ms = None;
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
        assert_eq!(ctrl.pending_step(), None);

        // Idle starts at t=1_000.
        assert_eq!(ctrl.tick(0, 1_000), vec![PowerAction::None]);
        assert_eq!(ctrl.tick(0, 60_999), vec![PowerAction::None]);
        assert_eq!(ctrl.state(), PowerState::Running);

        // At t=61_000 (60s idle), transitions to Quiescing.
        assert_eq!(ctrl.tick(0, 61_000), vec![PowerAction::QuiesceGuest]);
        assert_eq!(ctrl.state(), PowerState::Quiescing);

        // Guest quiesce completes -> emits FreezeVcpus but stays Quiescing until pause ack.
        assert_eq!(ctrl.on_quiesce_complete(), vec![PowerAction::FreezeVcpus]);
        assert_eq!(ctrl.state(), PowerState::Quiescing);
        assert_eq!(ctrl.pending_step(), Some(PendingPowerStep::Pause));

        // Hypervisor pause acknowledgement commits Frozen.
        assert_eq!(ctrl.on_vcpus_frozen(), PowerState::Frozen);
        assert_eq!(ctrl.state(), PowerState::Frozen);
        assert_eq!(ctrl.pending_step(), None);

        // Incoming socket activity emits ThawVcpus + SyncClock while staying Frozen until resume ack.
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
        assert_eq!(ctrl.state(), PowerState::Frozen);
        assert_eq!(
            ctrl.pending_step(),
            Some(PendingPowerStep::Resume {
                sync_clock_ns: Some(wake_ns),
            })
        );
        assert_eq!(
            wake_actions[1].to_protocol_request(),
            Some(Request::SyncClock {
                host_unix_ns: wake_ns
            })
        );

        // Once resume() succeeds, state transitions to Thawing awaiting SyncClock.
        assert_eq!(
            ctrl.on_vcpus_thawed(Some(wake_ns)),
            PowerState::Thawing {
                sync_clock_ns: wake_ns,
            }
        );
        assert_eq!(
            ctrl.pending_step(),
            Some(PendingPowerStep::SyncClock {
                sync_clock_ns: wake_ns,
            })
        );

        // Socket activity while thawing does not emit duplicate ThawVcpus; it retries SyncClock with fresh time.
        let retry_ns = wake_ns + 1_000;
        assert_eq!(
            ctrl.on_socket_activity(retry_ns),
            vec![PowerAction::SyncClock {
                host_unix_ns: retry_ns,
            }]
        );
        assert_eq!(
            ctrl.state(),
            PowerState::Thawing {
                sync_clock_ns: retry_ns,
            }
        );

        // Clock sync ack completes transition back to Running.
        assert_eq!(ctrl.on_clock_synced(), PowerState::Running);
        assert_eq!(ctrl.pending_step(), None);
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

        // Socket activity aborts quiesce cleanly before any pause attempt.
        assert_eq!(ctrl.on_socket_activity(12345), vec![PowerAction::None]);
        assert_eq!(ctrl.state(), PowerState::Running);

        // Enter quiescing again and let quiesce timeout expire -> emits FreezeVcpus.
        ctrl.tick(0, 20_000);
        assert_eq!(ctrl.tick(0, 30_000), vec![PowerAction::QuiesceGuest]);
        assert_eq!(ctrl.tick(0, 31_999), vec![PowerAction::None]);
        assert_eq!(ctrl.tick(0, 32_000), vec![PowerAction::FreezeVcpus]);
        // Remains Quiescing with PendingPowerStep::Pause until acknowledged.
        assert_eq!(ctrl.state(), PowerState::Quiescing);
        assert_eq!(ctrl.pending_step(), Some(PendingPowerStep::Pause));

        // If pause fails, subsequent idle tick retries FreezeVcpus immediately.
        assert_eq!(ctrl.tick(0, 32_100), vec![PowerAction::FreezeVcpus]);
        assert_eq!(ctrl.state(), PowerState::Quiescing);

        // Once pause succeeds, commits Frozen.
        assert_eq!(ctrl.on_vcpus_frozen(), PowerState::Frozen);
        assert_eq!(ctrl.state(), PowerState::Frozen);
        assert_eq!(ctrl.pending_step(), None);
    }

    #[test]
    fn failed_resume_and_failed_clock_sync_retry_without_stranding_state() {
        let mut ctrl = PowerController::new(PowerControllerConfig {
            idle_freeze_delay_ms: 1_000,
            quiesce_timeout_ms: 500,
        });

        ctrl.tick(0, 0);
        assert_eq!(ctrl.tick(0, 1_000), vec![PowerAction::QuiesceGuest]);
        assert_eq!(ctrl.on_quiesce_complete(), vec![PowerAction::FreezeVcpus]);
        assert_eq!(ctrl.on_vcpus_frozen(), PowerState::Frozen);

        // First wake fails during resume() -> state remains Frozen, not Thawing.
        let ns1 = 1_770_000_000_000_000_000u64;
        assert_eq!(
            ctrl.on_socket_activity(ns1),
            vec![
                PowerAction::ThawVcpus,
                PowerAction::SyncClock { host_unix_ns: ns1 },
            ]
        );
        assert_eq!(ctrl.state(), PowerState::Frozen);

        // Second wake retries BOTH ThawVcpus and SyncClock with the fresher timestamp.
        let ns2 = ns1 + 5_000;
        assert_eq!(
            ctrl.on_socket_activity(ns2),
            vec![
                PowerAction::ThawVcpus,
                PowerAction::SyncClock { host_unix_ns: ns2 },
            ]
        );
        // Resume succeeds, but SyncClock fails -> state is Thawing with SyncClock pending.
        assert_eq!(
            ctrl.on_vcpus_thawed(Some(ns2)),
            PowerState::Thawing { sync_clock_ns: ns2 }
        );

        // Third wake retries ONLY SyncClock (no duplicate ThawVcpus).
        let ns3 = ns2 + 5_000;
        assert_eq!(
            ctrl.on_socket_activity(ns3),
            vec![PowerAction::SyncClock { host_unix_ns: ns3 }]
        );
        assert_eq!(ctrl.state(), PowerState::Thawing { sync_clock_ns: ns3 });

        // SyncClock ack completes transition back to Running.
        assert_eq!(ctrl.on_clock_synced(), PowerState::Running);
        assert_eq!(ctrl.pending_step(), None);
    }

    #[test]
    fn activity_after_failed_pause_reconciles_with_thaw_and_clock_sync() {
        let mut ctrl = PowerController::new(PowerControllerConfig {
            idle_freeze_delay_ms: 1_000,
            quiesce_timeout_ms: 500,
        });

        ctrl.tick(0, 0);
        assert_eq!(ctrl.tick(0, 1_000), vec![PowerAction::QuiesceGuest]);
        assert_eq!(ctrl.tick(0, 1_500), vec![PowerAction::FreezeVcpus]);
        assert_eq!(ctrl.state(), PowerState::Quiescing);
        assert!(ctrl.is_pause_pending());

        // Pause failed ambiguously; incoming socket activity reconciles via ThawVcpus + SyncClock.
        let wake_ns = 1_771_000_000_000_000_000u64;
        assert_eq!(
            ctrl.on_socket_activity(wake_ns),
            vec![
                PowerAction::ThawVcpus,
                PowerAction::SyncClock {
                    host_unix_ns: wake_ns,
                },
            ]
        );
        assert_eq!(
            ctrl.on_vcpus_thawed(Some(wake_ns)),
            PowerState::Thawing {
                sync_clock_ns: wake_ns,
            }
        );
        assert_eq!(ctrl.on_clock_synced(), PowerState::Running);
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
