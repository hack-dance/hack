--------------------------- MODULE MemoryReclaim ---------------------------
\* Bounded, lease-fenced guest memory return across heavy cold phases (post-import /
\* post-build, default ON) and the opt-in single-project post-start experiment
\* (`HACK_NATIVE_POST_START_RECLAIM=1`, default OFF) in
\* `packages/runtime-core/src/provider/lifecycle/memory_return.rs`,
\* `pool_users.rs`, `lifecycle.rs`, `image_load.rs`, `image_ensure.rs`,
\* `image_build.rs`, and `agent_v2.rs`.
\*
\* State variables:
\*   boot         - current VM boot incarnation (`1` initial, `2` after pool stop/restart).
\*   pool         - "running" or "stopped".
\*   runA         - Project A run phase: "none", "ready", "sleeping".
\*   runB         - Project B (peer project) phase: "none", "ready".
\*   execOpen     - TRUE when an interactive exec session is open in the pool.
\*   buildActive  - TRUE when an image build or image-ensure fence is held.
\*   guestPsiHigh - TRUE when guest `/proc/pressure/memory` reports non-zero pressure.
\*   fence        - durable `memory-return.json` state:
\*                    "none", "scheduled-poststart", "dispatched".
\*   fenceBoot    - boot incarnation bound to `fence` (`0` when absent).
\*   inFlight     - TRUE between host dispatch of `MemoryReclaim` and guest completion.
\*   coldCount    - count of completed cold-phase reclaims (bounded to 1 for finite domain).
\*   postCount    - count of completed post-start reclaims for Project A's current start.
\*   postArmed    - TRUE once Project A's start has already scheduled its one-shot post-start
\*                  experiment (prevents repeated scheduling for the same start).
\*   recoveredUncertain - TRUE after a same-boot uncertain `dispatched` fence is cleared
\*                  by ending the VM boot and restarting on boot 2.
\*
\* Safety violation trackers:
\*   unsafeCrossProject - reclaim ran while peer Project B was live.
\*   unsafeColdOverLive - cold-phase reclaim ran over any live run,
\*                        open exec session, active build, or unsettled same-boot fence.
\*   unsafePostStart    - post-start `drop_caches=1` reclaim ran while Project A was not
\*                        `ready`, while `guestPsiHigh` was TRUE, or while exec/build was active.
\*   unsafeSameBootAdmit - new work entered on the same boot while `fence = "dispatched"`.
\*   unsafeRepeat       - post-start reclaim dispatched more than once for one Project A start.
\*
\* Switches (each TRUE is the production implementation):
\*   CheckIdleForCold        - `execute_cold_phase_reclaim_if_idle` checks
\*                             `pool_users::require_idle` + `require_no_active_build`.
\*   CheckSoleForPostStart   - `execute_scheduled_reclaim_with_stats` checks
\*                             `pool_users::sole_ready_run == Some(runA)` + no active build.
\*   CheckPressureForPostStart - post-start probes verified `MemoryStats` and requires
\*                             `psi_some == 0 /\ psi_full == 0` before dispatch.
\*   EnforceDispatchFence    - `require_settled_for_admission` refuses same-boot admission
\*                             with `memory_return_uncertain` while `fence = "dispatched"`.
\*   OneShotPostStart        - post-start worker exits after one trim and never re-arms
\*                             during the same Project A start.
EXTENDS Naturals

CONSTANTS
    CheckIdleForCold,
    CheckSoleForPostStart,
    CheckPressureForPostStart,
    EnforceDispatchFence,
    OneShotPostStart

VARIABLES
    boot, pool, runA, runB, execOpen, buildActive, guestPsiHigh,
    fence, fenceBoot, inFlight, coldCount, postCount, postArmed,
    recoveredUncertain,
    unsafeCrossProject, unsafeColdOverLive, unsafePostStart,
    unsafeSameBootAdmit, unsafeRepeat

vars == <<
    boot, pool, runA, runB, execOpen, buildActive, guestPsiHigh,
    fence, fenceBoot, inFlight, coldCount, postCount, postArmed,
    recoveredUncertain,
    unsafeCrossProject, unsafeColdOverLive, unsafePostStart,
    unsafeSameBootAdmit, unsafeRepeat
>>

Flags == <<
    unsafeCrossProject, unsafeColdOverLive, unsafePostStart,
    unsafeSameBootAdmit, unsafeRepeat
>>

TypeOK ==
    /\ boot \in {1, 2}
    /\ pool \in {"running", "stopped"}
    /\ runA \in {"none", "ready", "sleeping"}
    /\ runB \in {"none", "ready"}
    /\ execOpen \in BOOLEAN
    /\ buildActive \in BOOLEAN
    /\ guestPsiHigh \in BOOLEAN
    /\ fence \in {"none", "scheduled-poststart", "dispatched"}
    /\ fenceBoot \in 0..2
    /\ inFlight \in BOOLEAN
    /\ coldCount \in 0..1
    /\ postCount \in 0..2
    /\ postArmed \in BOOLEAN
    /\ recoveredUncertain \in BOOLEAN
    /\ unsafeCrossProject \in BOOLEAN
    /\ unsafeColdOverLive \in BOOLEAN
    /\ unsafePostStart \in BOOLEAN
    /\ unsafeSameBootAdmit \in BOOLEAN
    /\ unsafeRepeat \in BOOLEAN

Init ==
    /\ boot = 1
    /\ pool = "running"
    /\ runA = "none"
    /\ runB = "none"
    /\ execOpen = FALSE
    /\ buildActive = FALSE
    /\ guestPsiHigh = FALSE
    /\ fence = "none"
    /\ fenceBoot = 0
    /\ inFlight = FALSE
    /\ coldCount = 0
    /\ postCount = 0
    /\ postArmed = FALSE
    /\ recoveredUncertain = FALSE
    /\ unsafeCrossProject = FALSE
    /\ unsafeColdOverLive = FALSE
    /\ unsafePostStart = FALSE
    /\ unsafeSameBootAdmit = FALSE
    /\ unsafeRepeat = FALSE

IdlePool ==
    runA = "none" /\ runB = "none" /\ ~execOpen /\ ~buildActive

SoleReadyA ==
    runA = "ready" /\ runB = "none" /\ ~execOpen /\ ~buildActive

SameBootDispatched ==
    fence = "dispatched" /\ fenceBoot = boot

CanAdmitWork ==
    EnforceDispatchFence => ~SameBootDispatched

\* --- Environment toggles (bounded) -----------------------------------------

TogglePressure ==
    /\ pool = "running" /\ ~inFlight
    /\ guestPsiHigh' = ~guestPsiHigh
    /\ UNCHANGED <<boot, pool, runA, runB, execOpen, buildActive,
                   fence, fenceBoot, inFlight, coldCount, postCount, postArmed,
                   recoveredUncertain, Flags>>

ToggleExec ==
    /\ pool = "running" /\ ~inFlight /\ (execOpen \/ runA = "ready" \/ runB = "ready")
    /\ execOpen' = ~execOpen
    /\ UNCHANGED <<boot, pool, runA, runB, buildActive, guestPsiHigh,
                   fence, fenceBoot, inFlight, coldCount, postCount, postArmed,
                   recoveredUncertain, Flags>>

ToggleBuild ==
    /\ pool = "running" /\ ~inFlight
    /\ buildActive' = ~buildActive
    /\ UNCHANGED <<boot, pool, runA, runB, execOpen, guestPsiHigh,
                   fence, fenceBoot, inFlight, coldCount, postCount, postArmed,
                   recoveredUncertain, Flags>>

\* --- Project A & B lifecycle -----------------------------------------------

\* Project A starts on an idle pool and transitions to ready-observed (`OwnedGuest::connect`
\* + `OwnedGuest::drop`). Under `HACK_NATIVE_POST_START_RECLAIM=1` it schedules one post-start
\* request bound to `runA` and `boot`.
StartA ==
    /\ pool = "running" /\ runA = "none" /\ CanAdmitWork
    /\ runA' = "ready"
    /\ unsafeSameBootAdmit' = (unsafeSameBootAdmit \/ SameBootDispatched \/ inFlight)
    /\ IF runB = "none" /\ ~execOpen /\ ~buildActive /\ fence /= "dispatched"
          /\ (OneShotPostStart => ~postArmed)
       THEN /\ fence' = "scheduled-poststart"
            /\ fenceBoot' = boot
            /\ postArmed' = TRUE
       ELSE /\ IF fence = "scheduled-poststart"
               THEN fence' = "none" /\ fenceBoot' = 0
               ELSE UNCHANGED <<fence, fenceBoot>>
            /\ UNCHANGED postArmed
    /\ UNCHANGED <<boot, pool, runB, execOpen, buildActive, guestPsiHigh,
                   inFlight, coldCount, postCount, recoveredUncertain,
                   unsafeCrossProject, unsafeColdOverLive, unsafePostStart, unsafeRepeat>>

\* Project A sleeps (`HACK_NATIVE_SLEEP=1 hack down`): pauses containers, stays live.
SleepA ==
    /\ pool = "running" /\ runA = "ready" /\ ~inFlight
    /\ runA' = "sleeping"
    /\ UNCHANGED <<boot, pool, runB, execOpen, buildActive, guestPsiHigh,
                   fence, fenceBoot, inFlight, coldCount, postCount, postArmed,
                   recoveredUncertain, Flags>>

\* Project A stops (`hack down` uses a cleanup connection with `enforce_budget = false`,
\* which preserves any lingering `scheduled-poststart` request until `PostStartCancelSkipped`
\* drops it at the effect boundary or a post-down schedule overwrites it).
StopA ==
    /\ pool = "running" /\ runA \in {"ready", "sleeping"} /\ ~inFlight
    /\ runA' = "none"
    /\ postCount' = 0
    /\ postArmed' = FALSE
    /\ UNCHANGED <<boot, pool, runB, execOpen, buildActive, guestPsiHigh,
                   fence, fenceBoot, inFlight, coldCount, recoveredUncertain, Flags>>

\* Peer Project B starts on the shared pool. With `StartHold` / `on_connect`, admitting B
\* cancels a scheduled post-start reclaim only if CheckSoleForPostStart models the full fence;
\* we also allow B to exist concurrently so effect-boundary checks are exercised directly.
StartB ==
    /\ pool = "running" /\ runB = "none" /\ CanAdmitWork
    /\ runB' = "ready"
    /\ unsafeSameBootAdmit' = (unsafeSameBootAdmit \/ SameBootDispatched \/ inFlight)
    /\ UNCHANGED <<boot, pool, runA, execOpen, buildActive, guestPsiHigh,
                   fence, fenceBoot, inFlight, coldCount, postCount, postArmed,
                   recoveredUncertain,
                   unsafeCrossProject, unsafeColdOverLive, unsafePostStart, unsafeRepeat>>

StopB ==
    /\ pool = "running" /\ runB = "ready" /\ ~inFlight
    /\ runB' = "none"
    /\ UNCHANGED <<boot, pool, runA, execOpen, buildActive, guestPsiHigh,
                   fence, fenceBoot, inFlight, coldCount, postCount, postArmed,
                   recoveredUncertain, Flags>>

\* --- Default-ON quiescent cold-phase reclaim (post-import / post-build) ----

ColdPhaseDispatch ==
    /\ pool = "running" /\ ~inFlight /\ coldCount = 0
    /\ ~SameBootDispatched
    /\ CheckIdleForCold => IdlePool
    /\ fence' = "dispatched"
    /\ fenceBoot' = boot
    /\ inFlight' = TRUE
    /\ coldCount' = 1
    /\ unsafeColdOverLive' = (unsafeColdOverLive \/ ~IdlePool)
    /\ unsafeCrossProject' = (unsafeCrossProject \/ runB /= "none")
    /\ UNCHANGED <<boot, pool, runA, runB, execOpen, buildActive, guestPsiHigh,
                   postCount, postArmed, recoveredUncertain,
                   unsafePostStart, unsafeSameBootAdmit, unsafeRepeat>>

\* --- Opt-in single-project post-start reclaim ------------------------------

\* Broken-control re-arming action (only enabled when OneShotPostStart = FALSE).
PostStartRearmUnsafe ==
    /\ ~OneShotPostStart
    /\ pool = "running" /\ runA = "ready" /\ fence = "none" /\ ~inFlight
    /\ postCount = 1
    /\ fence' = "scheduled-poststart"
    /\ fenceBoot' = boot
    /\ UNCHANGED <<boot, pool, runA, runB, execOpen, buildActive, guestPsiHigh,
                   inFlight, coldCount, postCount, postArmed, recoveredUncertain, Flags>>

PostStartDispatch ==
    /\ pool = "running" /\ ~inFlight
    /\ fence = "scheduled-poststart" /\ fenceBoot = boot
    /\ postCount < 2
    /\ CheckSoleForPostStart => SoleReadyA
    /\ CheckPressureForPostStart => ~guestPsiHigh
    /\ fence' = "dispatched"
    /\ fenceBoot' = boot
    /\ inFlight' = TRUE
    /\ postCount' = postCount + 1
    /\ unsafeCrossProject' = (unsafeCrossProject \/ runB /= "none")
    /\ unsafePostStart' = (unsafePostStart \/ ~SoleReadyA \/ guestPsiHigh)
    /\ unsafeRepeat' = (unsafeRepeat \/ postCount >= 1)
    /\ UNCHANGED <<boot, pool, runA, runB, execOpen, buildActive, guestPsiHigh,
                   coldCount, postArmed, recoveredUncertain,
                   unsafeColdOverLive, unsafeSameBootAdmit>>

PostStartCancelSkipped ==
    /\ pool = "running" /\ ~inFlight
    /\ fence = "scheduled-poststart" /\ fenceBoot = boot
    /\ (~SoleReadyA \/ guestPsiHigh)
    /\ fence' = "none" /\ fenceBoot' = 0
    /\ UNCHANGED <<boot, pool, runA, runB, execOpen, buildActive, guestPsiHigh,
                   inFlight, coldCount, postCount, postArmed, recoveredUncertain, Flags>>

\* --- Guest reclaim settlement vs timeout/crash uncertainty -----------------

ReclaimGuestFinish ==
    /\ inFlight
    /\ inFlight' = FALSE
    /\ UNCHANGED <<boot, pool, runA, runB, execOpen, buildActive, guestPsiHigh,
                   fence, fenceBoot, coldCount, postCount, postArmed,
                   recoveredUncertain, Flags>>

\* Host receives affirmative completion after guest finished and clears `dispatched`.
ReclaimAck ==
    /\ pool = "running" /\ fence = "dispatched" /\ fenceBoot = boot /\ ~inFlight
    /\ fence' = "none" /\ fenceBoot' = 0
    /\ UNCHANGED <<boot, pool, runA, runB, execOpen, buildActive, guestPsiHigh,
                   inFlight, coldCount, postCount, postArmed, recoveredUncertain, Flags>>

\* Pool stops (`runtime down`) and clears any boot-bound fence (`clear_after_boot_ended`).
PoolStop ==
    /\ pool = "running" /\ runA = "none" /\ runB = "none" /\ ~execOpen /\ ~buildActive
    /\ pool' = "stopped"
    /\ inFlight' = FALSE
    /\ recoveredUncertain' = (recoveredUncertain \/ SameBootDispatched)
    /\ fence' = "none" /\ fenceBoot' = 0
    /\ UNCHANGED <<boot, runA, runB, execOpen, buildActive, guestPsiHigh,
                   coldCount, postCount, postArmed, Flags>>

\* Pool restarts on replacement boot `2`.
PoolRestart ==
    /\ pool = "stopped" /\ boot = 1
    /\ pool' = "running" /\ boot' = 2
    /\ UNCHANGED <<runA, runB, execOpen, buildActive, guestPsiHigh,
                   fence, fenceBoot, inFlight, coldCount, postCount, postArmed,
                   recoveredUncertain, Flags>>

\* Terminal stutter on replacement boot stop (no deadlock on finite boot bound).
Done ==
    /\ pool = "stopped" /\ boot = 2
    /\ UNCHANGED vars

Next ==
    \/ TogglePressure
    \/ ToggleExec
    \/ ToggleBuild
    \/ StartA
    \/ SleepA
    \/ StopA
    \/ StartB
    \/ StopB
    \/ ColdPhaseDispatch
    \/ PostStartRearmUnsafe
    \/ PostStartDispatch
    \/ PostStartCancelSkipped
    \/ ReclaimGuestFinish
    \/ ReclaimAck
    \/ PoolStop
    \/ PoolRestart
    \/ Done

Spec == Init /\ [][Next]_vars

\* --- Safety invariants -----------------------------------------------------

NoCrossProjectReclaim == ~unsafeCrossProject
ColdPhaseRequiresIdle == ~unsafeColdOverLive
PostStartRespectsHeadroomAndState == ~unsafePostStart
DispatchedFenceBlocksSameBoot == ~unsafeSameBootAdmit
PostStartAtMostOnce == ~unsafeRepeat

\* --- Reachability negation invariants (for reach-* controls) ---------------

NeverColdReclaimed ==
    ~(coldCount = 1 /\ pool = "running" /\ fence = "none" /\ ~inFlight /\ ~recoveredUncertain)

NeverPostStartReclaimed ==
    ~(postCount = 1 /\ fence = "none" /\ ~inFlight /\ runA = "ready")

NeverRecoveredUncertainFence ==
    ~(recoveredUncertain /\ boot = 2 /\ pool = "running" /\ fence = "none")

=============================================================================
