# Foreground and detached startup and whole-project restart

[CliAuthoredOwner](CliAuthoredOwner.tla) follows one foreground or detached generation.
A restart can first stop one previous owner. The
[startup selection model](../cli-authored-start/COVERAGE.md) covers the
earlier choice to refuse, report a repeat or enter the lifecycle handler.
The [environment model](../cli-authored-environment/COVERAGE.md) covers
private delivery to an already running service.

| Invariants | Implementation | Regression evidence |
| --- | --- | --- |
| `Replacement`, `NoTransfer`, `Authorized` | [Restart](../../../../packages/hack-cli/src/authored/up/fresh/restart.rs) checks the replacement, asks one selected owner to stop and waits for independent retirement. [Handoff](../../../../packages/hack-cli/src/authored/up/fresh.rs) checks the worker before granting admission. | [Stop and replacement cases](../../../../packages/hack-cli/src/authored/tests.rs) exercise all four combinations of acknowledgment and retirement. [Protocol tests](../../../../packages/hack-cli/src/authored/up/fresh/tests.rs) reject an unexpected message or disconnect. |
| `RefusalFrame`, `RefusalOutcome` | The [pool worker](../../../../packages/hack-cli/src/authored/up/fresh/pool.rs) releases admission before sending a bounded rejection. The launcher requires a clean exit and EOF. | [Protocol tests](../../../../packages/hack-cli/src/authored/up/fresh/pool/protocol.rs) cover recovery, release failure, cancellation, an open writer and malformed or misplaced frames. |
| `BootSettings` | [Boot options](../../../../packages/hack-cli/src/native/boot.rs) validate watcher rules and the admission reuse limit before a replacement asks the old owner to stop. | [Command and reference tests](../../../../packages/hack-cli/src/native/boot/tests.rs) compare request environments. The [installed restart test](../../../../packages/hack-cli/tests/direct_project/examples.rs) checks the VM boot identity and PostgreSQL start time after a refusal. |
| `Machine`, `Immutable` | [Pool and images](../../../../packages/hack-cli/src/authored/up/fresh/pool.rs) use the pinned machine policy and one lookup per canonical reference. [Compiler selection](../../../../packages/runtime-core/src/provider/graph/native/selection.rs) binds every resolved ID to the review. | Pool tests cover host restriction, source grant, base store, platform and alias cases. [Selection tests](../../../../packages/runtime-core/src/provider/graph/native/selection/tests.rs) compare a direct preview with a persisted source and reject missing or foreign pins. |
| `Fresh`, `Once` | [Startup delivery](../../../../packages/hack-cli/src/authored/environment/start.rs) selects source keys again under admission. [Private input](../../../../packages/runtime-core/src/provider/managed_environment/startup.rs) binds the document to the run and review. | [Delivery tests](../../../../packages/hack-cli/src/authored/tests/delivery.rs) decode the private frame and change an input after image selection. |
| `Observed`, `Bound`, `Confirmed`, `Removal`, `Success` | [Supervision](../../../../packages/hack-cli/src/authored/up/fresh/runtime.rs) waits for an exact Ready reply. The [saved record owner](../../../../packages/hack-cli/src/saved/admission.rs) pins receipts and verifies the terminal journal before retiring records. | Protocol and journal fixtures cover stale identities, incorrect goals, changed files and incomplete cleanup. |
| `Recovery`, `StopAuthority`, `Framed` | The worker retains an interrupted admission for recovery and refuses a stop after an ownership change. It buffers Ready and terminal documents across cancellation. | [Owner tests](../../../../packages/hack-cli/src/authored/tests.rs) check the retained identity and inventory. [Supervisor tests](../../../../packages/hack-cli/src/authored/up/fresh/runtime.rs) split the two responses and exercise a refused stop followed by a fresh request. |
| `Attached` | [Foreground launcher](../../../../packages/hack-cli/src/authored/up/fresh/attachment.rs) asks only the current owner to stop when its peer closes. | Ctrl-C, SIGHUP, SIGTERM, an external stop and a stale or detached launcher. |
| `Fresh` | [Storage selection](../../../../packages/hack-cli/src/authored/environment/start/storage.rs) verifies the private install and rechecks the witness and manifest before delivery. | A replaced manifest, a changed ELF and an unverified helper. |
| `KeyReady`, `Manifest`, `Channel` | The launcher authenticates the selected inputs before stopping the old generation. The owner checks the run, selectors and service names before dispatch. Only the launcher sends the private document to the captured runtime. | [Channel tests](../../../../packages/hack-cli/src/authored/up/fresh/channel.rs) exercise descriptor transfer, a real intermediate exec and EOF. The delivery tests reject a changed key, a second delivery and a mismatched fingerprint record. |
| `RouteSelection`, `Recorded`, `Matched`, `Serving` | [Route admission](../../../../packages/hack-cli/src/native/https/client.rs) checks the binaries, persists one identity, matches the shared owner and probes every host before Ready. | [Routed start](../../../../packages/hack-cli/src/authored/tests/routes.rs) and [isolated TLS](../../../../packages/hack-cli/src/native/https/frontend/tests.rs). |
| `Journal`, `Released` | [Retirement](../../../../packages/hack-cli/src/saved/admission.rs) waits for the Removed journal and confirmation for this lease. | [Incomplete release and stale intent](../../../../packages/hack-cli/src/authored/tests.rs). |

TLC 1.7.4 reached 986 distinct states at depth 17. The 54 negative
controls each change one transition and require a specific invariant
violation and witness. The positive run includes ordinary completion,
recovery after an exited provider and a request without a share grant.

The invalid-boot control lets a replacement ask for a stop before it
reports invalid settings. The model detects the stop request even before
the old owner acknowledges it. The changed-policy control covers a
later disagreement between the launcher and the worker.

The pool cases track the reservation from acquisition to release. A
refusal can be reported only after a confirmed pre-boot failure. A lost
reply or a later image failure leaves the outcome uncertain. Both paths
end the command before delivery. The model abstracts message contents
and represents the open writer and extra bytes by the same event.

The routed cases cover a matching lease or a failure at one boundary.
The model treats owner authentication and successful TLS proof as external
observations. A failed proof models the point before recovery begins.

The model represents a single failure at a time. A send counts the first
attempt even if its reply is lost. It assumes accurate filesystem identity,
runtime and peer observations. It abstracts image download time, guest
execution, process scheduling, locking, signal delivery, crash recovery and
changes between a final check and a system call. A failed start can retain
evidence for recovery. Live pool behavior needs an installed VM test.
