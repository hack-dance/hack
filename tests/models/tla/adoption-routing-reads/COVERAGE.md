# Routed adoption reads model coverage (HACK-2986, HACK-2987)

`RoutingReads.tla` checks the order of reads and effects in a routed adoption
after HACK-2986 removed engine reads from it, and the rollback of a new route
claim when preparation is refused (HACK-2987). One Hack process runs one
command step by step: `hack up` or `hack down` on an adopted routed project, a
leased command (`ps`, `logs`, `exec`, `open`), `hack config adopt --stop`
(preparation, the stop step, publication) or `hack config adopt --rollback`.
A foreign actor may change an engine fact, a local file or the run state of
the containers between any two steps. The proxy follows the run state with a
delay.

A complete read looks at the engine (resources, ingress, container inventory)
and at the local files (project files, the saved generation, the receipt, the
route claims). The read nearest an effect is one step with that effect. A read
listed in `NoEngine` keeps its local part and takes no engine read. An entry
read in `NoEngine` enters a routing proof with the observation the process
already holds.

`ProofShape.tla` opens one routing proof at the level of whole observations
(ingress identity and container inventory, ingress identity alone, the proxy
probe, a route read). It answers two questions that HACK-2986 left for a later
decision; no code follows from it.

## Steps

| Command | Steps (the read that stays complete is in bold; `=` reuses an observation) |
| --- | --- |
| `hack up`, `hack down`, the stop step | `L` files only, lock, **`R1`** + begin, `R2` files only, **`F`** + engine call, settle, **`R3`**, `R4` = `R3`, `W1`, **`R5`** + complete, stage, `R6` = `R5`, `W2`, **`R7`** + commit |
| `ps`, `logs`, `exec`, `open` | `L` files only, lock, **`G1`** + the command, **`G2`** |
| preparation | lock, **`B1`**, `B2` and `B3` files only, **`B4`** + generation folder and route claim, `B5` and `B6` files only, **`B7`** + receipt |
| publication | lock, **`Q0`** + switching, `Q1` = `Q0`, `Wq1`, **`Q2`** + file swap, **`Q3`**, stage, `Wq2`, **`Q4`** + active |
| rollback | lock, **`K0`** + rolling-back, **`K1`** + file restore, **`K2`**, stage, `K3` = `K2`, `Wk1`, **`K4`** + releasing, `K4e` = `K4`, `Wk2`, **`K5`** + release, stage, `K5e` = `K5`, `Wk3`, **`K6`** + rolled-back |

`W` steps are routing windows: the run state and the proxy's routes between
engine observations. `K4e` and `K5e` reuse since HACK-2981.

## Invariants

- `NoUnprovenEffect`: no effect is taken on an engine change no read saw, on
  routes the proxy has not followed, or outside the lock.
- `ReuseRule`: a proof enters only with an observation taken after Hack's last
  engine or file effect, under the same lock.
- `NothingStagedAfterRefusal`: a refused save leaves no staged receipt, and
  nothing is staged outside the lock.
- `HandoffOrder`: the receipt records the handoff before a claim is released;
  the phases, the project files and the claims agree.
- `NoStrandedClaim`: a refused preparation leaves no route claim that no
  receipt names.

`positive` checks `Safe`: `TypeOK` and all five. `ReadsSafe` is `Safe` without
`NoStrandedClaim`: what the order before HACK-2987 holds.

`RollbackAtStore = FALSE` is the order before HACK-2987: a refusal at the
store's read (`B7`) keeps the new route claim.

## Configurations

`RoutingReads`. Each control adds reads to `NoEngine` and limits the foreign
actor to the gap named.

| Configuration | Change from `positive` | Result |
| --- | --- | --- |
| `positive` | the shipped order | no error, 6,245 distinct states |
| `baseline` | the order before HACK-2986 (`NoEngine` = `K4e`, `K5e`, no rollback at `B7`); invariant `ReadsSafe` | no error, 6,224 distinct states |
| `negative` | `F` takes no engine read; change before `R2` | `NoUnprovenEffect`: the engine call runs on the change |
| `u0` | `R1` takes none; change before `L` (`hack up`) | `NoUnprovenEffect`: the pending operation is saved |
| `u0-lease` | `G1` takes none; change before `L` | `NoUnprovenEffect`: the leased command runs |
| `s2` | no `W1` engine read, `R5` takes none; change before `R4` | `NoUnprovenEffect`: the route claim is completed |
| `s3` | no `W2` engine read, `R7` takes none; change before `R6` | `NoUnprovenEffect`: the receipt is committed |
| `p1-generate` | `B4` takes none; change before `B2` | `NoUnprovenEffect`: the generation folder and claim are written |
| `p1-claim` | no rollback at `B7`, as before HACK-2987; change before `B5` | `NoStrandedClaim`: the store's read refuses with the claim held. `B6` could not take no engine read before the rollback at `B7` existed |
| `p1-prepared` | `B7` takes none; change before `B5` | `NoUnprovenEffect`: the receipt is saved `prepared` |
| `q1` | no `Wq1` engine read, `Q2` takes none; change before `Q1` | `NoUnprovenEffect`: the project files are swapped |
| `x2` | no `Wk1` engine read, `K4` takes none; change before `K3` | `NoUnprovenEffect`: the `releasing` handoff is saved |
| `x1-candidate` | `K1` takes none; change before `K1` | `NoUnprovenEffect`: the originals are restored. This cut was proposed and is not taken |
| `no-window` | `W1` is not run | `NoUnprovenEffect`: the claim is completed while the proxy still serves |
| `carry-across-effect` | `R3` takes no engine read | `ReuseRule`: `R4` enters with an observation older than the engine call |
| `carry-across-unlock` | `Q0` takes no engine read | `ReuseRule`: `Q1` enters with nothing read under this lock |
| `keep-staged` | a refusal keeps the staged receipt; change before `R6` | `NothingStagedAfterRefusal` |
| `release-before-handoff` | rollback releases the claims first | `HandoffOrder` |
| `claim-rolled-back` | `adopt` only; changes before `B1` to `B7`; invariant `NoStrandedClaim` | no error, 711 distinct states |
| `stranded-claim` | `adopt` only; change before `B7`; invariant `NoStrandedClaim` | no error, 95 distinct states: the claim is rolled back |
| `stranded-before` | the order before HACK-2987 (`B6` complete, no rollback at `B7`); change before `B7`; invariant `NoStrandedClaim` | violated: the store's read refuses with the claim held and no receipt naming it |
| `done-up`, `done-down`, `done-adopt`, `done-rollback` | invariant `NeverDone` | violated: each command does finish, so the invariants are not vacuous |

`ProofShape`:

| Configuration | Constants | Result |
| --- | --- | --- |
| `shape-read` | the proof inside a complete read | `ShapeSafe`: no error, 53 distinct states |
| `shape-window` | one routing window | `ShapeSafe`: no error, 95 distinct states |
| `t3a` | candidate T3a: no second observation after the probe | `AcceptedSitesOwn`: a container that claims a site during the probe is accepted |
| `t3a-probe` | candidate T3a, invariant `ProbeSafe` | no error, 44 distinct states: the probe stays bound to the ingress |
| `t3b` | candidate T3b: no observation between the two route reads | `ShapeSafe`: no error, 86 distinct states |
| `window-transient`, `t3b-transient` | the foreign container may leave again | `NoBlindRouteRead` is violated with and without the middle observation |
| `shape-accepts` | invariant `NeverAccepted` | violated: a proof does end accepted |

What the two candidates change, as the model sees it. T3b changes no checked
invariant: a foreign container that stays is refused by the last observation
either way, and one that comes and goes between observations is missed either
way; the middle observation only shortens the longest unseen stay. T3a keeps
the probe bound to the ingress and moves the last look at the container
inventory to before the probe, so a container that claims a site during the
probe is accepted by that read.

Witnesses are the violating states, listed in `scripts/lib/tla-runtime-models.ts`.

## The stranded claim (HACK-2987)

Before HACK-2987 a foreign engine change between preparation's last recheck
(`B6`) and the store's read of the new generation (`B7`) was refused with the
new route claim held and no receipt naming it, and a later preparation
stopped on that claim (`stranded-before`). `B6` stayed a complete read only
to keep that gap narrow (`p1-claim`).

Preparation now hands the live attempt of its new claim to the store. The
store rolls the claim back when its read or the receipt save refuses before
the receipt commit, and keeps it once the commit has replaced the receipt.
`B6` reads the files only: `B7` is the complete read that follows, and its
refusal has the same result as a refusal at `B6` had.

## Source mapping

| Model | Source | Regression |
| --- | --- | --- |
| `L` files only | `loadSavedActive` and `readWithObservation` in `native-compose-adoption-generation.ts` | `native-compose-adoption-routing-windows.test.ts`: an engine change before the load is refused by the first locked read (`u0`, `u0-lease`) |
| `R2` files only, `F` complete | the read before the callback and `assertFresh` in the mutation | same file: a change beside the pending save is refused by the runner's complete read (`negative`) |
| `R4` = `R3`, `R6` = `R5` | `confirmRoutingCommit` entering `assertRetainedRouteState` with the read after the effect, then with each exit read | same file: a change after the read that follows the engine effect (`s2`); a change beside the claim's completion (`s3`) |
| `B2`, `B3`, `B5`, `B6` files only; `B4` complete | `assertSourceFresh` and `assertFresh` of `native-compose-adoption-binding.ts`; the rechecks in `prepare` | same file: a change after the baseline read (`p1-generate`); a change after the generation folder exists (`p1-claim`) |
| `B7` complete; `Refuse` at `B7` rolls the claim back | `readInputs` and `save` in the store's `prepare`; `settleRouteAttempt` | same file: a change between the last recheck and the store's read is refused, the claim is rolled back and the same preparation succeeds (`stranded-claim`, `stranded-before`); a refusal after the receipt commit keeps the claim (the model's `B7` is one step and has no such state) |
| `Q1` = `Q0` | `completePublication` entering with the read `publish` took | same file: a change beside the `switching` commit (`q1`) |
| `K3` = `K2`, `K1` complete | `completeRollback` (`proveStoppedAndRestored`) | `native-compose-adoption-routing-reads.test.ts`: a volume change after the read of the restored files (`x2`); a change beside the `rolling-back` commit (`x1-candidate`) |
| `Refuse` discards the staged receipt | `save` | same file: the `releasing` save discards its staged receipt (`keep-staged`) |
| `K4e`, `K5e`, `HandoffOrder` | `assertPublicationRoutingStopped` | same file: the HACK-2981 cases beside the receipt commit and the claim release |
| read counts | every step above | same file: Docker reads per routed command stay within their pinned bounds |

State charts, rendered with Pele:
[up and down](../../../../docs/reference/state-charts/adoption-routing-reads.svg),
[adopt](../../../../docs/reference/state-charts/adoption-routing-reads-adopt.svg),
[rollback](../../../../docs/reference/state-charts/adoption-routing-reads-rollback.svg).

## Not covered

- A second Hack process and a crash followed by recovery. One process holds
  the lock here; `--recover` paths are not modelled. A process killed between
  `B4` and `B7` still leaves the new route claim held with no receipt naming
  it.
- A rollback of the claim that itself fails. `Refuse` always releases the
  claim; in the code a refused rollback keeps it and the caller sees that
  refusal.
- Time: the 60 s routing clock, the operation deadline and the proxy's delay
  as durations. The proxy's delay is only an order of steps.
- A foreign change that is undone before the next read. The engine and the
  local files change once and stay changed; the run state flips once.
- Each engine fact by itself. The engine is one value in `RoutingReads`; which
  facts a routing window reads and which only a complete read does is covered
  by the regressions (they change the volume, which only a complete read
  looks at).
- The file family and the other adoption families: they keep every read.
- The real engine, the real proxy and the filesystem's durability.
