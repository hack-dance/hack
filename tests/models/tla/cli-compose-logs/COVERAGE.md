# Compose Docker log reader

[CliComposeLogs](CliComposeLogs.tla) follows one Docker reader for a
snapshot or follow stream. The [companion model](../cli-compose-companion/COVERAGE.md)
covers lifecycle output and the final drain. The child can exit before, between
or after the two pipe closures. A Docker logging-driver diagnostic can
arrive on stderr after the child exits.

| Property | Implementation and regression | Negative controls |
| --- | --- | --- |
| `Ownership` | [Selection](../../../../packages/hack-cli/src/compose/log_snapshot.rs) can transfer a request before the launch attempt. A failure to [start Docker](../../../../packages/hack-cli/src/host/program.rs) stays with that handler. [Tests](../../../../packages/hack-cli/tests/compose_logs.rs) check the Docker and compatibility markers. | `negative` takes an unsupported selection. `retry` transfers a failed launch. |
| `Complete`, `Deadline` | [The process reader](../../../../packages/hack-cli/src/process.rs) observes exit separately from the two EOFs. Its test writes after exit with the drain deadline already reached. | `no-exit`, `no-stdout` and `no-stderr` omit one observation. `extend` restarts the grace period. |
| `Interrupted` | [The log reader](../../../../packages/hack-cli/src/compose/log_snapshot/reader.rs) drops its owned task on write failure, cancellation or incomplete drain. Tests interrupt active and blocked output and close an idle reader. | `timeout`, `signal` and `closed-reader` write an unwarranted end record. |
| `Fallback`, `ExitCode` | [The reader](../../../../packages/hack-cli/src/compose/log_snapshot/reader.rs) holds a driver diagnostic until the exit status is known. Tests distinguish a service message, forced Compose, a successful read, a nonzero status and disabled logging. | `forced`, `zero` and `no-diagnostic` report a spurious fallback. `ignore` skips a required fallback. `wrong-code` turns a failed read into success. |

TLC 2.19 from TLA+ tools 1.7.4 explored 184 distinct states to depth 8
with one worker and a 512 MiB heap. Each of the fourteen negative controls
produced a counterexample with the expected final-state evidence.

The bound is one launch, one process exit, two pipe closures, one optional
driver diagnostic and one grace period. The model treats a successful
spawn and initial write together. Cancellation represents a signal or
reader loss observed before the final write. Expiry assumes the reader
has returned to polling and still lacks an EOF. This is a safety check.
It gives no scheduling or throughput guarantee. It omits OS delivery,
byte decoding, buffering, output latency, real Docker behavior, live Loki,
lifecycle logs, and concurrent changes to the project or logging policy.
