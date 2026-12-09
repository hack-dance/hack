# The failure report of a detached native-format start

`OwnerReport.tla` (HACK-3012) bounds what the launcher of a detached
native-format `hack up` (`up -d`, `up --json`) prints for a start that does not
become ready. A background owner runs the start; the launcher waits on the
owner's channel for one message.

Before this change the owner sent its closed error only for a start that
reserved nothing (and for an unanswered route after a confirmed cleanup). A
start that failed after the VM was up, for example because a service's image
was not in the VM or the pool had no capacity for the project's route, exited
without a message. The launcher then printed "startup was not confirmed" and
said that evidence was preserved, also when nothing was kept.

![Owner report state chart](../../../../docs/diagrams/native-owner-report.png)
[SVG](../../../../docs/diagrams/native-owner-report.svg) ·
[Source](../../../../docs/diagrams/native-owner-report.mmd)

The finite model has one start. It fails before the VM is up (nothing started)
or after it (any of the four outcomes, with or without a cause named by the
graph owner), becomes ready, or its owner dies without a message.

| Model action | Source boundary |
| --- | --- |
| `PoolReady` | `nativeDetachedUnitFinished({ kind: "pool-ready" })`, which the launcher prints as `Pool: ready`. Progress only. |
| `Fail` | `serveNativeAuthoredProject` in `src/backends/native-authored-project-start.ts` returns a `NativeAuthoredProjectStartError` with its outcome. The graph owner's exit report (`exitDiagnostic` in `src/backends/native-project-process.ts`) carries the runtime's code, fixed sentence and service; `nativeAuthoredStartCause` in `src/backends/native-authored-start-cause.ts` turns them into the cause line. |
| `Report` | `nativeAuthoredStartFailureExit` in `src/lib/native-authored-command.ts` throws the closed error (`nativeAuthoredStartRefusal`) and leaves the refusal phase open for every outcome; the CLI entry hands the error to `nativeDetachedUpFailure` in `src/lib/native-detached-up.ts`, which sends it as a `prestart-refusal` message. `SendEveryOutcome = FALSE` is the earlier gate. |
| `Die` | The owner is killed, crashes, or fails with an error that is not a closed report: `nativeDetachedUpFailure` sends nothing for it. |
| `Ready` | `nativeDetachedUpReady`. |
| `Receive` | The launcher's message handler in `startNativeDetachedUp`: a validated refusal becomes the same `HackCliError` (code, message, detail) the foreground throws. |
| `Closed` | The launcher's `fail` after the channel closed and the exit grace: `E_STARTUP_INCOMPLETE` with `NATIVE_DETACHED_UNCONFIRMED`. `DrainFirst` is the rule that a pending message is read before the closed channel is acted on. |

| Configuration | Result |
| --- | --- |
| `positive` | 32 distinct states; `TypeOK`, `FailureIsReported`, `UnconfirmedMeansSilent`, `ClaimsOnlyWhatWasKept` and `ReadyMeansReady` hold. |
| `negative` | The earlier gate: a start that failed with outcome `removed`, `unreserved` or `retained` sends nothing, the launcher prints an unconfirmed start, and `FailureIsReported` is violated. |
| `claims-kept` | The earlier text: an unconfirmed start says that evidence was preserved although the owner kept none, and `ClaimsOnlyWhatWasKept` is violated. |
| `no-drain` | A launcher that acts on the closed channel before it reads the pending message: `UnconfirmedMeansSilent` is violated. |
| `reachable` | `NeverNamedCause` is violated: a failed start is printed with its cause. |
| `silent` | `NeverUnconfirmed` is violated: an owner that dies without a message is reported as unconfirmed. |

Regressions: `tests/native-detached-up.test.ts` runs a real owner and launcher
for a start that failed after `Pool: ready` with each of `removed`,
`unreserved` and `retained`, with and without a named cause, in JSON and text,
and for an owner that ends with an error that is not a closed report; the same
tests fail with the earlier gate restored. The existing "detached immediate
exit drains its fixed failure" test covers `DrainFirst`.
`tests/native-authored-start-cause.test.ts` covers the cause line and its
closed shape, `tests/native-authored-command.test.ts` the closed error for
every outcome, and the runtime's `provider::graph::image_not_loaded_tests` the
code and service for an image the VM does not hold.

The model does not cover message loss inside the channel, the launcher's time
limits, cancellation, a detached `restart` (which keeps its own report), a
Compose-format start (see [native-startup-owner](../native-startup-owner/)),
or what the runtime does to arrive at an outcome. It asserts no liveness.
Nothing here ran on a real VM.
