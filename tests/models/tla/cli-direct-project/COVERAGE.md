# Direct VM startup and recovery

[CliDirectProject](CliDirectProject.tla) follows a checkout and branch through
at most two attempts. It covers a new project and one with an idle owner.
An enrollment or owner handoff can fail. A lost reply or cancellation can
leave a live VM. A stop can also lose its reply.

| Property | Implementation and regression | Negative controls |
| --- | --- | --- |
| `PoolBeforeOwnership`, `Once` | [Binding and launch](../../../../packages/hack-cli/src/native/direct/state.rs) select the pool only on a confirmed negative check for a new project. [Wire tests](../../../../packages/hack-cli/src/native/direct/tests.rs) count submissions. | `negative`, `guess`, `retry` |
| `ValidBefore`, `ReadyAfter`, `NoHookReplay` | [Finite startup hooks](../../../../packages/hack-cli/src/compose/lifecycle/hooks/native.rs) run on a fresh attempt. The [owner](../../../../packages/hack-cli/src/native/direct/owner.rs) waits for the final check before reporting success. [Hook tests](../../../../packages/hack-cli/src/native/direct/tests/hooks.rs) exercise partial failure, cancellation and input changes. | `before`, `after`, `hooks` |
| `SamePeer`, `HostValues`, `OneFrame` | The [private handoff](../../../../packages/hack-cli/src/native/direct/owner/handoff.rs) authenticates the child process and sends at most one frame of values for the selected host target. [Isolated tests](../../../../packages/hack-cli/src/config/environment/access/hooks/tests.rs) check the contents against the original selection. | `peer`, `scope`, `key`, `redeliver`, `collision`, `omit` |
| `CurrentInputs` | The [worker](../../../../packages/hack-cli/src/native/direct/owner.rs) must accept the selected sources and confirm ownership before launch. The [installed test](../../../../packages/hack-cli/tests/direct_project/managed.rs) covers service and global values with a process-only key. | `changed`, `cancelled`, `lost`, `swapped` |
| `SingleProcess`, `OwnedProcess`, `StopFirst` | [Host sessions](../../../../packages/hack-cli/src/compose/lifecycle/controller/native.rs) use the same process record on handoff and retirement. [Installed tests](../../../../packages/hack-cli/tests/direct_project/processes.rs) verify one launch, readiness rollback and shutdown order. | `duplicate`, `foreign`, `premature` |
| `Withdrawal`, `CurrentInputs` | A [registered owner](../../../../packages/hack-cli/src/native/direct/owner.rs) observes withdrawal before the channel closes. A changed [helper operation or epoch](../../../../packages/hack-cli/src/shared_host/instance/native.rs) invalidates the receipt. | `abandon`, `superseded` |
| `NoDependents`, `SameClaim` | [Helper cleanup](../../../../packages/hack-cli/src/compose/lifecycle/hooks/native/helpers.rs) checks the host session and current claims. The [installed test](../../../../packages/hack-cli/tests/direct_project/helpers.rs) checks the environment and the lifetime of a loopback listener. | `dependent`, `stale` |
| `RetainedLedger`, `VerifiedOwner`, `SameClaim`, `NoHookReplay` | [Idle cleanup](../../../../packages/hack-cli/src/shared_host/instance/native.rs) retains the original acquisition ledger if a release fails. A later request must confirm ownership and a vacant session before it retries those claims. The [installed test](../../../../packages/hack-cli/tests/direct_project/helpers.rs) interrupts cleanup with a second link to a test claim and checks that no hooks repeat. | `erase`, `unconfirmed`, `unbound`, `reissue` |
| `HoldAttempt`, `FinishAttempt` | [Shutdown](../../../../packages/hack-cli/src/native/direct/state.rs) keeps an interrupted start in `starting` through guest shutdown and process retirement. A [retry](../../../../packages/hack-cli/src/native/direct/tests/hooks.rs) must release the original claims without waiting for a frontend that never registered. A changed session, generation or helper list prevents release. | `early-idle`, `missing-owner` |
| `CurrentInputs`, `ResumeLive` | The [authored process owner](../../../../packages/hack-cli/src/compose/lifecycle/hooks/native/authored.rs) requires the current attempt's ready receipt. [Controller tests](../../../../packages/hack-cli/src/native/direct/tests/graph/processes.rs) check that neither a pending receipt nor a vanished singleton can start a VM operation. | `uncommitted`, `prior-run`, `resume-stale` |
| `AfterRollback` | [VM startup cancellation](../../../../packages/runtime-core/src/provider/direct_vmm/settle.rs) waits for the launcher to finish rollback before checking the stack. The [installed terminal test](../../../../packages/hack-cli/tests/direct_project.rs) interrupts a provisional boot and checks both the saved state and the next start. | `race` |
| `SameAttempt`, `NoFalseIdle` | [Startup cleanup](../../../../packages/hack-cli/src/native/direct/owner.rs) keeps the operation lock and runtime identity while it checks the owner and asks for shutdown. [Failure tests](../../../../packages/hack-cli/src/native/direct/tests/cancellation.rs) change the owner, cancel or drop the reply. | `pin`, `boot`, `unknown`, `idle` |
| `SameBoot`, `Retained` | [Status](../../../../packages/hack-cli/src/native/direct/status.rs) checks the boot. The [run mapping](../../../../packages/hack-cli/src/saved/direct.rs) retains the owner on stop and changes the attempt on reopen. | `restart`, `data`, `reopen` |
| `Acknowledged` | The [owner token](../../../../packages/hack-cli/src/saved/direct/lifetime.rs) binds completion to one attempt. The detached owner test exercises a lost parent connection. | `token` |

The positive model has 2,450 distinct states. Each of the 41 controls changes
one decision and must violate its named invariant with the specified evidence.
The handoff models a persistent process and an encrypted host value. A
service named `host` leaves the global value in effect. Otherwise the
dedicated host override wins. A helper claim is held through guest startup.
The epoch comparison represents the operation, session and shutdown
generation together. The [instance model](../shared-helper-instance/Instance.tla)
checks competing clients. The model separates process checks from
content comparison. A missing or replaced session rules out a restart.
Cleanup can still inspect the previous attempt.
It does not model encryption or socket bytes.
The model treats a lock check and a conditional write as one step. It
does not simulate file replacement during a system call, guest processes,
database durability or the image store. Installed tests must check data
across a new boot and verify that shutdown released the worker and sockets.
