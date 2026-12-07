# Image references of a native-format start

`ImageResolve.tla` (HACK-3008) bounds the step that a native-format `hack up`
runs before its plan stage when a service names its image by tag or by
repository digest. The native consumer runs content IDs only, so the frontend
resolves each reference to its content ID, pulls an image that the VM does not
have, and hands the result to the planner as image pins.

![Image references state chart](../../../../docs/diagrams/native-image-resolve.png)
[SVG](../../../../docs/diagrams/native-image-resolve.svg) ·
[Source](../../../../docs/diagrams/native-image-resolve.mmd)

The finite model has two references, asked in the order of their text, two
content IDs, a VM that is running or stopped at the start, and any mix of
accepted and refused forms with or without a `pull_policy`.

| Model action | Source boundary |
| --- | --- |
| `StaticCheck` | `nativeAuthoredImageReferences` in `src/lib/native-authored-image-references.ts`: a workload with `pull_policy` and a reference that is not one of the four forms are refused by service, with no runtime request. `resolveImagesForStart` in `src/backends/native-authored-project-start.ts` throws them at stage `images`. |
| `AdmitForms` | `admitNativeAuthoredImages` in `src/backends/native-authored-images.ts`: one `runtime admit-image` per distinct reference. The request is pure in the runtime (no VM, no registry). Every refused form is collected before the refusal is thrown. |
| `StartPool` | `startPoolForStart` in `src/backends/native-authored-project-start.ts`, the step of [native-pool-stop](../native-pool-stop/PoolStop.tla): a running VM is left alone, a stopped one is started, and a VM that cannot start ends the start at stage `runtime-start`. |
| `Ensure` | `resolveNativeAuthoredImages` and `ensureNativeAuthoredImage`: one `runtime ensure-image` per canonical reference, sequentially, in the order of the reference text. The first coded failure is thrown as a named refusal, so no later request is made. |
| `PullsDone`, `Plan` | `resolveImagesForStart` returns the pins; `sourceText` in `src/backends/native-authored-project-run.ts` writes them as `image_pins`; `matchingReview` accepts the planner's review only when its `image_pins_hash` is `nativeAuthoredImagePinsHash` of the same pins. |
| `Serve` | The serving source carries the same pins. The runtime compares the pinned inputs with the expected review (`Prepared::pin_images` in runtime-core's `provider/native_input`) and refuses other pins as `native_input_stale`. |
| `Repin` | Not a step of the frontend, which resolves once per start. It stands for a serving source whose pins differ from the review's, the case the review binding exists for. |

| Configuration | Result |
| --- | --- |
| `positive` | 125 distinct states; `TypeOK`, `FormsBeforeEffects`, `PullsNeedRunningPool`, `StopsAtFirstFailure`, `PlanHasEveryPin`, `RunsWhatWasReviewed` and `RefusedStartsNothing` hold. |
| `negative` | Without the form check before the VM step, a project with a form only the runtime refuses starts the VM or asks for a pull: `FormsBeforeEffects` is violated. |
| `rebound` | 173 distinct states with `Repin` enabled and the review binding kept: every invariant holds, because `Serve` refuses other pins. |
| `unbound` | `Repin` enabled and the binding removed: a start completes with content IDs that were not reviewed, and `RunsWhatWasReviewed` is violated. |
| `keep-pulling` | A failed pull that does not end the step: the next reference is asked for after the failure, and `StopsAtFirstFailure` is violated. |
| `reachable` | `NeverStarted` is violated: a start with two pinned references does complete. |

Regressions: `tests/native-authored-image-references.test.ts` (forms,
`pull_policy`, ordering, the pins hash and its fixed vector),
`tests/native-authored-images.test.ts` (the admit and pull requests, one request
per image, the stop at the first failure, each named refusal, the tag mode),
`tests/native-authored-project-run.test.ts` and
`tests/native-authored-graph-protocol.test.ts` (the source envelope and the
review field), `tests/native-authored-command.test.ts` (the CLI report), and the
runtime's `image_pins_*` and `pinned_tag_and_repository_digest_*` tests. The
pipeline cases in `tests/native-authored-project-start.test.ts` (request order
against a stand-in runtime) run on macOS only.

The model does not cover the registry, the tag lifetime or the image cache
(see [native-image-presence](../native-image-presence/COVERAGE.md) for the
runtime's tag record), credentials, cancellation, time limits, more than two
references, or two starts at once. It asserts no liveness. Nothing here ran on
a real VM or against a real registry.
