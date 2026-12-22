# Resuming a routed Direct VM

[CliDirectResume](CliDirectResume.tla) starts with a running project.
The caller can be the original client or another installed CLI using the
same Native runtime. [The lifecycle handler](../../../../packages/hack-cli/src/native/direct/lifecycle.rs)
sends the request inside the [existing owner's checks](../../../../packages/hack-cli/src/native/https/client/direct.rs).
Fresh acquisition belongs to a separate operation.

TLC reaches 122 states. Each of the ten controls must fail its own
invariant with the selected trace fields.

| Control | Invariant | Fault |
| --- | --- | --- |
| `negative` | `BeforeRequest` | Inspect the selected port only after sending the request. |
| `peer` | `CanResume` | Refuse an otherwise valid client because it did not start the owner. |
| `stale` | `LiveLease` | Send after observing a replaced lease. |
| `released` | `LiveLease` | Dispatch while a release record and the old lease file coexist. |
| `unverified` | `LiveLease` | Dispatch after losing proof of the route claims. |
| `released-ready` | `StillHeld` | Report readiness after the owner records a release. |
| `retry` | `NoReplay` | Repeat a request after losing its reply. |
| `listener` | `SameListener` | Accept another listener on the original port. |
| `missing` | `StillHeld` | Report readiness after losing the lease. |
| `drop` | `ReportReady` | Suppress a verified peer result. |

`NoDeadEnd` requires a transition at each unfinished step. The model
treats the last lease observation as the dispatch decision. It cannot
make a file check atomic with a runtime request. It assumes accurate
identity and TLS observations. The [installed test](../../../../packages/hack-cli/tests/direct_project/authored.rs)
changes both a selected value and the HTTPS port. It reads the service
over trusted HTTPS before and after rejection, then checks that the
valid restart applied the new value.
