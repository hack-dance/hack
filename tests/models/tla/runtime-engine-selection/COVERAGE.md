# Runtime engine selection and pre-start Compose fallback

`RuntimeEngineSelection.tla` checks Hack v5 default engine resolution on Apple Silicon macOS, running-Compose protection across `up`, `down`, `restart`, and `status`, existing-native-state protection, and pre-start-only Compose fallback when the native engine cannot run a project.

- **Checker:** TLC 2.19 (`tla2tools.jar` 1.7.4, SHA-256 `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`), OpenJDK 17, 2 workers, 512 MiB heap.
- **Statechart:** [runtime-engine-selection.svg](../../../../docs/diagrams/runtime-engine-selection.svg) ([source](../../../../docs/diagrams/runtime-engine-selection.mmd)).
- **Positive run:** 1,812 distinct states (1,956 generated, 576 initial states, max depth 4), no errors.

## Controls

| Config | Bug injected | Invariant violated | Witness fields |
| --- | --- | --- | --- |
| `positive.cfg` | none | none (1,812 distinct states) | — |
| `negative.cfg` | `AllowExplicitFallback = TRUE` | `ExplicitPinNeverOverridden` | `explicitPin = "explicit_native"`, `engine = "compose"`, `fellBack = TRUE`, `phase = "done_compose"` |
| `partial-start-fallback.cfg` | `AllowPartialStartFallback = TRUE` | `NoFallbackAfterPartialStart` | `nativeStarted = TRUE`, `fellBack = TRUE`, `engine = "compose"`, `phase = "done_compose"` |
| `existing-native-fallback.cfg` | `AllowExistingNativeFallback = TRUE` | `NoFallbackWithExistingNativeState` | `nativeStatePresent = TRUE`, `fellBack = TRUE`, `engine = "compose"`, `phase = "done_compose"` |
| `mid-flight-compose-switch.cfg` | `SkipRunningComposeGuard = TRUE` | `NoMidFlightComposeSwitch` | `explicitPin = "none"`, `composeRunning = TRUE`, `engine = "native"`, `source = "default_native"`, `dispatchedNative = TRUE` |
| `non-arm64-default.cfg` | `DefaultNativeOffArm64 = TRUE` | `DefaultNativeRequiresEligibility` | `explicitPin = "none"`, `isArm64Mac = FALSE`, `engine = "native"`, `source = "default_native"` |
| `missing-bundle-default.cfg` | `DefaultNativeWithoutBundle = TRUE` | `DefaultNativeRequiresEligibility` | `explicitPin = "none"`, `bundledRuntime = FALSE`, `engine = "native"`, `source = "default_native"` |
| `unreachable-docker-fallback.cfg` | `FallbackWithoutDocker = TRUE` | `FallbackRequiresReachableDocker` | `dockerReachable = FALSE`, `fellBack = TRUE`, `engine = "compose"`, `phase = "done_compose"` |

## Source mapping

| Model action | Source boundary | Regressions |
| --- | --- | --- |
| `ResolveEngine` | `selectRuntimeEngine` (`src/lib/runtime-engine.ts`) + `detectNativeDefaultAvailability` (`src/lib/native-runtime-availability.ts`) | `tests/runtime-engine.test.ts`, `tests/version-report.test.ts` |
| `ProtectRunningCompose` | `observeProtectedComposeTarget` (`src/commands/project.ts`, combining `observeRunningComposeProject` with `selectOwnedInstanceContainers`, `isInstanceContainerActive`, and `assertDockerLaunchEngine` daemon-identity verification) + `decideRunningComposeProtection` (`src/lib/runtime-engine-fallback.ts`, emitting `compose_project_running` or `compose_launch_unverified`), wired via `withRunningComposeProtection` / `resolveTargetComposeProjectReadOnly` into `handleUp`, `handleDownSelected`, `handleRestart`, `handlePsSelected`, `handleRun`, `handleExec`, `handleLogs`, `handleOpen` (`src/commands/project.ts`) and `handleStatus` (`src/commands/projects.ts`) | `tests/runtime-engine-fallback.test.ts`, `tests/projects-observe.test.ts` |
| `PrestartNativeRefusal` / `FallbackToCompose` / `RefusePrestart` | `isPrestartNativeProjectUnsupported` + `decideNativeRefusalFallback` (`src/lib/runtime-engine-fallback.ts`), `resolveFreshComposeUpTransportReadOnly` + `hasExistingNativeProjectState` + `checkDefaultNativeComposeFileFallback` + `runNativeUpWithDefaultFallback` (`src/commands/project.ts`), `hasExistingAuthoredNativeState` (`src/lib/native-compose-command.ts`), detached relay (`src/lib/native-detached-up.ts`) | `tests/runtime-engine-fallback.test.ts` |
| `StartNativePartialFail` / `RefusePartialStart` | Only `E_NATIVE_PROJECT_UNSUPPORTED` with proven pre-start refusal (`outcome === "not-started"` at a pre-hook stage or static Compose-file feature check) and no existing native run state admits fallback; post-hook, runtime, and partial-start errors always refuse | `tests/runtime-engine-fallback.test.ts` |

## Bounds and omissions

- Bounds: one CLI invocation (`up`, `down`, `restart`, or `status`), one host eligibility pair (`isArm64Mac`, `bundledRuntime`), one explicit-pin class (`none`, `explicit_native`, `explicit_compose`), one ideal running-Compose observation (`composeRunning => dockerReachable`), one existing-native-state flag (`nativeStatePresent`), one static native-support flag, and one Docker reachability flag.
- Omissions: failed, timed-out, or wrong-daemon Docker observations (excluded by the ideal `composeRunning => dockerReachable` assumption and instead enforced by `observeProtectedComposeTarget` + `observeRunningComposeProject` + `selectOwnedInstanceContainers` + `assertDockerLaunchEngine` + `createProjectDockerExec` + `resolveComposeCommandTarget` + `resolveFreshComposeUpTransportReadOnly` + CLI tests), `HACK_NATIVE_BINARY` dev override (checked separately in `tests/runtime-engine.test.ts`), TOCTOU races between `observeProtectedComposeTarget` and Compose/native dispatch (including an adversarial same-endpoint daemon swap strictly inside a non-mutating warm-reused `compose up` under configured `runtime.engine = "compose"` that reverts before readiness, which is observationally identical to a same-daemon no-op over the Docker CLI), Compose startup failures after handoff, multi-project concurrent `up`/`down`, and real Apple Silicon VM execution (which remains a real-VM Mac gate).
