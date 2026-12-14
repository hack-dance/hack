--------------------------- MODULE ProjectSleep ---------------------------
(* Opt-in Compose project sleep/wake and cleanup thaw protocol
   (packages/runtime-core/src/provider/graph/sleep.rs and
   packages/runtime-core/src/provider/graph/startup/runtime.rs).

   Finite domain: one owned container, two VM boots (1 = starting boot,
   2 = replacement boot after pool stop), one foreground owner (live or dead),
   at most one in-flight pause/unpause request whose reply may be lost on
   crash, and one sleep/wake cycle plus cleanup and crash retries. *)

CONSTANTS
    RequireThawBeforeStop,
    CheckPendingBeforeWake,
    DeferNonSleepPendingClear,
    LockoutAmbiguousCleanup,
    DeadOwnerBlocks

VARIABLES
    phase,
    container,
    sleepPending,
    wakePending,
    inFlight,
    boot,
    owner,
    thawed,
    lockedOut,
    sleptOnce,
    wokeOnce,
    recoveredAmbiguous,
    stoppedWhilePaused,
    unsafeLockoutReuse,
    unsafeDeadOwnerOp

vars == <<
    phase,
    container,
    sleepPending,
    wakePending,
    inFlight,
    boot,
    owner,
    thawed,
    lockedOut,
    sleptOnce,
    wokeOnce,
    recoveredAmbiguous,
    stoppedWhilePaused,
    unsafeLockoutReuse,
    unsafeDeadOwnerOp
>>

Phases == {
    "ready-observed",
    "sleep-intent",
    "sleeping",
    "wake-intent",
    "reconciled-cleanup-only",
    "cleanup-intent",
    "stopped"
}

IsSleepPhase(p) == p \in {"sleep-intent", "sleeping", "wake-intent"}

\* Mirrors HostRelayRuntime::cleanup / cleanup_owned_impl entry gate into
\* sleep::thaw_for_cleanup: any sleep phase, reconciled-cleanup-only, or
\* non-empty sleep_pending / wake_pending must pass through thaw_for_cleanup.
NeedsThawGate ==
    IsSleepPhase(phase) \/ phase = "reconciled-cleanup-only"
        \/ sleepPending \/ wakePending

\* Mirrors sleep::settle_pending_against_observation:
\* - sleep_pending is settled once the container is observed paused;
\*   still running means a pause may still be in flight (ambiguous).
\* - wake_pending is settled once the container is observed running;
\*   still paused means an unpause may still be in flight (ambiguous).
HasAmbiguousPending ==
    (sleepPending /\ container = "running")
        \/ (wakePending /\ container = "paused")

Init ==
    /\ phase = "ready-observed"
    /\ container = "running"
    /\ sleepPending = FALSE
    /\ wakePending = FALSE
    /\ inFlight = "none"
    /\ boot = 1
    /\ owner = "live"
    /\ thawed = FALSE
    /\ lockedOut = FALSE
    /\ sleptOnce = FALSE
    /\ wokeOnce = FALSE
    /\ recoveredAmbiguous = FALSE
    /\ stoppedWhilePaused = FALSE
    /\ unsafeLockoutReuse = FALSE
    /\ unsafeDeadOwnerOp = FALSE

TypeOK ==
    /\ phase \in Phases
    /\ container \in {"running", "paused", "absent"}
    /\ sleepPending \in BOOLEAN
    /\ wakePending \in BOOLEAN
    /\ inFlight \in {"none", "pause", "unpause"}
    /\ boot \in {1, 2}
    /\ owner \in {"live", "dead"}
    /\ thawed \in BOOLEAN
    /\ lockedOut \in BOOLEAN
    /\ sleptOnce \in BOOLEAN
    /\ wokeOnce \in BOOLEAN
    /\ recoveredAmbiguous \in BOOLEAN
    /\ stoppedWhilePaused \in BOOLEAN
    /\ unsafeLockoutReuse \in BOOLEAN
    /\ unsafeDeadOwnerOp \in BOOLEAN

\* ---------------------------------------------------------------------------
\* Foreground owner and pool boot faults
\* ---------------------------------------------------------------------------

\* The foreground graph owner exits or is killed.
OwnerDie ==
    /\ owner = "live"
    /\ phase # "stopped"
    /\ owner' = "dead"
    /\ UNCHANGED <<
        phase, container, sleepPending, wakePending, inFlight, boot, thawed,
        lockedOut, sleptOnce, wokeOnce, recoveredAmbiguous, stoppedWhilePaused,
        unsafeLockoutReuse, unsafeDeadOwnerOp
       >>

\* The pool VM stops and a new boot starts: all old-boot containers and
\* in-flight guest requests are gone, and the old foreground owner is dead.
BootChange ==
    /\ boot = 1
    /\ phase # "stopped"
    /\ boot' = 2
    /\ container' = "absent"
    /\ inFlight' = "none"
    /\ owner' = "dead"
    /\ thawed' = FALSE
    /\ UNCHANGED <<
        phase, sleepPending, wakePending, lockedOut, sleptOnce, wokeOnce,
        recoveredAmbiguous, stoppedWhilePaused, unsafeLockoutReuse,
        unsafeDeadOwnerOp
       >>

\* ---------------------------------------------------------------------------
\* Sleep transitions (sleep::sleep_with_expected)
\* ---------------------------------------------------------------------------

\* Durable intent + sleep_pending fence written BEFORE POST /pause.
\* Requires live foreground owner and non-cleanup phase; rejects ambiguous
\* pending entries.
SleepArm ==
    /\ boot = 1
    /\ ~sleptOnce
    /\ DeadOwnerBlocks => owner = "live"
    /\ phase \in {"ready-observed", "sleep-intent"}
    /\ ~sleepPending
    /\ ~wakePending
    /\ inFlight = "none"
    /\ container = "running"
    /\ phase' = "sleep-intent"
    /\ sleepPending' = TRUE
    /\ thawed' = FALSE
    /\ unsafeLockoutReuse' = (unsafeLockoutReuse \/ lockedOut)
    /\ unsafeDeadOwnerOp' = (unsafeDeadOwnerOp \/ owner = "dead")
    /\ UNCHANGED <<
        container, wakePending, inFlight, boot, owner, lockedOut, sleptOnce,
        wokeOnce, recoveredAmbiguous, stoppedWhilePaused
       >>

\* Engine pause request is dispatched after sleep-intent + sleep_pending are
\* durable on disk.
PauseDispatch ==
    /\ boot = 1
    /\ phase = "sleep-intent"
    /\ sleepPending
    /\ inFlight = "none"
    /\ container = "running"
    /\ inFlight' = "pause"
    /\ UNCHANGED <<
        phase, container, sleepPending, wakePending, boot, owner, thawed,
        lockedOut, sleptOnce, wokeOnce, recoveredAmbiguous, stoppedWhilePaused,
        unsafeLockoutReuse, unsafeDeadOwnerOp
       >>

\* Normal acknowledged pause: container pauses, sleep_pending clears on disk.
PauseSettled ==
    /\ boot = 1
    /\ phase = "sleep-intent"
    /\ sleepPending
    /\ inFlight = "pause"
    /\ container = "running"
    /\ container' = "paused"
    /\ inFlight' = "none"
    /\ sleepPending' = FALSE
    /\ UNCHANGED <<
        phase, wakePending, boot, owner, thawed, lockedOut, sleptOnce,
        wokeOnce, recoveredAmbiguous, stoppedWhilePaused, unsafeLockoutReuse,
        unsafeDeadOwnerOp
       >>

\* Late arrival of an in-flight pause after an ambiguous timeout or crash.
\* The engine pauses the container without the caller observing the reply.
LatePauseApply ==
    /\ boot = 1
    /\ inFlight = "pause"
    /\ container = "running"
    /\ container' = "paused"
    /\ inFlight' = "none"
    /\ thawed' = FALSE
    /\ UNCHANGED <<
        phase, sleepPending, wakePending, boot, owner, lockedOut, sleptOnce,
        wokeOnce, recoveredAmbiguous, stoppedWhilePaused, unsafeLockoutReuse,
        unsafeDeadOwnerOp
       >>

\* Independent post-effect inspect confirms container is paused and no pending
\* markers remain -> commits `sleeping`.
SleepCommit ==
    /\ boot = 1
    /\ DeadOwnerBlocks => owner = "live"
    /\ phase = "sleep-intent"
    /\ container = "paused"
    /\ ~sleepPending
    /\ ~wakePending
    /\ inFlight = "none"
    /\ phase' = "sleeping"
    /\ sleptOnce' = TRUE
    /\ unsafeDeadOwnerOp' = (unsafeDeadOwnerOp \/ owner = "dead")
    /\ UNCHANGED <<
        container, sleepPending, wakePending, inFlight, boot, owner, thawed,
        lockedOut, wokeOnce, recoveredAmbiguous, stoppedWhilePaused,
        unsafeLockoutReuse
       >>

\* ---------------------------------------------------------------------------
\* Wake transitions (sleep::wake_with_expected)
\* ---------------------------------------------------------------------------

\* Settle a proven sleep_pending (container is already paused) before waking.
WakeSettleSleepPending ==
    /\ boot = 1
    /\ DeadOwnerBlocks => owner = "live"
    /\ phase = "sleep-intent"
    /\ sleepPending
    /\ container = "paused"
    /\ sleepPending' = FALSE
    /\ unsafeDeadOwnerOp' = (unsafeDeadOwnerOp \/ owner = "dead")
    /\ UNCHANGED <<
        phase, container, wakePending, inFlight, boot, owner, thawed,
        lockedOut, sleptOnce, wokeOnce, recoveredAmbiguous, stoppedWhilePaused,
        unsafeLockoutReuse
       >>

\* Durable wake-intent + wake_pending fence written BEFORE POST /unpause.
\* Refuses reconciled-cleanup-only / cleanup-intent and (when
\* CheckPendingBeforeWake holds) refuses any unsettled sleep_pending.
WakeArm ==
    /\ boot = 1
    /\ ~wokeOnce
    /\ DeadOwnerBlocks => owner = "live"
    /\ phase \in {"sleeping", "sleep-intent", "wake-intent"}
    /\ CheckPendingBeforeWake => ~sleepPending
    /\ ~wakePending
    /\ container \in {"paused", "running"}
    /\ phase' = "wake-intent"
    /\ wakePending' = (container = "paused")
    /\ thawed' = FALSE
    /\ unsafeLockoutReuse' = (unsafeLockoutReuse \/ lockedOut)
    /\ unsafeDeadOwnerOp' = (unsafeDeadOwnerOp \/ owner = "dead")
    /\ UNCHANGED <<
        container, sleepPending, inFlight, boot, owner, lockedOut, sleptOnce,
        wokeOnce, recoveredAmbiguous, stoppedWhilePaused
       >>

\* Engine unpause request is dispatched after wake-intent + wake_pending are
\* durable on disk.
UnpauseDispatch ==
    /\ boot = 1
    /\ phase = "wake-intent"
    /\ wakePending
    /\ inFlight = "none"
    /\ container = "paused"
    /\ inFlight' = "unpause"
    /\ UNCHANGED <<
        phase, container, sleepPending, wakePending, boot, owner, thawed,
        lockedOut, sleptOnce, wokeOnce, recoveredAmbiguous, stoppedWhilePaused,
        unsafeLockoutReuse, unsafeDeadOwnerOp
       >>

\* Normal acknowledged unpause: container runs, wake_pending clears on disk.
UnpauseSettled ==
    /\ boot = 1
    /\ phase = "wake-intent"
    /\ wakePending
    /\ inFlight = "unpause"
    /\ container = "paused"
    /\ container' = "running"
    /\ inFlight' = "none"
    /\ wakePending' = FALSE
    /\ UNCHANGED <<
        phase, sleepPending, boot, owner, thawed, lockedOut, sleptOnce,
        wokeOnce, recoveredAmbiguous, stoppedWhilePaused, unsafeLockoutReuse,
        unsafeDeadOwnerOp
       >>

\* Late arrival of an in-flight unpause after an ambiguous timeout or crash.
LateUnpauseApply ==
    /\ boot = 1
    /\ inFlight = "unpause"
    /\ container = "paused"
    /\ container' = "running"
    /\ inFlight' = "none"
    /\ UNCHANGED <<
        phase, sleepPending, wakePending, boot, owner, thawed, lockedOut,
        sleptOnce, wokeOnce, recoveredAmbiguous, stoppedWhilePaused,
        unsafeLockoutReuse, unsafeDeadOwnerOp
       >>

\* Independent post-effect inspect confirms container is running and
\* wake_pending is cleared -> commits `ready-observed`.
\* When CheckPendingBeforeWake is FALSE, sleepPending is not fenced here and a
\* late pause can still land after `ready-observed` is committed.
WakeCommit ==
    /\ boot = 1
    /\ DeadOwnerBlocks => owner = "live"
    /\ phase = "wake-intent"
    /\ container = "running"
    /\ CheckPendingBeforeWake => ~sleepPending
    /\ ~wakePending
    /\ (CheckPendingBeforeWake => inFlight = "none")
    /\ phase' = "ready-observed"
    /\ wokeOnce' = TRUE
    /\ unsafeLockoutReuse' = (unsafeLockoutReuse \/ lockedOut)
    /\ unsafeDeadOwnerOp' = (unsafeDeadOwnerOp \/ owner = "dead")
    /\ UNCHANGED <<
        container, sleepPending, wakePending, inFlight, boot, owner, thawed,
        lockedOut, sleptOnce, recoveredAmbiguous, stoppedWhilePaused
       >>

\* ---------------------------------------------------------------------------
\* Cleanup & thaw_for_cleanup transitions (startup/runtime.rs + sleep.rs)
\* ---------------------------------------------------------------------------

\* Cross-boot cleanup (boot = 2): old-boot containers are gone, so
\* thaw_for_cleanup clears sleep_pending/wake_pending immediately and cleanup
\* reaches `stopped`.
CrossBootCleanup ==
    /\ boot = 2
    /\ phase # "stopped"
    /\ phase' = "stopped"
    /\ sleepPending' = FALSE
    /\ wakePending' = FALSE
    /\ thawed' = TRUE
    /\ UNCHANGED <<
        container, inFlight, boot, owner, lockedOut, sleptOnce, wokeOnce,
        recoveredAmbiguous, stoppedWhilePaused, unsafeLockoutReuse,
        unsafeDeadOwnerOp
       >>

\* Same-boot thaw_for_cleanup when a crash-ambiguous pending entry exists:
\* commits `reconciled-cleanup-only` (unless `cleanup-intent` is already
\* active), permanently locking out sleep/wake while keeping pending markers
\* durable until container absence is proved.
CleanupLockoutAmbiguous ==
    /\ boot = 1
    /\ phase # "stopped"
    /\ NeedsThawGate
    /\ HasAmbiguousPending
    /\ ~thawed
    /\ phase' = IF ~LockoutAmbiguousCleanup
                  THEN phase
                ELSE IF phase \in {"cleanup-intent", "reconciled-cleanup-only"}
                  THEN phase
                  ELSE "reconciled-cleanup-only"
    /\ lockedOut' = TRUE
    \* If container is paused with ambiguous wake_pending, thaw_for_cleanup
    \* unpauses it and verifies none paused before returning Ok(()).
    /\ container' = IF container = "paused" THEN "running" ELSE container
    /\ inFlight' = IF container = "paused" /\ inFlight = "unpause"
                     THEN "none"
                     ELSE inFlight
    /\ thawed' = TRUE
    /\ UNCHANGED <<
        sleepPending, wakePending, boot, owner, sleptOnce, wokeOnce,
        recoveredAmbiguous, stoppedWhilePaused, unsafeLockoutReuse,
        unsafeDeadOwnerOp
       >>

\* Buggy non-sleep early pending clear (negative control for
\* DeferNonSleepPendingClear = FALSE): in `cleanup-intent`, clears settled
\* sleep_pending on disk BEFORE verify_none_paused / unpause, then crashes
\* while the container is still paused.
CleanupEarlyClearCrash ==
    /\ ~DeferNonSleepPendingClear
    /\ boot = 1
    /\ phase = "cleanup-intent"
    /\ sleepPending
    /\ container = "paused"
    /\ sleepPending' = FALSE
    /\ thawed' = FALSE
    /\ UNCHANGED <<
        phase, container, wakePending, inFlight, boot, owner, lockedOut,
        sleptOnce, wokeOnce, recoveredAmbiguous, stoppedWhilePaused,
        unsafeLockoutReuse, unsafeDeadOwnerOp
       >>

\* Same-boot thaw_for_cleanup with no ambiguous pending entry:
\* settles any proven pending entry (deferring disk clear in non-sleep phases
\* until verify_none_paused succeeds), unpauses if paused, and confirms
\* container is not paused.
CleanupThawSettled ==
    /\ boot = 1
    /\ phase # "stopped"
    /\ NeedsThawGate
    /\ ~HasAmbiguousPending
    /\ ~thawed
    /\ container' = IF container = "paused" THEN "running" ELSE container
    /\ inFlight' = IF container = "paused" /\ inFlight = "unpause"
                     THEN "none"
                     ELSE inFlight
    /\ sleepPending' = FALSE
    /\ wakePending' = FALSE
    /\ phase' = IF IsSleepPhase(phase) THEN "wake-intent" ELSE phase
    /\ thawed' = TRUE
    /\ UNCHANGED <<
        boot, owner, lockedOut, sleptOnce, wokeOnce, recoveredAmbiguous,
        stoppedWhilePaused, unsafeLockoutReuse, unsafeDeadOwnerOp
       >>

\* Commit `cleanup-intent` once the thaw gate is satisfied (or not needed).
\* Also captures `RequireThawBeforeStop = FALSE`, which jumps directly to
\* `cleanup-intent` without running thaw_for_cleanup.
CleanupCommitIntent ==
    /\ boot = 1
    /\ phase \notin {"cleanup-intent", "stopped"}
    /\ (RequireThawBeforeStop => (~NeedsThawGate \/ thawed))
    /\ phase' = "cleanup-intent"
    /\ lockedOut' = (lockedOut \/ HasAmbiguousPending)
    /\ UNCHANGED <<
        container, sleepPending, wakePending, inFlight, boot, owner, thawed,
        sleptOnce, wokeOnce, recoveredAmbiguous, stoppedWhilePaused,
        unsafeLockoutReuse, unsafeDeadOwnerOp
       >>

\* A crash during cleanup clears in-memory `thawed`, forcing the next cleanup
\* retry to re-evaluate NeedsThawGate from durable disk state alone.
CleanupCrash ==
    /\ boot = 1
    /\ phase \in {"reconciled-cleanup-only", "cleanup-intent", "wake-intent"}
    /\ thawed
    /\ thawed' = FALSE
    /\ UNCHANGED <<
        phase, container, sleepPending, wakePending, inFlight, boot, owner,
        lockedOut, sleptOnce, wokeOnce, recoveredAmbiguous, stoppedWhilePaused,
        unsafeLockoutReuse, unsafeDeadOwnerOp
       >>

\* Bounded thaw-on-retry in cleanup (sleep::thaw_paused_for_cleanup_retry)
\* when sleep_pending is still set in cleanup-intent and a late pause landed
\* right before stop_relay_listener / shutdown::stop_owned.
CleanupRetryThaw ==
    /\ boot = 1
    /\ phase = "cleanup-intent"
    /\ sleepPending
    /\ container = "paused"
    /\ container' = "running"
    /\ thawed' = TRUE
    /\ UNCHANGED <<
        phase, sleepPending, wakePending, inFlight, boot, owner, lockedOut,
        sleptOnce, wokeOnce, recoveredAmbiguous, stoppedWhilePaused,
        unsafeLockoutReuse, unsafeDeadOwnerOp
       >>

\* Stop and remove the container under `cleanup-intent`, prove absence,
\* settle remaining sleep_pending/wake_pending, and commit `stopped`.
CleanupStopAndRemove ==
    /\ boot = 1
    /\ phase = "cleanup-intent"
    /\ (RequireThawBeforeStop => (~NeedsThawGate \/ thawed))
    /\ stoppedWhilePaused' = (stoppedWhilePaused \/ container = "paused")
    /\ container' = "absent"
    /\ inFlight' = "none"
    /\ phase' = "stopped"
    /\ recoveredAmbiguous' = (recoveredAmbiguous \/ (lockedOut /\ sleepPending))
    /\ sleepPending' = FALSE
    /\ wakePending' = FALSE
    /\ UNCHANGED <<
        boot, owner, thawed, lockedOut, sleptOnce, wokeOnce,
        unsafeLockoutReuse, unsafeDeadOwnerOp
       >>

Done ==
    /\ phase = "stopped"
    /\ UNCHANGED vars

Next ==
    \/ OwnerDie
    \/ BootChange
    \/ SleepArm
    \/ PauseDispatch
    \/ PauseSettled
    \/ LatePauseApply
    \/ SleepCommit
    \/ WakeSettleSleepPending
    \/ WakeArm
    \/ UnpauseDispatch
    \/ UnpauseSettled
    \/ LateUnpauseApply
    \/ WakeCommit
    \/ CrossBootCleanup
    \/ CleanupLockoutAmbiguous
    \/ CleanupEarlyClearCrash
    \/ CleanupThawSettled
    \/ CleanupCommitIntent
    \/ CleanupCrash
    \/ CleanupRetryThaw
    \/ CleanupStopAndRemove
    \/ Done

Spec == Init /\ [][Next]_vars

\* ---------------------------------------------------------------------------
\* Safety invariants
\* ---------------------------------------------------------------------------

\* Cleanup never stops a container while it is paused.
NoStopWhilePaused == ~stoppedWhilePaused

\* On the live boot, `sleeping` is never claimed unless the container is
\* confirmed paused with no unsettled pending markers or in-flight requests.
SleepingImpliesPaused ==
    (boot = 1 /\ phase = "sleeping") =>
        (container = "paused" /\ ~sleepPending /\ ~wakePending /\ inFlight = "none")

\* On the live boot, `ready-observed` never holds a paused container or an
\* unsettled sleep/wake marker (prevents late-pause corruption after wake).
ReadyImpliesNotPaused ==
    (boot = 1 /\ phase = "ready-observed") =>
        (container = "running" /\ ~sleepPending /\ ~wakePending /\ inFlight = "none")

\* No engine pause or unpause is ever in flight without its durable intent
\* and pending marker committed first.
IntentBeforeEffect ==
    /\ (inFlight = "pause" => sleepPending)
    /\ (inFlight = "unpause" => (phase = "wake-intent" /\ wakePending))

\* Once cleanup locks out an ambiguous container generation, neither sleep
\* nor wake may resume on that generation.
CleanupOnlyLocksOutSleepWake == ~unsafeLockoutReuse

\* Once the foreground owner has died, sleep and wake are permanently blocked.
DeadOwnerBlocksSleepWake == ~unsafeDeadOwnerOp

\* ---------------------------------------------------------------------------
\* Reachability witnesses (used only in dedicated reachability controls)
\* ---------------------------------------------------------------------------

NeverSleptAndWoke ==
    ~(sleptOnce /\ wokeOnce /\ ~thawed /\ phase = "ready-observed")
NeverRecoveredAmbiguousCleanup == ~(recoveredAmbiguous /\ phase = "stopped")
NeverCrossBootCleaned ==
    ~(boot = 2 /\ sleptOnce /\ phase = "stopped" /\ ~sleepPending /\ ~wakePending)
=============================================================================
