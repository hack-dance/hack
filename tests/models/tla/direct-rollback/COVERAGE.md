# A failed start while another service initializes a volume

If an initializer fails while a database is creating its first files,
powering off the VM can leave a cluster that cannot reopen. The runner
can give the database time to finish without starting more services.

| Step | Source and observation |
| --- | --- |
| `Close`, `Cancel` | [The scheduler](../../../../packages/hack-vmm/src/stack_runner.rs) observes the first failure in `run_dag_start`. Dispatch closes. Only a cold start with a writable mount and timed exec probe can continue checking readiness. An in-place restart owns no disposable VM. |
| `Tick`, `Interrupt`, `Join` | [The fixed deadline](../../../../packages/hack-vmm/src/stack_runner/startup_rollback.rs) bounds the grace and the primary connection's keepalive. The worker can still report a previously issued success when cancellation wins. No late completion releases a dependent. |
| `BeginStop`, `Lose`, `Send` | After joining workers, `stop_ready` uses the original primary session. It checks time, interruption and session availability before each send. The API precedes the database in the stop order even with a completed initializer between them. |
| `Reply`, `Retire` | One attempt per confirmed service. A lost reply ends further use of the connection. The caller returns the first start error even if cleanup failed. The VM guard retains responsibility for teardown. |

TLC 1.7.4 with Java 17, two workers and a 512 MiB heap explores 1,282
states. One tick represents five seconds. The remaining startup budget
is one to four ticks. Readiness gets at most two ticks and all stops
share at most one further tick. A second failure cannot reset either
deadline. Twelve fault controls break admission, dispatch, deadline,
authority, ordering or error preservation. Three reachability checks
require a late success followed by a stop reply, expiry without proof of
readiness, and a lost reply after a late success.

The [agent tests](../../../../packages/hack-vmm/src/stack_runner/tests/startup_rollback.rs)
make an initializer fail between probes. They check the stop signal,
absence of a dependent start, read-only and restart cancellation, and
stop order across an initializer. The deadline test checks a shorter
outer budget.

The model starts at the scheduler's first observed failure. It collapses
the worker join into a result and treats a send as the last preflight
check plus dispatch. A lost connection represents an unusable session.
It omits thread scheduling, RPC duration, simultaneous stop failures,
signal delivery, guest process behavior, disk writes and power loss.
An answer to a stop request does not prove database durability. Check
real retries against the original volume separately.
