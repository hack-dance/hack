# Host terminal jobs

[CliHostTerminal](CliHostTerminal.tla) follows a foreground `host exec` or
`env exec` job. The wrapper starts the program and a separate group leader.
The leader can relay a keyboard interrupt while the wrapper is paused.

| Property | Source transition | Regression and controls |
| --- | --- | --- |
| `Admitted`, `Once` | [Selection](../../../../packages/hack-cli/src/host/exec.rs) rechecks inputs after [group preparation](../../../../packages/hack-cli/src/host/foreground.rs) and before `Launch`. Only the wrapper can start the program. | [Terminal tests](../../../../packages/hack-cli/tests/host_tty.rs) reject a direct helper invocation, use a failing compatibility stub and check an invalid executable. `negative` admits a missing handshake, `stale` ignores the last check and `replay` hands off a started job. |
| `NotStopped`, `Restored` | [Exit observation](../../../../packages/hack-cli/src/process.rs) checks the kernel event type in `Done`. The [foreground owner](../../../../packages/hack-cli/src/host/foreground.rs) saves the job mode during `Suspend`, checks ownership on `Resume` and leaves another job alone in `Release`. | The process test observes a real pending stop. The [PTY fixture](../../../fixtures/tty-cancellation.py) changes echo, suspends, resumes and checks both cancellation and intentional changes on a normal exit. `stopped` accepts a stop as an exit. `suspend`, `resume`, `no-restore` and `seize` change the wrong settings or owner. |
| `Delivered`, `Confirmed` | The [leader](../../../../packages/hack-cli/src/host/leader.rs) checks pending interrupts before `Ack`. The [waiter](../../../../packages/hack-cli/src/host/wait.rs) distinguishes acknowledgment, socket EOF, a successful leader exit and the program's own result. | PTY tests exercise Ctrl-C during a wrapper pause and loss of the leader. `drop-key` forgets a queued interrupt. `no-ack`, `no-eof`, `no-exit` and `lost` accept incomplete evidence. |
| `Scoped`, `Cleaned` | In `Sweep` the wrapper still holds both identities. On wrapper loss the helper can address only its own group. An escalated wrapper also signals its direct child if the program left the group. | PTY tests keep a sibling alive and check timeout, forced wrapper loss during suspension and a direct child in another session. `caller` and `late` change the signal target. `abandon` skips the group sweep and `no-direct` misses the detached program. |

TLA+ tools 1.7.4 (TLC2 2.19, Temurin 17.0.20.1, one worker, 512 MiB
heap) explored 393 distinct states to depth 13. Seventeen negative
controls violated the named invariants. The registry checks each set of
witness fields in the final state of its counterexample.

There is one wrapper, one leader, one program and one possible unrelated
foreground owner. The job changes one abstract terminal mode. Suspension
and resume can repeat. One pending interrupt can race exit. A timeout
represents a deadline on piped input. The model collapses the grace period
and escalation into a cleanup attempt. The child field records the last
observation before collection. A lost wrapper cannot publish a final
receipt. [CliHost](../cli-host/COVERAGE.md) covers diagnostics separately.

This safety model assumes a working terminal, an isolated process group,
a truthful private channel and stable child identities until reap. It does
not prove signal delivery, scheduler progress, actual keyboard timing,
cleanup after both owners die, termination of descendants that change
groups or recovery after an operating system failure. The PTY tests
exercise the kernel operations on each target.
