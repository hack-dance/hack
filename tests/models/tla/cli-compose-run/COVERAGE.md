# Foreground Compose one-offs

[CliComposeRun.tla](CliComposeRun.tla) follows one foreground `hack run`
from selection through a single child exit. TLC visits 1,256 distinct states
at depth 10 in [the positive configuration](positive.cfg). Thirty-one
negative controls check that the model catches a broken transition.

| Property | Code and evidence | Controls |
| --- | --- | --- |
| Only an admitted request can start writing. Transfer ends when the request attempts a local update. | [Foreground selection](../../../../packages/hack-cli/src/compose/foreground.rs) and [Run::prepare plus the prepared command variants](../../../../packages/hack-cli/src/compose/run.rs) finish the checks and resolve both commands before [the Git update](../../../../packages/hack-cli/src/compose/run/exclude.rs). | `negative`, `fallback`, `drift-replay`, `interrupt` |
| A branch records local usage without editing the tracked registry. A linked worktree notice goes to stderr. Even a failed update ends the option to transfer. | [Shared foreground handling](../../../../packages/hack-cli/src/compose/foreground.rs) reports the selected copy and applies the [usage update](../../../../packages/hack-cli/src/compose/usage.rs). | `tracked`, `channel`, `usage-replay` |
| After recording usage the same branch must still be selected. A routed service gets that branch's labels before runtime metadata. | [Branch routing](../../../../packages/hack-cli/src/compose/run/metadata/branch.rs) rewrites each site. [Branch tests](../../../../packages/hack-cli/tests/compose_run/branch.rs) exercise explicit and implicit selection, changed files and a checkout switch. | `retarget`, `shared`, `labels` |
| The dependency check requires complete metadata. An observed change before dispatch stops the run. | [Metadata](../../../../packages/hack-cli/src/compose/run/metadata.rs) omits keys a service owns. [Publication](../../../../packages/hack-cli/src/compose/run/generated.rs) checks the previous bytes before rename and the installed bytes before use. | `partial`, `drift` |
| Runtime metadata precedes the optional reference file. Only interpolation names may reach disk. An old reference file stays usable when the last binding disappears. | [Reference rendering](../../../../packages/hack-cli/src/compose/run/environment.rs) receives names and scopes from [the shared resolver](../../../../packages/hack-cli/src/compose/managed.rs). [Environment tests](../../../../packages/hack-cli/tests/compose_run/environment.rs) check graph ordering, scope changes, stable bytes and empty overrides. | `before`, `literal`, `bypass`, `ignore` |
| An occupied or replaced claim cannot authorize an update. The owner releases its claim before Docker starts. | [Claim and tests](../../../../packages/hack-cli/src/registry_lock.rs) compare the held inode and receipt. [Held writes](../../../../packages/hack-cli/src/saved/write.rs) publish through a pinned parent. | `busy-replay`, `stale-write`, `unlink`, `retain` |
| An explicit overlay mismatch skips the probe. Only a successful running row for the target may skip dependencies. A failed probe still launches Compose with dependency reconciliation enabled. | [The one-off handler](../../../../packages/hack-cli/src/compose/run.rs) checks individual JSON lines, including mixed malformed and valid lines. | `omit`, `mismatch`, `other`, `stopped`, `array`, `empty`, `failed`, `force`, [`abort-on-probe-failure`](abort-on-probe-failure.cfg) |
| An observed cancellation before launch prevents execution. Child failure never dispatches again. | [Inherited process handling](../../../../packages/hack-cli/src/process/inherited.rs) returns the terminal status. [Process tests](../../../../packages/hack-cli/tests/compose_run.rs) count probes and launches, change the project during a probe, interrupt the probe and the child, and exercise pipes and a PTY. | `late`, `retry` |

The model selects a base instance, an explicit branch or a linked worktree.
It bounds each request to one optional usage update, one attempt to prepare
local files, one optional claim and contender, at most one status probe,
one final observation and one signal. It treats the branch notice and
local update as one step and abstracts site rewriting by its outcome. The model treats publication and
release as one step between cancellation checks. It represents the
reference file by its content class and assumes cleanup of an owned
receipt succeeds. It does not explore YAML parsing or byte encodings.
The listing summarizes whether a usable row exists. A recorded
change includes a different project, launch, overlay or generated file.
The model assumes that observed file changes are reported and that an
interrupted probe returns. It does not model filesystem races within
rename, changes after the last check, signal delivery by the OS, Docker
internals, dependency caches, provider calls or detached commands.
[External delivery](../cli-external-delivery/COVERAGE.md) covers the
provider handoff and changes observed during approval.
