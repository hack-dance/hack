# Native status and stop timings

[CliCommandTimings](CliCommandTimings.tla) covers the native-format Rust
handlers for `ps`, `down` and an empty `down --recover`. It starts after
engine and option selection. The [stop model](../cli-stop/COVERAGE.md)
covers the live protocol. The [startup model](../cli-authored-start/COVERAGE.md)
covers the different timing and diagnostic rules for a detached start.

| Property | Source and transition | Regression and controls |
| --- | --- | --- |
| `Delayed`, `Transfer` | `Inspect` represents a bounded read. `Decide` separates a [refused connection](../../../../packages/hack-cli/src/authored/down.rs) before sending from a dispatched stop with an unknown result. A transfer drops the [prepared destination](../../../../packages/hack-cli/src/authored/timings/finite.rs). | The dropped plan test follows a successful read. The [entry point](../../../../packages/hack-cli/tests/commands.rs) hands a retained start to the lifecycle handler once. Controls `negative` (early creation), `retry`, `write`. |
| `Exclusive`, `Cancelled`, `Disabled` | `Change` samples one interruption, competing file or replaced parent. `Publish` represents the [held parent check, exclusive creation and best-effort writes](../../../../packages/hack-cli/src/authored/timings/output.rs). Without flags the [collector](../../../../packages/hack-cli/src/authored/timings/finite.rs) is absent. | The destination tests replace the parent and try existing files and links. The collector tests disable collection and interrupt before publication. Controls `exists`, `replaced`, `cancel`, `disabled`. |
| `Outcome`, `Streams`, `Ordering` | `Publish` records [the command result](../../../../packages/hack-cli/src/authored/observe.rs) independently of a failed provider read or a successful read followed by drift. `Render` orders stderr against the result or refusal. | The [outcome tests](../../../../packages/hack-cli/src/authored/timings/finite.rs) exercise both directions and a timeout. The [command tests](../../../../packages/hack-cli/tests/commands.rs) compare JSON, stop diagnostics and invalid budget ordering. Controls `probe`, `drift`, `warning`, `inline`, `order`. |

TLC 1.7.4 with one worker and a 512 MiB heap reached 444 distinct states
to depth six. All twelve negative controls produced the expected invariant
violation and witness fields.

The bound is one invocation, at most one provider read, one stop request
and one optional trace. A partial file can remain after a write error.
Cancellation represents a signal observed before creation. The model
assumes accurate identity checks and working clocks. It omits a change
between the last check and open, interruption during output, byte-level
formatting, process crashes, real runtime behavior and filesystem durability.
