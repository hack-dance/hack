# Foreground Compose execution

[CliComposeExec](CliComposeExec.tla) follows one foreground command on
the base or a branch. The CLI may transfer a passive request to a handler
that can finish selection. After a usage attempt, warning or Docker launch,
every path must finish here.

| Property | Implementation and regression | Negative controls |
| --- | --- | --- |
| `Admitted` | [Selection](../../../../packages/hack-cli/src/compose/target.rs) identifies the copy and its overlay. [Exec](../../../../packages/hack-cli/src/compose/exec.rs) checks the project, launch and generated files before `Dispatch` and again after `Warn`. [Integration tests](../../../../packages/hack-cli/tests/compose_exec.rs) exercise overlay disagreement, generated files and the fingerprint warning. | `negative` accepts stale inputs. `overlay` runs on a mismatch. `cancel` ignores a pending signal. `after-warning` and `after-usage` ignore changes during output or a usage update. |
| `Usage` | [Branch usage](../../../../packages/hack-cli/src/compose/usage.rs) preserves the original name and stages a private file. [Branch tests](../../../../packages/hack-cli/tests/compose_exec/branch.rs) cover explicit and implicit selection, stale overrides, an overlay refusal and local usage after a failed command. | `base` updates the base. `early` writes before transfer. `skip-usage` omits an update. |
| `Once` | Only `Decline` may transfer a request, before local usage, output or a launch attempt. A failed [spawn](../../../../packages/hack-cli/src/host/program.rs) is a terminal outcome. The tests check the compatibility marker and use an executable without an interpreter. | `warning` hands off after warning. `replay-usage` transfers after an update. `retry` hands off after a failed launch. |
| `Scoped`, `Confirmed` | `Inspect` checks the exit status and current selection. `Explain` uses the [status reader](../../../../packages/hack-cli/src/compose/status.rs) and rechecks the selection. Tests distinguish a running service, a stopped service, unreadable output and changes before and during the read. | `wrong-exit` and `old-project` probe the wrong target. `incomplete`, `running` and `replacement` issue an unsupported hint. |
| `Interrupted`, `Preserved` | [Inherited waiting](../../../../packages/hack-cli/src/process/inherited.rs) supplies the child status. `Finish` and `Explain` respect a pending interruption. Tests check raw streams, PTY exit, signal forwarding and exit 1 from a running service. | `ignore` masks an interruption. `changed-exit` replaces a child status. |

TLC 2.19 from TLA+ tools 1.7.4 on Temurin 17.0.20.1 explored 299 distinct
states to depth 9 with one worker and a 512 MiB heap. Each of the eighteen
negative controls produced a counterexample. The registry checks all
witness fields in the final state.

The bound is one child, one optional branch update, one optional warning,
one input change, one pending signal and at most one status listing.
`RecordUsage` includes the worktree notice and the best-effort write.
The [ownership model](../cli-compose-ownership/COVERAGE.md) covers any
separate listing for a pinned request. A change stands for a difference
observable by the next check. `Dispatch` records the last check, without
locking any files. `Explain` samples the listing and final check together.
Changes during a read are represented by `Change` in the listing phase.
The model assumes the listing describes the selected service when complete.
It excludes undetected changes between reads, process scheduling, signal
delivery guarantees, exit of a remote process, interactive job control,
concurrent writes between validation and rename, provider reads and the
internals of the other handler.
