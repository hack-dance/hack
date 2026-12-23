# Pinned Compose log and command ownership

[CliComposeOwnership](CliComposeOwnership.tla) checks one request with an
explicit Compose project key. A valid key identifies the selected copy.
The container labels tell the CLI which checkout owns each replica.

| Property | Implementation and regression | Negative controls |
| --- | --- | --- |
| `Exact` | [Target selection](../../../../packages/hack-cli/src/compose/target.rs) compares the literal key before looking up the [saved launch](../../../../packages/hack-cli/src/compose/launch.rs). [Pinned command tests](../../../../packages/hack-cli/tests/compose_pinned.rs) cover stale keys and unresolved names. | `negative` accepts a stale key. |
| `Engine` | [Engine verification](../../../../packages/hack-cli/src/compose/launch/engine.rs) precedes the listing. [Log checks](../../../../packages/hack-cli/src/compose/ownership.rs) verify again after success or failure. The fixture changes the daemon during a failed listing. | `first` accepts a refusal. `skip` drops the second check after an error. `last` ignores a changed daemon. |
| `Ownership` and `Scope` | [The listing parser](../../../../packages/hack-cli/src/compose/ownership.rs) checks each row and compares working directories for selected services. Tests include exited replicas, symlink aliases, comma-containing paths, invalid rows, one-offs and a branch with only a lifecycle process. | `foreign`, `mixed`, `unknown`, `invalid` and `failed` admit incomplete evidence. `other`, `oneoff` and `empty` reject harmless listings. |
| `Fresh` and `NoReplay` | [Logs](../../../../packages/hack-cli/src/compose/log_snapshot.rs) recheck the selected route. [Exec](../../../../packages/hack-cli/src/compose/exec.rs) rechecks the project and stored files. Tests change the launch, project, environment or journal during the listing and interrupt the reader. | `change` ignores drift. `replay` and `signal` transfer after a probe or cancellation. |

TLC explored 115 distinct states to depth 7 with one worker and a 512 MiB
heap. All fifteen negative controls violated their named invariant with
the expected final-state evidence.

The bound is one key, one listing and up to two engine checks. Each engine
check abstracts any retry and accepts absent optional evidence. A listing
represents a class of results, including a selected pair with different
owners. The model assumes the reader reports incomplete output and the
last recheck observes a change. It omits label parsing, daemon internals,
changes after that observation, timing and liveness. The [log reader](../cli-compose-logs/COVERAGE.md),
[companion](../cli-compose-companion/COVERAGE.md) and [exec](../cli-compose-exec/COVERAGE.md)
models cover the separate streaming and child process boundaries.
