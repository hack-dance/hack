# Detached startup and failed launch diagnostics

[CliAuthoredStart](CliAuthoredStart.tla) covers one detached native-format
`up` or an empty `down`, including `--recover`. A matching, authenticated
Ready observation can answer a repeat request. A transfer here enters the
lifecycle handler, which can be the [Rust owner](../cli-authored-owner/COVERAGE.md)
for an eligible project or the compatibility handler. The [live stop model](../cli-stop/COVERAGE.md)
covers the separate authenticated stop protocol. The [command timing
model](../cli-command-timings/COVERAGE.md) covers trace publication for
status and stop.

| Property | Source and transition | Regression and controls |
| --- | --- | --- |
| `Order`, `Launch`, `Verified`, `Repeat` | `Choose` in [Up](../../../../packages/hack-cli/src/authored/up.rs) checks setup and targeted service refusals first. A [live observation](../../../../packages/hack-cli/src/authored/up/report.rs) outranks an edited deadline. The [cap](../../../../packages/hack-cli/src/authored/up/refusal.rs) applies only before a fresh start without a host override. [Stop](../../../../packages/hack-cli/src/authored/down.rs) checks its budget first. | [Setup and budget tests](../../../../packages/hack-cli/tests/commands.rs) and [selection and timeout tests](../../../../packages/hack-cli/src/authored/up/tests.rs) cover precedence. Controls `setup`, `targeted`, `budget`, `cap`, `override`, `unknown`, `repeat`. |
| `Safe`, `Eligible`, `Checked`, `Retired` | `Choose` captures [private diagnostics](../../../../packages/hack-cli/src/saved/diagnostics.rs). `Change` represents a later invalidation. `Retire` attempts only the captured name after a successful repeat report or before an empty stop with an existing home. | The [drift tests](../../../../packages/hack-cli/src/authored/up/tests.rs) change a parent, file, marker or link count and add an unrelated file. The [empty stop test](../../../../packages/hack-cli/tests/commands.rs) exercises both stores. Controls `unsafe`, `refusal`, `home`, `swapped`, `marker`, `cancel`, `child`, `output`, `new-run`, `skip`. |
| `Exclusive`, `Transfer`, `Empty` | `Commit` binds the answer before [exclusive trace creation](../../../../packages/hack-cli/src/authored/timings/output.rs). `Retire` cannot hand off after an effect. A real run appearing in the [empty store](../../../../packages/hack-cli/src/saved.rs) invalidates that answer. | Trace tests check parent replacement, existing data, a symlink and a forwarded request. The [empty-store regression](../../../../packages/hack-cli/src/authored/down.rs) introduces retained state. Controls `negative` (early creation), `overwrite`, `replay`, `false-empty`. |

TLC 1.7.4 with one worker and a 512 MiB heap reached 991 distinct states
to depth five. All 21 negative controls produced the expected invariant
violation and witness fields.

The bound is one selected command, one representative diagnostic entry
from either store, one optional trace and one observed change. A pinned
entry represents a validated store marker and matching file and directory
identities. The implementation holds at most 32 attempts per store. An I/O
error can leave an attempt behind. The model checks eligibility to try
removal, without claiming successful deletion. It assumes truthful status
and identity checks and excludes a change between a final check and its
filesystem operation. It does not establish platform support, real guest
readiness, setup consent, crash durability or launch and recovery behavior.
