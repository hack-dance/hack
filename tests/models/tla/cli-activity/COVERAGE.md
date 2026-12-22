# Recording a native stop

[CliActivity](CliActivity.tla) starts with one lifecycle result. A stop
that also needs login intent or background retention work goes to the full
handler. For a direct stop the writer either holds the shared lock or has
timed out. One rotation keeps the old file linked. A second retires it.

| Invariant | Implementation boundary | Regression and negative control |
| --- | --- | --- |
| `OneHandler` | `Select` uses [Down::admitted](../../../../packages/hack-cli/src/activity/lifecycle.rs) before direct dispatch. A handoff leaves the other handler responsible for the record. | `explicit_stops_use_the_deepest_registry_match_and_respect_other_owners` checks intent and the command store. `negative` skips the handoff. |
| `BestEffort` | `Fail` drops a record without changing the observed result. [Down::finish](../../../../packages/hack-cli/src/activity/lifecycle.rs) only borrows that result. | `direct_down_records_once_and_leaves_login_intent_to_the_lifecycle_handler` makes the log a directory on Apple Silicon. `change-exit` converts a successful command to failure. |
| `PrivateFile` | `Open` requires an owned regular file and private permissions in [append](../../../../packages/hack-cli/src/activity/append.rs). | `rotate_only_the_held_private_file_and_separate_torn_lines` tests permissions and a symlink. `unsafe` skips that check. |
| `Serialized` | `Rotate` represents a competing rotation while this writer is between open and verification. It cannot run under the [shared lock](../../../../packages/hack-cli/src/activity/lock.rs). | `concurrent_clients_append_complete_unique_lines` and `a_dead_owner_is_recovered_only_with_an_exclusive_recovery_directory` exercise lock ownership. `rotate-locked` allows a second rotator. |
| `Retained` and `AtMostOnce` | `Check` retries a completed unlocked append only after its link count falls to zero. `Visible` contains the current and retained copies of that record. | `a_timeout_never_rotates_or_releases_another_owner_and_retries_unlinked_writes` changes the named file twice. `retired` accepts a lost entry. `repeat` appends again while the old copy is still linked. |

TLC 1.7.4 with one worker and a 512 MiB heap reached 129 distinct states
to depth ten. Each of the six controls violated its intended invariant.
The registry checks fields in each final witness.

The bound is one writer, one result (0, 1 or 143) and up to two competing
rotations. The model starts after any rotation the writer performs itself.
Visibility is checked at completion. Later rotation can discard either file.
It assumes cooperative writers, accurate link counts and file identity,
an intact single append or a failed write, and a truthful lock result.
It excludes arbitrary external replacement, PID identity, partial data after
a crash, durability and service shutdown. [CliStop](../cli-stop/COVERAGE.md)
covers the separate stop request and its acknowledgment.
