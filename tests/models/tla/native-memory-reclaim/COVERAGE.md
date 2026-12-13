# Bounded cold-phase and opt-in post-start guest memory return

`MemoryReclaim.tla` bounds the lease-fenced guest memory return paths in
`packages/runtime-core/src/provider/lifecycle/memory_return.rs`,
`packages/runtime-core/src/provider/lifecycle/pool_users.rs`,
`packages/runtime-core/src/provider/lifecycle.rs`,
`packages/runtime-core/src/provider/image_load.rs`,
`packages/runtime-core/src/provider/image_ensure.rs`,
`packages/runtime-core/src/provider/image_build.rs`, and
`packages/runtime-core/src/provider/agent_v2.rs`.

The protocol covers two bounded release paths on a managed pool VM while keeping
unmanaged CPU-idle reclaim (`SMOLVM_IDLE_RECLAIM=0` and `hack-local.owner`
refusal in `packages/hack-vmm/src/machine.rs`) disabled:

1. **Quiescent cold-phase release (default ON)**: immediately after a cold image
   import (`image_load.rs` / `image_ensure.rs`) or a non-reused, uncanceled
   BuildKit build (`image_build.rs`) releases its image/build fence, the
   provider takes a non-blocking `operation.lock`, verifies zero live runs, zero
   pending recoveries, zero open exec sessions, and zero active builds, persists
   a durable fsynced `phase = "dispatched"` fence in `memory-return.json`, and
   issues a single zero-fork `CAP_MEMORY` `MemoryReclaim` (`sync_first = false`,
   `drop_caches = 1`, `compact = true`, 8-second budget) over the verified agent
   session. Skipping `sync(2)` avoids blocking on dirty-layer writeback right
   after large image writes, and `drop_caches = 1` keeps dentry/inode slab
   caches warm for the imminent container start.
2. **Opt-in single-project post-start release (`HACK_NATIVE_POST_START_RECLAIM=1`,
   default OFF)**: when a work-admitting `OwnedGuest` transitions a pool from
   zero live runs to exactly one `ready-observed` run, `OwnedGuest::drop`
   schedules a one-shot delayed request bound to that run ID and VM boot. At
   dispatch time, the worker re-checks `sole_ready_run == Some(run_id)`, zero
   active builds, and read-only verified `MemoryStats` requiring zero guest
   memory PSI (`psi_some_avg10_x100 == 0 && psi_full_avg10_x100 == 0`) and at
   least 128 MiB of reclaimable page cache before writing `phase = "dispatched"`
   and issuing clean page-cache-only `sync_first = false`, `drop_caches = 1`,
   `compact = true`.

![Bounded cold-phase and opt-in post-start memory return state chart](../../../../docs/diagrams/native-memory-reclaim.png)
[SVG](../../../../docs/diagrams/native-memory-reclaim.svg) ·
[Source](../../../../docs/diagrams/native-memory-reclaim.mmd)

The finite model has two projects (`runA` with `none`/`ready`/`sleeping`, peer
`runB` with `none`/`ready`), two VM boots (`1` = initial, `2` = replacement
after pool stop), boolean toggles for open exec sessions, active image builds,
and guest memory pressure (PSI), a durable boot-bound `memory-return.json`
fence (`none`, `scheduled-poststart`, `dispatched`), and an in-flight guest
reclaim step whose acknowledgement may be lost before pool stop.

| Model action | Source boundary |
| --- | --- |
| `ColdPhaseDispatch` | `reclaim_after_cold_phase_if_idle` / `execute_cold_phase_reclaim_if_idle` in `memory_return.rs`, invoked only after cold upload (`image_load.rs`, `image_ensure.rs`) or non-reused, uncanceled build (`image_build.rs`) releases its fence. Requires `pool_users::require_idle`, `image_build::require_no_active_build`, and no same-boot `dispatched` or corrupt fence before writing durable `dispatched` and sending `MemoryReclaim` (`sync_first = false`, `drop_caches = 1`, `compact = true`, 8 s budget). |
| `StartA` / `StartB` | `OwnedGuest::connect_mode(..., enforce_budget = true)` calls `memory_return::on_connect` -> `require_settled_for_admission(..., allow_writes = true)`, refusing same-boot `dispatched` with `memory_return_uncertain` and cancelling any pending `scheduled` timer; `OwnedGuest::drop` calls `schedule_if_sole_ready_experiment` only on a `0 -> 1` live-run transition when `HACK_NATIVE_POST_START_RECLAIM=1`. In the model, `StartB` intentionally leaves `fence` intact so the effect-boundary `SoleReadyA` check is exercised directly even without `on_connect` cancellation. |
| `PostStartDispatch` / `PostStartCancelSkipped` | `execute_scheduled_reclaim_with_stats` in `memory_return.rs` re-checks `pool_users::sole_ready_run == Some(expected_run)`, `image_build::require_no_active_build`, and verified `MemoryStats` (`psi == 0`, `cached + buffers >= 128 MiB`) before writing durable `dispatched` and sending `sync_first = false`, `drop_caches = 1`, `compact = true`; otherwise skips cleanly without writing `dispatched`. |
| `ReclaimGuestFinish` / `ReclaimAck` | `agent_v2::reclaim_settled_until` verifies `session.boot == boot` and `VerifyOwner` before sending `Request::MemoryReclaim`; `memory_return.rs` clears `dispatched` only on `CompletedOk`, `CompletedFailed`, `NotSent`, or `IdentityMismatch`, leaving `dispatched` durable on `Uncertain`. |
| `StopA` / `StopB` | Cleanup connections (`enforce_budget = false`) remain allowed even under a same-boot `dispatched` fence and preserve lingering `scheduled` records on connect (`StopA` leaves `fence` unchanged in the model so `PostStartCancelSkipped` exercises dropping a lingering post-start request). |
| `ToggleBuild` | Active image build/retention fence (`builds/active.lock` via `image_build.rs`, `image_build/retain.rs`, and `image_build/reclaim.rs`). Opportunistic `runtime retain-build-bases` and `runtime reclaim-build-images --best-effort` connect via `OwnedGuest::connect_maintenance` -> `memory_return::on_connect_maintenance`, which enforces the same-boot `dispatched`/corrupt fence and cancels post-down `scheduled` timers while preserving a same-boot `post_start_run` timer; `ToggleBuild` leaves a scheduled post-start timer intact and the model does not separately model maintenance's fence check. |
| `PoolStop` / `PoolRestart` | `lifecycle.rs` calls `memory_return::clear_after_boot_ended` once the VM boot ends, clearing any same-boot `dispatched` uncertainty before the replacement boot starts. |

| Configuration | Result |
| --- | --- |
| `positive` | 1,132 distinct states (6,773 generated); `TypeOK`, `NoCrossProjectReclaim`, `ColdPhaseRequiresIdle`, `PostStartRespectsHeadroomAndState`, `DispatchedFenceBlocksSameBoot`, and `PostStartAtMostOnce` hold. |
| `negative` | `CheckIdleForCold = FALSE`: cold-phase reclaim dispatches while `buildActive = TRUE`, violating `ColdPhaseRequiresIdle`. |
| `poststart-cross-project` | `CheckSoleForPostStart = FALSE`: post-start reclaim dispatches while peer `runB = "ready"`, violating `NoCrossProjectReclaim`. |
| `poststart-over-pressure` | `CheckPressureForPostStart = FALSE`: post-start reclaim dispatches while `guestPsiHigh = TRUE`, violating `PostStartRespectsHeadroomAndState`. |
| `no-dispatch-fence` | `EnforceDispatchFence = FALSE`: `StartA` is admitted on the same boot while `fence = "dispatched"`, violating `DispatchedFenceBlocksSameBoot`. |
| `poststart-repeats` | `OneShotPostStart = FALSE`: post-start re-arms and dispatches a second time during the same Project A start, violating `PostStartAtMostOnce`. |
| `reach-cold-reclaim` | `NeverColdReclaimed` is violated at `ReclaimAck`: a quiescent cold-phase reclaim completes cleanly on the running pool. |
| `reach-poststart-reclaim` | `NeverPostStartReclaimed` is violated at `ReclaimAck`: an opt-in single-project post-start reclaim completes cleanly while `runA = "ready"`. |
| `reach-uncertain-recovery` | `NeverRecoveredUncertainFence` is violated at `PoolRestart`: a same-boot uncertain `dispatched` fence clears across `PoolStop` and resumes cleanly on boot `2`. |

Regressions: Rust `provider::lifecycle::memory_return::tests`
(`cold_phase_reclaim_fences_dispatch_skips_busy_or_active_and_preserves_uncertainty`,
`post_start_experiment_is_opt_in_single_project_psi_gated_and_one_shot`,
`page_cache_reclaim_script_writes_drop_caches_1_and_compact_1`,
`on_connect_maintenance_preserves_same_boot_post_start_but_enforces_dispatch_fence`,
`durable_last_memory_return_records_skipped_pressure_reclaimed_and_cancelled`, plus existing
debounce, crash-uncertainty, and boot-bound tests),
`provider::lifecycle::pool_users::tests`
(`sole_ready_run_accepts_only_one_ready_observed_run_with_no_peers_or_sessions`),
`provider::agent_v2::tests`
(`v2_reclaim_settled_until_verifies_identity_and_classifies_outcomes`,
`v2_verified_memory_stats_until_requires_boot_and_owner_verification`), and
`packages/hack-vmm` `machine::tests`
(`try_reclaim_idle_guest_memory_skips_low_cache_and_reclaims_high_cache_over_agent_socket`,
`idle_reclaim_monitor_refuses_provider_machines_during_start_and_afterward`).

Bounds and omissions: two projects, two VM boots, one cold-phase reclaim per
trace, atomic durable lock regions, and abstract guest memory pressure.
`ToggleBuild`, `ToggleExec`, and `TogglePressure` are guarded by `~inFlight` in
the model because every modeled safety invariant checks preconditions at
dispatch time (in production, image builds take the shared image fence rather
than `operation.lock` and may start while an already-dispatched reclaim is in
flight). On guest kernels without `/proc/pressure/memory`, `hack-vm-agent`
reports `(0, 0)` for PSI (treated as zero pressure). Quantitative cache
thresholds (128 MiB), wall-clock timers (20 s / 15 s / 30 s, with independent
guest and host clocks), fsync durability, Virtio-balloon page reporting latency,
and live Apple Silicon host `phys_footprint` reclamation are outside this model.
It asserts safety and reachability, not liveness or measured resident memory
reduction.
