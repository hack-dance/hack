# Host command ownership and diagnostics

[CliHost](CliHost.tla) follows one nonterminal `host exec` or `env exec`
invocation. The caller can lose the wrapper, cancel the job or reach the
deadline while the observer is still obtaining process start times.

| Property | Source transition | Regression and controls |
| --- | --- | --- |
| `Admitted`, `Once` | [Selection](../../../../packages/hack-cli/src/host/exec.rs) checks the checkout and [environment](../../../../packages/hack-cli/src/config/environment/host.rs) again before `Launch`. A started job cannot transfer to another handler. | [Host tests](../../../../packages/hack-cli/tests/host_exec.rs) count launches, keep literal arguments intact and check that a failed spawn never runs a shell. `negative` launches on stale input. `handoff` repeats a completed command. |
| `Scoped`, `Cleaned` | [Program](../../../../packages/hack-cli/src/host/program.rs) creates the group. [Job](../../../../packages/hack-cli/src/host/wait.rs) handles `Cancel`, observes `Exit` with WNOWAIT and sends the final group signal in `Sweep` before `Reap`. | Host tests cover a stubborn descendant, a leader that exits early, two signals, the grace period and inspection after wrapper loss. `caller`, `saved-pid`, `reaped` and `leader` change the signal target. `no-sweep` reaps too soon. |
| `Preserved` | The [observer](../../../../packages/hack-cli/src/host/observe.rs) may finish `RecordStart` after the child exits. `Complete` uses the waiter's result even when storage fails. | Host tests verify a nonzero exit through a pipe, a failed diagnostic write and timeout status 124. `storage` changes the exit on write failure. `timeout` loses the deadline result. |
| `Confirmed`, `Retained` | [Process evidence](../../../../packages/hack-cli/src/host/processes.rs) and [record identity](../../../../packages/hack-cli/src/host/record.rs) determine whether both processes are gone. The [store](../../../../packages/hack-cli/src/host/store.rs) rechecks the current receipt in `Reconcile` and preserves running receipts in `Expire`. | Module tests cover placeholder columns, changed or removed records, the seven-day boundary and throttling. `incomplete` retires unknown evidence, `replacement` overwrites a later record and `expire-running` loses a live receipt. |

The pinned TLA+ tools 1.7.4 (TLC2 2.19, Temurin 17.0.20.1, one worker,
512 MiB heap) explored 371 distinct states to depth 11. Twelve controls
violated their named invariants. The registry checks witness fields together
in the final counterexample state.

There is one detached child group, one effective cancellation cause, one
start record, one possible terminal write and one later inspection. An
interruption represents either signal. A sweep represents the attempted
group signal, including escalation on a second request or elapsed grace.
After wrapper loss the child state records the last observation. The later
snapshot is independent. Expiry represents a passed retention deadline.

This finite safety check assumes kernel group ownership until reap, faithful
observations and correct handling of private paths. It does not model
terminal job control, simultaneous signal ordering, wall time, descendants
that leave the group, successful signal delivery, a replacement after the
last file check, survival across a power loss or eventual completion.
