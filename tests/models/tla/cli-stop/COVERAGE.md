# Stopping a native project through its live owner

[CliStop](CliStop.tla) models one invocation of `down` in an authored project.
The caller can observe an empty store, leave selection with the full recovery
handler, or send one request to the current owner. The
[authored startup model](../cli-authored-start/COVERAGE.md) covers
retirement of failed launch diagnostics during an empty stop. A socket connection alone
does not stop anything. The owner performs the cleanup.

| Property | Decision and source | Regression and controls |
| --- | --- | --- |
| `Empty` | `Select` requires an empty store and a fresh check in [EmptyStore](../../../../packages/hack-cli/src/saved.rs). | `absence_is_invalidated_by_new_state_aliases_and_directory_replacement` inserts a record or swaps a directory. `false-empty` ignores that change. |
| `Admitted` | `Select` checks [the three private pins](../../../../packages/hack-cli/src/saved/live_stop.rs) and the live pool. `Dispatch` rechecks the files and cancellation after connecting in [Stop::run](../../../../packages/hack-cli/src/authored/down.rs). | `bind_requires_the_owner_and_all_three_files_then_proves_removal` changes the owner and file identities. `negative`, `stale`, `stopped-pool` and `canceled` each skip one check. |
| `SingleOwner` | After the first possible write, [Budget::request](../../../../packages/hack-cli/src/authored/down/transport.rs) returns a result to the original caller. `Finish` cannot transfer control to a second implementation. | `success_requires_a_complete_matching_result_and_eof_without_replay` checks for another connection. `replay` delegates after a lost reply. |
| `Confirmed` | `Observe` keeps the matching affirmative reply, record removal and stable directory identity independent. `Finish` requires all three. | The file and transport tests above cover a retained path, a replacement, and a mismatched or missing reply. `a_reader_that_holds_an_acknowledgement_open_cannot_extend_the_budget` exercises missing EOF. `lost-reply`, `retained` and `changed-store` report false success. |

TLC 1.7.4 with Temurin 17.0.20.1, one worker and a 512 MiB heap explored 53
distinct states to depth six. Each of the nine controls produced its named
violation. The registry checks the final witness fields for each control.

The model has one generation, one caller, one endpoint and at most one
observed checkout change before dispatch. `fresh` means the last recheck
succeeded. `healthy` records the pool observation, without assuming the
pool stays up. The model assumes a truthful owner, correct filesystem
identity and correct protocol parsing. A timeout, cancellation after
dispatch or unreadable reply can lose acknowledgment even when the owner
removed the run. The model makes no timing or eventual cleanup claim.
Independent recovery, process census, hooks and cleanup inside the VM
have their own contracts.
