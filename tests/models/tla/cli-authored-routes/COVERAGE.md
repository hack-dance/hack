# Authored Compose routes

[CliAuthoredRoutes](CliAuthoredRoutes.tla) follows one writer through a
fresh start, a restart with a different hostname, or a one-off on a live
generation. A stop can lose its ingress proof and return for recovery.
TLC explores 140 states to depth 11 in [the positive case](positive.cfg).
Each of the eleven negative controls must violate its named invariant.

| Property | Implementation | Negative control |
| --- | --- | --- |
| The writer must verify the original scope and roll back only new reservations before effects. | [Acquisition and rollback](../../../../packages/hack-cli/src/compose/authored/routes/admission.rs) | `negative`, `rollback` |
| A one-off must use a private document with no route labels on the selected service. | [Projection](../../../../packages/hack-cli/src/saved/compose/mutation/projection.rs) | `labels` |
| Save intent before dispatch. Keep old and new claims until readiness, target identity and proxy dispatch agree. | [Startup](../../../../packages/hack-cli/src/compose/authored/start.rs) and [target checks](../../../../packages/hack-cli/src/compose/authored/routes/traffic.rs) | `unarmed`, `trust-exit`, `forget` |
| An interrupted run cannot be replayed. Recovery stops the saved generation even if the projection is damaged. | [Generation decoder](../../../../packages/hack-cli/src/saved/compose/generation.rs) and [stop](../../../../packages/hack-cli/src/compose/authored/stop.rs) | `replay`, `oneoff`, `recover-run` |
| Uncertain container or proxy absence must leave the claims in place. | [Route retirement](../../../../packages/hack-cli/src/compose/authored/routes/retirement.rs) | `release`, `drop-early` |

The model treats a complete observation as one step. It abstracts over
Docker, TLS, individual files, interprocess locking and command timing.
The [paired command tests](../../../native-compose-routed-run-command.test.ts)
use both CLIs with real private stores and scripted engine and proxy replies.
An installed run against a live engine is separate evidence.
