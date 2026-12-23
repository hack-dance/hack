# Proxy and DNS addresses for a foreground Compose run

[CliComposeIngress.tla](CliComposeIngress.tla) covers the decision to
reuse or inspect the addresses, publication and refresh after a failed
one-off. The [positive configuration](positive.cfg) reaches 400 distinct
states at depth 8. Eighteen negative controls change one decision each.

| Property | Implementation and evidence | Controls |
| --- | --- | --- |
| Only a complete pair under the current settled generation and engine can skip discovery. | [Record selection](../../../../packages/hack-cli/src/compose/ingress/record.rs) checks both container identities. [Process tests](../../../../packages/hack-cli/tests/compose_run/ingress.rs) vary the engine, context, generation, schema and identities. | `negative`, `generation`, `unsettled`, `invalid` |
| Only a complete read publishes a pair. Confirmed absence invalidates the prior record. A transport error alone leaves it intact. | [The probe](../../../../packages/hack-cli/src/compose/ingress.rs) uses the launcher's environment. [Record publication](../../../../packages/hack-cli/src/compose/ingress/record.rs) checks the prior bytes, generation and engine again. [The writer](../../../../packages/hack-cli/src/saved/write.rs) holds the stack directory through rename. | `overwrite`, `partial`, `forget`, `retain` |
| A missing override must be omitted from the command. Changed inputs, handoff or cancellation cannot start a second owner. | [Dispatch](../../../../packages/hack-cli/src/compose/run.rs) prepares both argument lists and rechecks the selection after the dependency probe. [Override publication](../../../../packages/hack-cli/src/compose/run/internal.rs) validates the store, addresses and trust material. | `unused`, `drift`, `replay`, `late` |
| A fresh lookup also answers the failure check. A failed run that used a record may inspect the stack once. Its original result stands. | [The refresh](../../../../packages/hack-cli/src/compose/run/internal.rs) can change only the next invocation. [Process tests](../../../../packages/hack-cli/tests/compose_run/ingress.rs) count calls, compare file contents and check exit codes after failed writes and changed addresses. | `again`, `success`, `retry`, `mask`, `winner`, `skip` |

## Bounds and assumptions

One installed stack, one selected checkout and one foreground command
with DNS enabled. The model allows one address lookup and one dependency
check. A partial reply represents one usable address that produces an
override. No address means no additional reason to mount an override in
this model. Observed changes include competing writers and replacements
of the selected parent. The observations are assumed accurate. The model
does not close the interval between validation and rename, guarantee a
working engine or network, or cover power loss. A command that exits
while the addresses change can already have performed work.

[Global stack changes](../ingress-address-record/IngressRecord.tla)
model the tokens around install and shutdown. [Service rendering](../cli-compose-internal/COVERAGE.md)
covers network and trust selection. [One-off dispatch](../cli-compose-run/COVERAGE.md)
covers dependency reuse and cancellation after startup. The process tests
also exercise TLS-only requests, explicit addresses, bounded reads,
signals and the [direct access hint](../../../../packages/hack-cli/src/compose/ingress/access.rs).
Docker response parsing, filesystem permissions, the optional inventory
read for that hint and live container behavior remain outside this model.
