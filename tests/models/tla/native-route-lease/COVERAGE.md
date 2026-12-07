# The HTTPS lease of a routed native-format run

`RouteLease.tla` bounds the frontend of one routed native-format run and its
shared HTTPS lease (HACK-2908), after the run's graph owner published the route
and reported ready (`native-route-publication`). It also covers what happens
when a release is refused (HACK-2959): the frontend keeps only the lease
record, and `hack down` or the next start releases the lease by that record.
The route has the hosts in `Hosts`: the project host and, with
`oauth.enabled`, the OAuth alias host (HACK-3048). One lease serves all of
them, and the project is reported ready only after each answered through it.
Another instance of the same project, the base or a branch instance started
with `hack up --branch`, holds its own lease beside this one (HACK-3048 slice
2). Its lease records are keyed by its branch, so no sweep of this instance
releases the other's lease.

![Route lease state chart](../../../../docs/diagrams/native-route-lease.png)
[SVG](../../../../docs/diagrams/native-route-lease.svg) ·
[Source](../../../../docs/diagrams/native-route-lease.mmd)

The chart is a review aid, not a checked specification. Its states are
projections of the model's variables:

| Chart state | Model state |
| --- | --- |
| `none`, `recorded` | `lease = "none"`, without and with the record |
| `requested`, `held` | the same values of `lease`, `run = "ready"` |
| `held` (`Answer` self-loop) | `lease = "held"`, one more host answered |
| `announced` | `lease = "held"`, every host answered, and `announced` |
| `removed` | `run = "removed"`, lease requested or held, `~retired` |
| `released`, `cleared` | `lease = "released"`, with and without the record, `~retired` |
| `kept` | `Leftover`: `retired`, `record`, lease requested or held |
| `swept` | `retired`, `record`, `lease = "released"` |
| `settled` | `retired`, `lease = "released"`, `~record` |

The chart follows a run that requested a lease. `FrontLost` can happen in any
state and changes only `front`, so it has no edge of its own. `OtherTake` and
`OtherDone` change only the other instance's lease, so they have none either:
the other instance follows the same chart with its own lease.

## Properties

| Invariant | Meaning |
| --- | --- |
| `NoReadyWithoutLease` | A project reported ready is served through a held lease, and every host of its route answered through it. |
| `NoReleaseBeforeRemoval` | The shared owner never loses a lease while its run still exists. |
| `NoStrandedLease` | A lease that is still out, whose frontend is dead or has retired its other records, is always found again by its record. |
| `NoRetireOverLease` | The frontend's records retire over an unreleased lease only after a refused release, which keeps the lease record. |
| `LeftoverOnlyAfterRefusal` | Only a refused release leaves a lease record behind, and `hack down` or the next start releases only such a record. |
| `NoForeignRelease` | No sweep of this instance (`hack down`, the next start, the dead-frontend recovery) releases the other instance's lease while its run is up. |

## Source transitions

| Model action | Guard | Source |
| --- | --- | --- |
| `Record` | starting, no lease, no record | `admission.httpsLease.record`, called from the lease request's `onIntent` in `src/backends/native-authored-route-https.ts` |
| `Request` | `RecordBeforeRequest => record` | `acquireNativeHttpsLease` delivering the request |
| `Grant` | lease requested, run ready | the shared owner admitting the lease after `verifyNativeHttpsLeaseGraph` saw the ready run through `graph native inspect` |
| `Answer(h)` | starting, lease held, `h` not answered yet | `routeHttps.acquire` asks each host of `route.hostnames` in turn through the held lease (`answers`) |
| `Announce` | `LeaseBeforeReady => lease = "held"` and (`AnswerEveryHost`) every host answered | `publishAuthoredReady`, called only after `routeHttps.acquire` returned with every host answering |
| `FrontLost` | frontend alive | the frontend process is killed |
| `Remove` | run ready | the run proven removed (`confirmRemoved`, or the recovery's `inspect`) |
| `Release` | lease out, `~retired`, run removed, frontend alive or record | `releaseAfterCleanup` in the frontend's `beforeRetire`, or `recoverNativeHttpsLease` by the recorded identity in `src/backends/native-authored-project-recovery.ts` |
| `KeepLease` | frontend alive, run removed, `~retired`, lease out, record | the frontend's `beforeRetire` in `src/backends/native-authored-project-start.ts`: `routeHttps.release` was refused or outlasted its bound, so the other records retire and the lease record stays |
| `DownRelease` | `Leftover` | `releaseLeftoverLeases` in `src/lib/native-authored-command.ts`: `hack down` with nothing else retained runs `releasePendingRouteLeases` under the project's admission |
| `DownRefused` | `Leftover`, fewer than `MaxDownRefusals` refusals | the same step refused: `NativeAuthoredLeaseReleaseRefusedError`, the command fails and the record is kept |
| `StartRelease` | `Leftover` | `releasePendingRouteLeases` at the `route-lease` stage of the next start |
| `Clear` | record, lease released | the record's removal after the release is confirmed |
| `Retire` | run removed, `~retired`, `RetireAfterRelease => lease none or released, no record` | `admission.retire`, or the recovery's `retireAdmission` |
| `OtherTake`, `OtherDone` | the other instance has no lease, or holds one | the other instance's own start and stop: the same steps under its own run, recorded under its own branch key |
| `Sweep` (in `Release` by the recovery, `DownRelease`, `StartRelease`) | `~RecordPerInstance` and the other's lease held | `httpsLeasePath` in `src/backends/native-authored-project-run.ts` names each record `<branch key>.<run>.https-lease.json`, and `pending()` lists only this instance's; with records keyed by project the sweep would find the other's too |

`Leftover` is `retired /\ record /\ lease \in {"requested", "held"}`. In the
source it is `nativeAuthoredProjectNothingToRecover` together with
`nativeAuthoredLeaseRecordsPending`: nothing of the run is retained except its
lease record.

## Configurations

| Configuration | Changes | Expected |
| --- | --- | --- |
| `positive.cfg` | none | 470 distinct states, every invariant holds |
| `negative.cfg` | the request may precede the record | `NoStrandedLease` fails at `FrontLost` |
| `ready-without-lease.cfg` | ready without the lease | `NoReadyWithoutLease` fails at `Announce` |
| `one-host-answered.cfg` | ready once one host answered (`AnswerEveryHost = FALSE`) | `NoReadyWithoutLease` fails at `Announce` with one host unanswered |
| `release-before-removal.cfg` | release before removal | `NoReleaseBeforeRemoval` fails at `Release` |
| `retire-over-lease.cfg` | records retire without a release attempt | `NoRetireOverLease` fails at `Retire` |
| `refused-down-drops-record.cfg` | a refused `hack down` drops the record | `NoStrandedLease` fails at `DownRefused` |
| `settlement-reachable.cfg` | reachability | a complete settlement is reached |
| `down-retry-reachable.cfg` | reachability | after a refused `hack down` kept the record, a later `hack down` releases the lease and the record is cleared |
| `project-keyed-record.cfg` | lease records keyed by project (`RecordPerInstance = FALSE`) | `NoForeignRelease` fails at a sweep of this instance |
| `side-by-side-reachable.cfg` | reachability | this instance is reported ready through its held lease while the other instance holds its own |

## Regressions

- `tests/native-authored-route-https.test.ts` (all platforms): the lease module
  records before the request, releases only after removal and clears only
  then; `releasePendingRouteLeases` releases each recorded lease, clears it
  only after the release, and at a refusal keeps the record and stops. The
  same file covers the wait between the grant and ready (HACK-2946): one
  request for a serving project, a bounded wait otherwise, and a failure that
  names the route, the port and what the last request showed, with the lease
  kept for the release. With two hosts (HACK-3048): one lease, ready only after
  both answered, and an alias host that never answers fails the start, is
  named, and the one lease is still released.
- `tests/native-authored-project-run.test.ts` (all platforms): the lease record
  store, written once and cleared only on request.
- `tests/native-authored-command.test.ts` (macOS only): `hack down` with
  nothing else retained releases a recorded lease, and a refused release fails
  the command with the fixed text.
- `tests/native-https-owner.test.ts`: the shared owner's verification and
  recovery by identity, with fake runtimes.
- `tests/native-authored-project-start-lifecycle.test.ts`: a branch instance of
  the routed fixture compiles to its branch-qualified hosts and its stand-in
  owner reports them (all platforms); on macOS only, a branch instance's start
  verifies its own host under its own lease and releases it at the stop.

No regression drives the frontend's `beforeRetire` through a refused release
end to end; the lease module's refusal and the record store are tested
separately.

## Bounds and assumptions

One run, one lease, two hosts (`Hosts = {"project", "alias"}`), one other
instance with one lease of its own, one frontend that can be lost once, and at most two refused `hack down` releases
(`MaxDownRefusals = 2`). Safety only: the model
does not claim that a release is eventually admitted. A refusal is a free
choice of the model; its causes (a stopped runtime, a stalled shared owner, a
spent budget) are not modelled.

Not modelled:

- A refused sweep of the next start, and a refused release in a dead
  frontend's recovery. Both change no modelled state: the record and every
  other record stay, and the command can be run again.
- A record whose request was never delivered. The source recovers the intent
  and clears the record; the model leaves that state without a step.
- A recorded lease whose run the runtime no longer keeps, which the sweep
  drops without a release (`runtimeForgotRun`).
- A pool boot that ended under the run. The release then archives the earlier
  boot's shared owner, and the runtime's archive proves a native-format run
  from its own `removed` journal (`verify_removed_ended_boot`).
- The shared owner's own lifetime and other projects' leases (see
  `shared-https-lifetime`).
- What the host check between the grant and ready (HACK-2946) reports. Each
  host's answer is `Answer`; a wait that ends without one is `Remove` from
  `held` with no `Announce`, followed by the usual `Release`, `Clear` and
  `Retire`.
- The other instance's own lease lifecycle: it is this model with the roles
  swapped, so it is one free step each way. More than two instances.
- The hosts of each instance: which hosts a lease answers for is the
  publication registry's, checked in `native-route-publication`.

The lifecycle wiring runs only on macOS. Nothing here ran on a real VM.
