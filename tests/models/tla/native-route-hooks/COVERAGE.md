# A routed native-format run of a project with lifecycle hooks

`RouteHooks.tla` bounds one native-format run that has both lifecycle hooks and
the one served route (HACK-2947). Before that change the hook owner refused
`routes`. The frontend is now a hook owner whose graph owner publishes the
route exactly as a plain graph owner does (`native-route-publication`), and
whose HTTPS lease is the one `native-route-lease` models. This model adds only
what the combination adds: the order of the hooks around the route and the
lease, and who stops a ready run when the frontend or the graph owner is lost.

![Hooks and a route state chart](../../../../docs/diagrams/native-route-hooks.png)
[SVG](../../../../docs/diagrams/native-route-hooks.svg) ·
[Source](../../../../docs/diagrams/native-route-hooks.mmd)

The chart is a review aid, not a checked specification. Its states are
projections of the model's variables:

| Chart state | Model state |
| --- | --- |
| `pending`, `hooked`, `failed` | `upBefore` is `"pending"`, `"ok"` or `"failed"`, `graph = "none"` |
| `published` | `graph = "ready"`, `lease = "none"` |
| `leased` | `graph = "ready"`, `lease = "held"`, `~announced` |
| `serving` | `announced`, `graph = "ready"`, `front = "alive"`, `~downBefore` |
| `orphaned` | `announced`, `graph = "ready"`, `front = "dead"`, `~downBefore` |
| `ownerLost` | `graph = "lost"`, `front = "alive"` |
| `interrupted` | `graph = "lost"`, `front` is `"dead"` or `"exited"` |
| `stopping` | `graph = "ready"`, `downBefore` |
| `removed` | `graph = "removed"`, `lease = "held"`, `~retired` |
| `released` | `graph = "removed"`, `lease = "released"`, `~retired` |
| `settled` | `retired` |

The chart follows a run that reaches ready. `OwnerStop` can also happen before
ready, from `published` or `leased`; the run then goes to `removed` with no
down hook owed, and with no lease to release when none was taken. The chart
joins `UpAfter` and `Announce` in one edge and the frontend's and `hack down`'s
steps of the same kind in one edge each. `front = "unwound"` exists only in
the negative control and has no chart state.

## Properties

| Invariant | Meaning |
| --- | --- |
| `NoPublishAfterFailedHook` | A failed `up.before` starts no graph owner, so no route is published. |
| `NoHookedReadyWithoutLease` | `up.after` and the ready report follow a held lease: the host already answers. |
| `NoReleaseBeforeDownAfter` | The lease is released only after the run is removed and every down hook that began is done. |
| `NoDownHookAfterOwnerLoss` | Once the graph owner was killed, no down hook runs. |
| `NoStrandedRun` | A run that is still up has a live frontend, or an interrupted admission lock by which `hack down` selects it. |
| `NoRetireOverRun` | The run's records retire only over a removed run and a settled lease. |

## Source transitions

| Model action | Guard | Source |
| --- | --- | --- |
| `UpBeforeOk`, `UpBeforeFail` | frontend alive, `up.before` pending | the `up.before` phase of the hook journal in `runPreparedLifecycle`, `src/backends/native-authored-project-start.ts` |
| `FailRetire` | `up.before` failed, no owner | the start's failure at stage `hook-up-before`: the hook owner retires and no serve request is sent |
| `GraphReady` | `HookBeforePublish => upBefore = "ok"` | `graph native frontend-serve` with a version 3 source that carries `publish_route`; Rust `select_frontend` and `compile_frontend_routed` admit the route, and `serve_with_storage_tool` publishes it before the ready line |
| `Acquire` | run ready, no lease | `routeHttps.acquire` in the start's `onReady` (`src/backends/native-authored-route-https.ts`): identity recorded, lease held, host answered |
| `UpAfter`, `Announce` | `LeaseBeforeUpAfter => lease = "held"` | `publishAuthoredReady`, called after `routeHttps.acquire` returned: it runs `up.after`, then publishes ready |
| `DownBefore`, `FrontRemove` | frontend alive, announced | a requested stop: `down.before`, then the owner's cleanup and `confirmRemoved` |
| `OwnerStop` | run ready, no stop in progress | the graph owner stops the run itself after its route publisher exited (`native/foreground.rs`); nobody asked for a down hook |
| `DownAfter` | run removed, `down.before` ran | `ctx.phase("down.after")` after `hookOwner.graphRemoved()` |
| `FrontRelease` | `ReleaseAfterDownAfter => HooksDone` | `routeHttps.release` in the `beforeRetire` of `retireAttempt`, after `hookOwner.retire()` |
| `FrontRetire` | run removed, lease not held, hooks done | `retireAttempt` |
| `OwnerKilled` | announced, run ready, no stop in progress | the graph owner process is killed; it cleans nothing |
| `FrontExit` | `ExitOnOwnerLost`, owner lost | the hook path's `confirmRemoved` refusal: `NativeAuthoredRunNotRemovedError` with a settled owner process and a ready run calls `exitOnOwnerLost` |
| `FrontUnwind` | `~ExitOnOwnerLost` | the behaviour before HACK-2947: the same refusal was rethrown and the admission lock released |
| `FrontLost` | frontend alive, announced, no stop in progress | the frontend process is killed; a hook project's owner keeps serving (`FrontendLoss::Ignore`) |
| `TakeoverDownBefore`, `TakeoverRemove`, `TakeoverDownAfter` | `DownHooksNeedOwner => graph = "ready"` | `selectTakeoverIntent` in `src/backends/native-authored-project-recovery.ts`: `takeoverBefore`, `requestOwnerCleanup`, `takeoverAfter` |
| `RecoverRemove` | owner lost, frontend gone | the dead-owner recovery of `hack down`: the run is stopped by its journal and `store.retireHooks` retires the hook journal without a down hook |
| `DownRelease` | `ReleaseAfterDownAfter => HooksDone` | `releaseHttpsLease` by the recorded identity, before `retireAdmission` |
| `DownRetire` | run removed, lease not held, hooks done | `retireAdmission` |

A project with host processes or host bindings (a version 5 source) still
cannot publish a route: Rust `compile_inputs` refuses it, and `hack up` and
`config validate` name the cause (`NATIVE_ROUTE_HOST_PROCESSES_REASON`). That
refusal happens before any modelled state.

## Configurations

| Configuration | Changes | Expected |
| --- | --- | --- |
| `positive.cfg` | none | 42 distinct states, every invariant holds |
| `negative.cfg` | the frontend unwinds when its graph owner was killed | `NoStrandedRun` fails at `FrontUnwind` |
| `publish-after-failed-hook.cfg` | the owner starts after a failed `up.before` | `NoPublishAfterFailedHook` fails at `GraphReady` |
| `up-after-without-lease.cfg` | `up.after` before the lease | `NoHookedReadyWithoutLease` fails at `UpAfter` |
| `release-before-down-after.cfg` | release before `down.after` | `NoReleaseBeforeDownAfter` fails at `FrontRelease` |
| `down-hook-after-owner-loss.cfg` | `hack down` runs `down.before` with a dead graph owner | `NoDownHookAfterOwnerLoss` fails at `TakeoverDownBefore` |
| `stop-reachable.cfg` | reachability | a stop by the live frontend settles with both down hooks and a released lease |
| `takeover-reachable.cfg` | reachability | a takeover by `hack down` settles the same way |
| `recovery-reachable.cfg` | reachability | after the graph owner was killed and the frontend exited, `hack down` settles with no down hook and a released lease |

## Regressions

- Rust, all platforms: `a_hook_owner_admits_the_supported_route_and_a_host_process_owner_refuses_it`
  (`project/native/tests.rs`) and
  `a_finite_hook_source_selects_and_prepares_the_route_and_a_process_source_refuses_it`
  (`provider/graph/native/selection/tests.rs`).
- `tests/native-authored-project-recovery.test.ts` (all platforms): a takeover
  of a lost routed hook project releases the lease after `down.after`, and a
  refused release keeps the record for the next `hack down`; `down --recover`
  after the graph owner was killed stops the run, runs no down hook and
  releases the lease.
- `tests/native-authored-project-start-lifecycle.test.ts` (all platforms): the
  routed hook fixture compiles to the one served route, its hook sources carry
  the route, and the stand-in owner reports it.
- The same file, macOS only: the lease is taken before `up.after` and released
  after `down.after`; a failed `up.before` starts no owner and asks for no
  lease; a ready hook owner whose graph owner was killed exits as a crash
  would and keeps its hook journal, lease record and admission lock.
- `tests/native-authored-start-admission.test.ts` (all platforms) and, on
  macOS only, `tests/native-authored-command.test.ts` and
  `tests/native-authored-project-start.test.ts`: the refusal of a route beside
  host processes, with its fixed sentence.

## Bounds and assumptions

One run, one route, one frontend loss and one owner kill. Safety only; the
three reachability controls show that each settlement exists, not that it is
always reached.

Not modelled:

- A graph owner or frontend lost before ready. The hook path keeps its earlier
  refusal there, which retains every record.
- A frontend or graph owner lost while a stop is in progress, a failed or
  unknown down hook, and a takeover resumed after a crash (see the takeover's
  own regressions).
- A refused or abandoned lease request or release. `native-route-lease`
  covers them, and a hook owner uses the same lease module.
- The route claim, relay slot and publisher inside the graph owner. They are
  `native-route-publication`'s, and a hook owner runs the same serve loop.
- The shared HTTPS owner exiting under a lost frontend. The graph owner of a
  hook project keeps serving, and nothing watches the lease until `hack down`.
- An ended pool boot, and host processes or host bindings, which cannot have a
  route.

The start lifecycle runs only on macOS. Nothing here ran on a real VM.
