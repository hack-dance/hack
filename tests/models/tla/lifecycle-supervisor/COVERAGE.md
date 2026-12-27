# Lifecycle supervisor ownership model

`LifecycleSupervisor.tla` models one configured command name and at most two
start attempts. This is a finite control-flow abstraction, not a model of kernel observations or lock admission. The first artifact is a
standalone Rust binary exercised by a fake caller; the CLI remains unchanged.

| Action/property | Source transition | Regression boundary |
| --- | --- | --- |
| `Reserve`, `Publish`, `Spawn`; `DurableBeforeLaunch` | Per-command flock, guard session creation, synced identity before argv spawn | `starts_and_records_identity`; refused publication/spawn cannot run a later command |
| `SupervisorDeath`; `GuardRetainsLock` | Resident guard retains flock and stdout/stderr readers after project supervisor loss | `supervisor_kill_then_recover_stop`; output continues after supervisor SIGKILL |
| `GuardDeath`, `Retry`; `NoDuplicate` | Retained session census refuses a retry even if separately killed guard released its flock | Guard-loss retry and identity refusal regression |
| `Stop`, `Kill`; `NoForeignSignal` | Model assumes identity remains valid across signaling; source performs native rechecks | Wrong-owner/stale-identity refusal; TERM-ignore escalation |
| `ProcessExit`, `Reap` | Session census ignores zombies; reap direct/adopted children; release lock after no live members | Zombie liveness; child changes process group within session |
| `StopUnknown` | Bounded confirmation can report uncertainty while live members remain | `unresponsive_guard_stop_remains_unknown` checks a frozen guard. `stop_confirms_kill_after_guard_is_delayed_past_old_budget` checks a resumed guard and confirmed absence. |

The model abstracts the direct command and descendants into one liveness
flag. It does not model wait statuses, internal cleanup errors or file writes.
The `guard_records_kill_after_stop_error` real-process regression covers
publication after an injected failure following TERM. Cleanup needs both the
command's SIGKILL wait status and a session census with no live members.
The model abstracts the interval between those observations.
`guard_records_kill_after_stop_error_with_pending_wait` simulates an empty
census before the direct child becomes waitable. The next pass collects
the real child's exit status and publishes the terminal receipt.
`guard_does_not_attribute_a_descendant_kill_to_the_command` checks that a
TERM-terminated wrapper cannot inherit its descendant's SIGKILL result.
On Linux, `adopted_orphan_is_reaped_while_direct_command_lives` checks the
opposite order. The guard reaps an adopted child that exits with code zero
before the command receives TERM. Only the latter signal belongs in the receipt.

Positive TLC exploration: 426 distinct states, queue exhausted, depth 14. Negative
control sets `SkipLiveFence = TRUE`; `Retry` then violates `NoDuplicate` with live,
durable and duplicate all true in the same state. Both guard-loss and project-loss
traces can witness this violation. The registry requires the named invariant and
the same final-state fields.

Checker: checksum-pinned TLA+ 1.7.4 artifact (TLC reports version 2.19), Java 17,
two workers and a bounded heap. The maintained runner pins the positive count and
validates the negative invariant and final-state witness. Apalache is not qualified here.

The guard-owned Stop and Kill checks still assume matching identity. The added
orphan signal admission is exercised by a separate SID-reuse negative control.
The orphan path includes an environment SID-reuse action and requires an exact recorded incarnation
witness, represented by matching identity. The sid-reuse negative control removes
that witness guard and must violate NoForeignSignal at RecoverOrphan with identity
sid-reused. Native clock units, enumeration and identity-to-effect races are omitted. `GuardRetainsLock` similarly checks the abstract action
assignments, not descriptor inheritance or actual flock ownership. `NoDuplicate`
checks the selected live fence and its negative control in this finite abstraction;
it does not prove lock/census correctness. The positive count now includes ReuseSessionID and RecoverOrphan. Terminal phases
have no recovery signal action.

Assumptions: flock serialization, atomic/synchronized publication, reliable native
identity and session census, and rechecking identity before effects. Signal delivery
does not imply process exit: `KillPending` can retain live processes, and
`StopUnknown` is distinct from `Exited`. No fairness or eventual exit is assumed.
An identity change blocks signaling. A separately killed guard leaves an orphaned
session; it never grants new launch authority simply because its lock was released.

Omissions: actual filesystem durability, command contents, multi-command rollback,
pipe buffers, descriptor creation races, scheduler latency, resource use, power loss,
PID reuse between observation and signaling, hostile same-user mutation, and
commands escaping their session with `setsid`. Those remain native implementation
or explicitly unsupported boundaries. This finite model does not qualify a shipped
artifact, macOS behavior, CLI integration or the default runner.

Native recovery added after this abstraction is deliberately not claimed as model
coverage: dead-guard TERM/grace/KILL recovery, supervisor death before guard
publication, inherited launch-admission lease, stop/exit inspection races, census
errors and restricted views, high descriptor limits, EINTR retries, and idle
poll scheduling. RecoverOrphan and OrphanKill model capture, witness loss and KILL admission;
wall-clock grace timing and native confirmation remain implementation tests.
ReuseSessionID represents a later survivor after its replacement leader exits. Native regressions include
`dead_guard_with_live_session_recovers_term_then_kill`,
`supervisor_and_guard_prepublication_crashes_keep_stop_admission_leased`,
`supervisor_killed_while_ready_receipt_is_blocked_recovers`, and
`guard_crash_before_complete_launch_frame_starts_nothing`.
They qualify only their exercised boundaries on the host running them.
No observation/lock/census refinement or liveness proof is asserted here; the
shared registry and model-coverage map remain owned by the integration task.

Durable owner-generation retirement is an additional implementation fence, not a
transition checked by this finite model. Stop records cancellation even before a
late launch frame arrives; run checks it while holding admission. New generations
use fresh tokens. The regression
`completed_stop_fences_a_run_whose_frame_arrives_after_retirement` proves the
late frame creates no command receipt. Linux executable replacement is qualified
by the incremental integration test in the opt-in slice, not by this model.

The real-process dead_reused_session_cannot_authorize_signals_from_old_receipt
regression creates a dead session leader and surviving child, then relocates
a stale receipt SID to reproduce reuse without forcing the host PID allocator
to wrap. It checks terminal absence, non-terminal unknown without signals, and
fresh-owner launch after a terminal receipt.

Orphan recovery now models WitnessExit after RecoverOrphan captured the old
incarnations. OrphanKill remains enabled after witness loss; the implementation
retains those exact identities through its grace/KILL loop. RecoveryAuthorityRetained
and OrphanKillEnabled check that availability boundary. The witness-loss negative
control deliberately clears the captured snapshot on WitnessExit and must violate
RecoveryAuthorityRetained with live work and no snapshot. SID reuse may follow
an emptied session even during stopping; the old snapshot never authorizes a
new incarnation. The native wrapper/TERM-ignoring-child regression checks this
sequence with real processes. New descendants not in the snapshot remain an
uncovered recovery/unknown boundary; no eventual-exit claim is made.

Stop now captures members while a live guard proves ownership as well. GuardDeath
retains the stopping phase, and WitnessExit may happen before or after guard loss.
The native guard_lost_mid_stop_keeps_admission_snapshot regression kills the guard
after TERM ended its wrapper and checks KILL and confirmed absence for its child.

Recovery deadlines are not modeled: each recovered target receives a fresh five-second
TERM grace plus two seconds for confirmation, independently of the original guard
wait. guard_lost_late_in_stop_gets_full_recovery_deadline kills the guard three
seconds after wrapper death and checks successful KILL confirmation and child absence; the early-loss variant checks the same boundary without delay.
Live-guard admission snapshots are best-effort; a denied census does not prevent
the guard-owned shutdown path. Orphan capture stays strict (unit-tested admission seam).

The census-to-guard-loss handoff and multi-target timeout scheduling are native
implementation boundaries. The native test
`stop_waits_for_the_admitted_guard_without_scanning_unrelated_processes`
checks that a matching live guard proves the wait should continue, even
when a census would fail. A missing or zombie guard hands off to recovery.
For a mismatched identity, `guarded_live` still rechecks guard loss after a
failed census. expired_target_does_not_abandon_other_recovery checks that one
paused guard timing out does not prevent another target from completing KILL.
