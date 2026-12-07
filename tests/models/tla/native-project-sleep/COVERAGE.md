# Opt-in Compose project sleep, wake and cleanup thaw

`ProjectSleep.tla` bounds the opt-in Compose-format project sleep/wake protocol
(`HACK_NATIVE_SLEEP=1`) and its cleanup thaw gate in
`packages/runtime-core/src/provider/graph/sleep.rs`,
`packages/runtime-core/src/provider/graph/startup/runtime.rs`, and
`packages/runtime-core/src/provider/graph/private_child.rs`.

A sleeping run keeps its foreground graph owner alive, its HTTPS routes
published, and its containers paused in guest memory so a later
`HACK_NATIVE_SLEEP=1 hack up` wakes the project without recreating containers.
Plain `hack down` (and dead-owner or cross-boot cleanup) must thaw any paused
container before stopping the relay listener or stopping/removing containers,
and must settle or lock out crash-ambiguous `sleep_pending` / `wake_pending`
markers without stranding the run or stopping a paused container.

![Project sleep, wake and cleanup thaw state chart](../../../../docs/diagrams/native-project-sleep.png)
[SVG](../../../../docs/diagrams/native-project-sleep.svg) ·
[Source](../../../../docs/diagrams/native-project-sleep.mmd)

The finite model has one owned container, two VM boots (`1` = starting boot,
`2` = replacement boot after pool stop), one foreground owner (`live` or
`dead`), at most one in-flight pause/unpause request whose reply may be lost on
crash, and one sleep/wake cycle plus cleanup and crash retries.

| Model action | Source boundary |
| --- | --- |
| `SleepArm` / `PauseDispatch` / `PauseSettled` / `SleepCommit` | `sleep::sleep_with_expected` writes `sleep-intent` and per-container `sleep_pending` durably before dispatching `POST /containers/<id>/pause`, clears each container's `sleep_pending` only on settled response, and commits `sleeping` only after independent post-effect container inspection confirms every container is paused. |
| `WakeSettleSleepPending` / `WakeArm` / `UnpauseDispatch` / `UnpauseSettled` / `WakeCommit` | `sleep::wake_with_expected` requires a live foreground owner and non-cleanup phase, settles `sleep_pending` only when inspection proves the container is paused (refusing if still running so a late pause cannot land after `ready-observed`), writes `wake-intent` and `wake_pending` durably before `POST /containers/<id>/unpause`, and commits `ready-observed` only after independent inspection confirms every container is running. |
| `LatePauseApply` / `LateUnpauseApply` | Models a pause or unpause whose HTTP response was lost on crash/timeout and takes effect asynchronously in the guest engine. |
| `OwnerDie` / `BootChange` | Foreground graph owner crash (permanently blocking `sleep`/`wake`) and pool VM stop/restart (replacing boot `1` with boot `2`, leaving old-boot containers absent). |
| `CrossBootCleanup` | `sleep::thaw_for_cleanup` with `cross_boot = true` clears `sleep_pending` and `wake_pending` immediately because old-boot containers no longer exist, allowing dead-owner cleanup to reach `stopped`. |
| `CleanupLockoutAmbiguous` | `sleep::thaw_for_cleanup` on same-boot cleanup when `sleep_pending` or `wake_pending` is crash-ambiguous: commits `reconciled-cleanup-only` durably (unless `cleanup-intent` is already active), permanently locking out `sleep` and `wake`, unpauses any paused container, and keeps pending markers on disk until container removal is proved. |
| `CleanupThawSettled` / `CleanupEarlyClearCrash` | `sleep::thaw_for_cleanup` with no ambiguous pending entry: unpauses paused containers and runs `verify_none_paused`; in non-sleep cleanup phases such as `cleanup-intent`, clearing settled pending markers on disk is deferred until `verify_none_paused` succeeds (`DeferNonSleepPendingClear = TRUE`). |
| `CleanupCommitIntent` / `CleanupCrash` / `CleanupRetryThaw` / `CleanupStopAndRemove` | `HostRelayRuntime::cleanup` and `cleanup_owned_impl` gate entry into `thaw_for_cleanup` on any sleep phase, `reconciled-cleanup-only`, or non-empty `sleep_pending`/`wake_pending`; `sleep::thaw_paused_for_cleanup_retry` handles a late pause arriving under `cleanup-intent` while `sleep_pending` remains set; `private_child.rs` refuses `docker exec` stop against a paused container; pending markers clear once container absence is proved. |

| Configuration | Result |
| --- | --- |
| `positive` | 226 distinct states (633 generated); `TypeOK`, `NoStopWhilePaused`, `SleepingImpliesPaused`, `ReadyImpliesNotPaused`, `IntentBeforeEffect`, `CleanupOnlyLocksOutSleepWake`, and `DeadOwnerBlocksSleepWake` hold. |
| `negative` | `RequireThawBeforeStop = FALSE`: cleanup stops a paused container without running `thaw_for_cleanup`, violating `NoStopWhilePaused`. |
| `no-pending-fence` | `CheckPendingBeforeWake = FALSE`: `wake` commits `ready-observed` while `sleep_pending` is still unsettled, violating `ReadyImpliesNotPaused`. |
| `early-cleanup-clear` | `DeferNonSleepPendingClear = FALSE`: in `cleanup-intent`, settled `sleep_pending` is cleared on disk before `verify_none_paused` and a crash leaves the container paused; the next retry skips `thaw_for_cleanup` and stops it while paused, violating `NoStopWhilePaused`. |
| `no-ambiguous-lockout` | `LockoutAmbiguousCleanup = FALSE`: cleanup overrides ambiguous pending state without committing `reconciled-cleanup-only`, letting `wake` resume on the locked-out generation and violating `CleanupOnlyLocksOutSleepWake`. |
| `dead-owner-wake` | `DeadOwnerBlocks = FALSE`: `sleep` proceeds after the foreground owner exited, violating `DeadOwnerBlocksSleepWake`. |
| `reach-sleep-wake` | `NeverSleptAndWoke` is violated: a full `ready-observed -> sleep-intent -> sleeping -> wake-intent -> ready-observed` cycle is reachable. |
| `reach-ambiguous-cleanup` | `NeverRecoveredAmbiguousCleanup` is violated: crash-ambiguous `sleep-intent` recovers through `reconciled-cleanup-only -> cleanup-intent -> stopped` without a pool restart. |
| `reach-cross-boot-cleanup` | `NeverCrossBootCleaned` is violated: a `sleeping` run whose VM boot ended settles pending markers and reaches `stopped` on the replacement boot. |

Regressions: Rust `provider::graph::sleep::tests` (durable intent/pending fences
before pause/unpause, idempotent sleep/wake, post-effect inspection proof,
crash-ambiguous `sleep_pending`/`wake_pending` refusal and same-boot cleanup
recovery without pool restart, cross-boot pending settlement, pre-send refusal
clearing), `provider::graph::startup::runtime::sleep_cleanup_tests` (thaw before
relay listener stop and `cleanup-intent`, deferred non-sleep pending clear,
fault injection after lockout), `provider::graph::private_child::tests` (refusal
to stop a paused container), `provider::graph::cleanup_enrollment::tests`,
`provider::graph::dead_owner_cleanup::tests`, and Bun
`tests/native-project-sleep.test.ts` (CLI `HACK_NATIVE_SLEEP=1` routing,
non-sleep `down` thaw-and-stop, wake fallback).

The model abstracts multi-container waves to one container, omits provider lease
contention (covered by `native-command-lease` and `native-start-lock-wait`),
host relay socket lifetimes (covered by `native-publisher-stop`), fsync
durability, and wall-clock timeouts. It asserts safety and reachability, not
liveness.
