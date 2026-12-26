# Native service command environment selection

[CliAuthoredEnvironment](CliAuthoredEnvironment.tla) starts after
[selection](../cli-authored-selection/COVERAGE.md) has found a Ready run.
The selected branch and run determine which startup record can supply
the overlay and profiles. An eligible primary checkout can be the only
source of a local layer. For a Direct VM the checked reservation or run
is the selector record. The fingerprint only advises about drift.

| Property | Implementation and regression | Negative controls |
| --- | --- | --- |
| `NoGuess`, `Refusal`, `Explain`, `Proceed` | [Admission](../../../../packages/hack-cli/src/authored/environment.rs) checks the run, selected layer names and eligibility. [Selection tests](../../../../packages/hack-cli/src/authored/tests/selection.rs) exercise missing, foreign, ambiguous and unreadable inputs. | `negative`, `foreign`, `primary`, `name`, `uncertain`, `eligibility`, `current` |
| `Proceed`, `Fresh` | The [nested checkout regression](../../../../packages/hack-cli/src/authored/tests/delivery.rs) checks an empty project inside a linked worktree. A primary layer alone has no effect. Changing the Git file, return path or nearest checkout, or adding a local layer invalidates the decision. The [terminal test](../../../../packages/hack-cli/src/authored/tests/interactive.rs) checks one dispatch with an empty frame. | `nested`, `nested-checkout`, `nested-layer` |
| `Fresh` | [The plan](../../../../packages/hack-cli/src/config/plan/service.rs) and [session](../../../../packages/hack-cli/src/authored.rs) recheck input roles, directory identities, the receipt and runtime. [Delivery tests](../../../../packages/hack-cli/src/authored/tests/delivery.rs) change the record, layers, tracked role and [reader key](../../../../packages/hack-cli/src/config/environment/keys.rs) before dispatch. | `record`, `receipt`, `binary`, `checkout`, `layer`, `role`, `reader`, `cancel` |
| `ValueFree`, `NoSend`, `Terminal` | [Service command](../../../../packages/hack-cli/src/authored/command.rs) refuses an unknown selection with layer names before resolving values, dispatching or attaching a terminal. [Selection tests](../../../../packages/hack-cli/src/authored/tests/selection.rs) exercise both forms of exec and a one-off. | `read`, `send`, `attach` |
| `Private`, `SourceKeys`, `Advice` | The [delivery regression](../../../../packages/hack-cli/src/authored/tests/delivery.rs) decodes a [private frame](../../../../packages/runtime-core/src/provider/managed_environment/service.rs) with two destinations for the same source. The frame excludes the reader key. The advisory check counts that source once after confirmed exec. | `extra`, `credential`, `empty`, `remap`, `warn` |
| `Once`, `Restored` | [Interactive tests](../../../../packages/hack-cli/src/authored/tests/interactive.rs) exercise cancellation and a lost reply after dispatch. The CLI reaps its child, attempts terminal restoration and never resubmits. | `replay`, `restore` |
| `Bound`, `Fresh`, `Private` | The [authored review](../../../../packages/hack-cli/src/native/direct/authored.rs) pins the effective selection. [First launch and exec](../../../../packages/hack-cli/src/native/direct/tests/graph.rs) check source and destination names, late changes, scope and lost replies. | `binding`, `overlay`, `profile`, `premap`, `fallback` |
| `Admitted`, `Private`, `Fresh` | [Stream admission](../../../../packages/hack-cli/src/native/direct/exec/stream.rs) reserves a live service, checks its generation and repeats source and selector checks before sending a command. | `unsupported`, `wrong-boot`, `wrong-pid`, `early`, `generation` |
| `Isolated`, `Restored` | [Installed checks](../../../../packages/hack-cli/tests/direct_project/stream.rs) verify that the one-off sees a shared volume and a fresh writable layer. The [terminal relay](../../../../packages/hack-cli/src/native/direct/exec/stream/relay.rs) restores the caller's terminal on interruption. | `reuse`, `disarm` |
| `NoGuess`, `ValueFree`, `Fresh` | [Direct launch](../../../../packages/hack-cli/src/native/direct/authored.rs) binds the selected primary. [Installed checks](../../../../packages/hack-cli/tests/direct_project/authored.rs) exercise inheritance, checkout precedence and refresh after restart. | `unverified`, `isolated`, `return-link` |
| `Fresh`, `Private`, `Admitted` | The [finite hook owner](../../../../packages/hack-cli/src/compose/authored/hooks/direct.rs) binds the reviewed plan and project lease. Its [shutdown handoff](../../../../packages/hack-cli/src/config/environment/access/hooks/authored.rs) separates selected slots from guest values. The [child check](../../../../packages/hack-cli/src/native/direct/tests/graph/hooks.rs) exercises a live parent lease. | `hook-lease`, `hook-plan`, `winner`, `hook-owner`, `hook-name`, `hook-extra`, `host-guest` |
| `Admitted`, `Fresh`, `Private` | The [host controller](../../../../packages/hack-cli/src/compose/lifecycle/hooks/native/authored.rs) sends only the selected managed destinations to the process. It checks the current controller, attempt and any adopted listener before VM launch. | `process-peer`, `process-controller`, `process-attempt`, `process-listener`, `process-session` |

The finite instance covers three pool commands, Direct VM startup,
bounded exec, interactive exec, one-off run, persistent host commands and detached shutdown handoff.
It includes four record states,
four layer selections shared by both engines, eligibility and five outcomes
after dispatch. With a missing or foreign record the pool also covers
a nested project without local layers. A Direct VM can isolate the checkout.
Both paths reject an unverified Git pair. The recheck covers nine observations for the pool,
twelve for Direct startup and bounded exec, and thirteen for an admitted
stream. Selecting a Direct primary adds a possible change to its Git return
link. The first exchange carries identifiers only. Cancellation can require
terminal restoration before the first send.
For a detached hook the model checks the owner before delivery. The
shutdown worker accepts only the selected slot. A change of lease, plan or
winning layer prevents delivery. The guest never receives that slot.
[Direct project ownership](../cli-direct-project/COVERAGE.md) covers phase
ordering and recovery after a lost reply.

TLC reaches 2,482 distinct states. Each of the 55 negative controls must violate
its registered invariant with the expected witness.

The model abstracts a complete compiler plan and readable inputs into
eligibility. The frame and digest are sets of names. The model assumes
detectable changes and successful terminal restoration. It checks the
decision to restore, even when the reply is lost. It models the guest's
choice of layer without simulating the overlay filesystem. It does not establish
filesystem atomicity, changes after the last check, cryptographic
correctness, OS terminal behavior or live provider effects. See also
[terminal ownership](../cli-terminal/COVERAGE.md).
