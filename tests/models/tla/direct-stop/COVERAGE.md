# Direct VM shutdown and helper retries

A checkout can outlive its VM. During a canceled start, the provisional VM
record can disappear after the first observation but before the stop takes
the stack lock. A running project has a different obligation. Its frontend
needs to see the idle mapping before it can finish and acknowledge shutdown.

| Step | Source and boundary |
| --- | --- |
| `Stop`, `Resample`, `Confirm` | In `packages/runtime-core/src/provider/direct_project/stack.rs`, `stop` reads status, requests a stop and reads status again. `confirms_stop` accepts a matching named reply or the exact empty reply after an already clear or unbound provisional observation. Both require a fresh cleared stack. |
| `Select` | In `src/backends/native-direct-down.ts`, `stopRunning` publishes idle early for a running frontend and waits for its acknowledgement. A provisional start keeps the checkout in starting until host cleanup succeeds. |
| `Loss`, `Acquire`, `Release` | `selectDirectLifecycle` checks for a vacant controller journal. `selectDirectHelperStop` checks the instance lock, operation, generation, session epoch and ordered claims. `releaseSelected` in `src/lib/shared-host-lifecycle.ts` repeats the checks after acquiring the claim lock. Each successful drop retires one holder. |
| `Interrupt`, `Retry` | The initiating command can fail before either drop. The same shutdown retains its ledger. `finishIdle` requires acknowledged finalization. A starting checkout calls the native owner again, where an idle enrollment returns its status without a second stack stop. Already released claims are harmless. |
| `Finish`, `Publish` | After the last release, the helper ledger and operation marker are removed. A provisional checkout then publishes idle with the expected run. |

`Preserve` checks that a stop has sufficient evidence, that a claim is never
released after losing authority, and that an interrupted release retains the
ledger and the correct retry path. One enrollment, two claims, a single
persistent change and at most one retry yield 1,153 distinct states with
TLC 1.7.4 on Java 17, two workers and a 512 MiB heap. Fourteen controls
break the reply, ownership, ordering or retry checks. Two reachability
controls finish a provisional stop after one drop and a running stop after
an interruption before the first drop.

The Rust regression `cancelled_launch_may_retire_between_observation_and_locked_down`
checks the actual empty report. `tests/native-direct-project.test.ts` covers
changed locks and controllers, absent or incomplete receipts, a hardlinked
claim and retries. The model treats idle publication as atomic.
`tests/native-project-run.test.ts` puts that rename between the frontend's
open and stat. The frontend can reopen a new private file once and must
match the same selection at idle. Missing, aliased, changed or repeatedly
replaced records cannot acknowledge the stop.
`tests/project-shared-helpers.test.ts` checks partial
release with real helper processes and a changed home alias.

The model treats an individual claim drop and the final ledger cleanup as
separate logical operations. It assumes cooperative locking and stable
observations within a checked effect. It does not cover a crash between
individual file writes in either operation, a change that disappears
before rechecking, process birth detection, hook execution, signal timing,
disk durability or multiple competing retries. The checks establish no
progress guarantee when a lock or acknowledgement never arrives.
