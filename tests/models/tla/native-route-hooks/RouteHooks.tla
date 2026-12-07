------------------------------- MODULE RouteHooks -------------------------------
(* One routed native-format run of a project with lifecycle hooks (HACK-2947). *)
(* The frontend is a hook owner: it runs up.before, starts the graph owner,    *)
(* which publishes the route before it reports ready (see                      *)
(* native-route-publication), takes the shared HTTPS lease (see                *)
(* native-route-lease), runs up.after and reports ready. A stop runs           *)
(* down.before, removes the run, runs down.after and only then releases the    *)
(* lease and retires. A frontend killed after ready leaves its graph owner     *)
(* serving; `hack down` takes the stop over with the same order. A graph owner *)
(* killed after ready leaves the run up: the frontend ends as a crash would,   *)
(* so `hack down` selects the run by its interrupted admission lock, removes   *)
(* it without a down hook and releases the lease.                              *)
(* See COVERAGE.md beside this file for the source mapping.                    *)

CONSTANTS HookBeforePublish,    \* the graph owner starts only after up.before succeeded
          LeaseBeforeUpAfter,   \* up.after and ready follow the held lease
          ReleaseAfterDownAfter,\* the lease is released only after down.after
          DownHooksNeedOwner,   \* `hack down` runs down hooks only with a live graph owner
          ExitOnOwnerLost       \* a frontend whose graph owner was killed ends as a crash would

VARIABLES upBefore,   \* "pending" | "ok" | "failed"
          graph,      \* "none" | "ready" (route published) | "lost" (owner killed, run up) | "removed"
          lease,      \* "none" | "held" | "released"
          upAfter,    \* up.after completed
          announced,  \* the project was reported ready
          downBefore, \* down.before completed
          downAfter,  \* down.after completed
          front,      \* "alive" | "dead" (killed) | "exited" (ended as a crash would) | "unwound"
          ownerLost,  \* the graph owner was killed while the run was up
          retired,    \* the hook journal and the run's records are retired
          via         \* who removed the run: "none" | "frontend" | "owner" | "takeover" | "recovery"

vars == <<upBefore, graph, lease, upAfter, announced, downBefore, downAfter,
          front, ownerLost, retired, via>>

TypeOK ==
    /\ upBefore \in {"pending", "ok", "failed"}
    /\ graph \in {"none", "ready", "lost", "removed"}
    /\ lease \in {"none", "held", "released"}
    /\ upAfter \in BOOLEAN
    /\ announced \in BOOLEAN
    /\ downBefore \in BOOLEAN
    /\ downAfter \in BOOLEAN
    /\ front \in {"alive", "dead", "exited", "unwound"}
    /\ ownerLost \in BOOLEAN
    /\ retired \in BOOLEAN
    /\ via \in {"none", "frontend", "owner", "takeover", "recovery"}

Init ==
    /\ upBefore = "pending"
    /\ graph = "none"
    /\ lease = "none"
    /\ upAfter = FALSE
    /\ announced = FALSE
    /\ downBefore = FALSE
    /\ downAfter = FALSE
    /\ front = "alive"
    /\ ownerLost = FALSE
    /\ retired = FALSE
    /\ via = "none"

\* The frontend holds the admission lock and acts.
Live == front = "alive" /\ ~retired

\* The frontend is gone with its admission lock interrupted: `hack down`
\* selects the run. An unwound frontend released the lock instead.
Selected == front \in {"dead", "exited"} /\ ~retired

\* Every down hook that began has completed.
HooksDone == downBefore => downAfter

\* The up.before phase of the hook journal.
UpBeforeOk ==
    /\ Live /\ upBefore = "pending"
    /\ upBefore' = "ok"
    /\ UNCHANGED <<graph, lease, upAfter, announced, downBefore, downAfter,
                   front, ownerLost, retired, via>>

UpBeforeFail ==
    /\ Live /\ upBefore = "pending"
    /\ upBefore' = "failed"
    /\ UNCHANGED <<graph, lease, upAfter, announced, downBefore, downAfter,
                   front, ownerLost, retired, via>>

\* A failed up.before: the hook owner retires and nothing was started.
FailRetire ==
    /\ Live /\ upBefore = "failed" /\ graph = "none"
    /\ retired' = TRUE
    /\ UNCHANGED <<upBefore, graph, lease, upAfter, announced, downBefore,
                   downAfter, front, ownerLost, via>>

\* `frontend-serve`: the owner starts the run, publishes the route and writes
\* its ready line.
GraphReady ==
    /\ Live /\ graph = "none" /\ upBefore # "pending"
    /\ HookBeforePublish => upBefore = "ok"
    /\ graph' = "ready"
    /\ UNCHANGED <<upBefore, lease, upAfter, announced, downBefore, downAfter,
                   front, ownerLost, retired, via>>

\* routeHttps.acquire: the identity is recorded, the lease held, the host answers.
Acquire ==
    /\ Live /\ graph = "ready" /\ lease = "none" /\ ~announced
    /\ lease' = "held"
    /\ UNCHANGED <<upBefore, graph, upAfter, announced, downBefore, downAfter,
                   front, ownerLost, retired, via>>

\* publishAuthoredReady runs up.after, then publishes ready.
UpAfter ==
    /\ Live /\ graph = "ready" /\ ~upAfter /\ ~announced
    /\ LeaseBeforeUpAfter => lease = "held"
    /\ upAfter' = TRUE
    /\ UNCHANGED <<upBefore, graph, lease, announced, downBefore, downAfter,
                   front, ownerLost, retired, via>>

Announce ==
    /\ Live /\ graph = "ready" /\ upAfter /\ ~announced
    /\ announced' = TRUE
    /\ UNCHANGED <<upBefore, graph, lease, upAfter, downBefore, downAfter,
                   front, ownerLost, retired, via>>

\* A requested stop of the live frontend (`hack down`, a cancel, a lost
\* shared HTTPS owner): down.before, the owner's cleanup, down.after.
DownBefore ==
    /\ Live /\ announced /\ graph = "ready" /\ ~downBefore
    /\ downBefore' = TRUE
    /\ UNCHANGED <<upBefore, graph, lease, upAfter, announced, downAfter,
                   front, ownerLost, retired, via>>

FrontRemove ==
    /\ Live /\ graph = "ready" /\ downBefore
    /\ graph' = "removed"
    /\ via' = "frontend"
    /\ UNCHANGED <<upBefore, lease, upAfter, announced, downBefore, downAfter,
                   front, ownerLost, retired>>

\* The owner stops the run on its own account (its route publisher exited):
\* no down hook was asked for, and none runs.
OwnerStop ==
    /\ ~retired /\ front \in {"alive", "dead"}
    /\ graph = "ready" /\ ~downBefore
    /\ graph' = "removed"
    /\ via' = "owner"
    /\ UNCHANGED <<upBefore, lease, upAfter, announced, downBefore, downAfter,
                   front, ownerLost, retired>>

DownAfter ==
    /\ Live /\ graph = "removed" /\ downBefore /\ ~downAfter
    /\ downAfter' = TRUE
    /\ UNCHANGED <<upBefore, graph, lease, upAfter, announced, downBefore,
                   front, ownerLost, retired, via>>

\* beforeRetire of retireAttempt: the hooks are known complete, the hook
\* journal retired, the run proven removed.
FrontRelease ==
    /\ Live /\ graph = "removed" /\ lease = "held"
    /\ ReleaseAfterDownAfter => HooksDone
    /\ lease' = "released"
    /\ UNCHANGED <<upBefore, graph, upAfter, announced, downBefore, downAfter,
                   front, ownerLost, retired, via>>

FrontRetire ==
    /\ Live /\ graph = "removed" /\ lease # "held" /\ HooksDone
    /\ retired' = TRUE
    /\ UNCHANGED <<upBefore, graph, lease, upAfter, announced, downBefore,
                   downAfter, front, ownerLost, via>>

\* The graph owner of the ready run is killed. It stops nothing: the run, its
\* route claim, its relay slot and its publisher stay.
OwnerKilled ==
    /\ ~retired /\ announced /\ graph = "ready" /\ ~downBefore
    /\ graph' = "lost"
    /\ ownerLost' = TRUE
    /\ UNCHANGED <<upBefore, lease, upAfter, announced, downBefore, downAfter,
                   front, retired, via>>

\* exitOnOwnerLost: the owner's process settled and a fresh inspection says
\* the run is not removed. The frontend keeps every record and its lock.
FrontExit ==
    /\ Live /\ graph = "lost" /\ ExitOnOwnerLost
    /\ front' = "exited"
    /\ UNCHANGED <<upBefore, graph, lease, upAfter, announced, downBefore,
                   downAfter, ownerLost, retired, via>>

\* Before HACK-2947 the hook path returned its "retained" refusal instead,
\* which released the admission lock.
FrontUnwind ==
    /\ Live /\ graph = "lost" /\ ~ExitOnOwnerLost
    /\ front' = "unwound"
    /\ UNCHANGED <<upBefore, graph, lease, upAfter, announced, downBefore,
                   downAfter, ownerLost, retired, via>>

\* The frontend process is killed. A hook project's owner keeps serving.
FrontLost ==
    /\ Live /\ announced /\ graph \in {"ready", "lost"} /\ ~downBefore
    /\ front' = "dead"
    /\ UNCHANGED <<upBefore, graph, lease, upAfter, announced, downBefore,
                   downAfter, ownerLost, retired, via>>

\* `hack down` takes over a lost frontend's stop while the graph owner lives.
TakeoverDownBefore ==
    /\ Selected /\ graph \in {"ready", "lost"} /\ ~downBefore
    /\ DownHooksNeedOwner => graph = "ready"
    /\ downBefore' = TRUE
    /\ UNCHANGED <<upBefore, graph, lease, upAfter, announced, downAfter,
                   front, ownerLost, retired, via>>

TakeoverRemove ==
    /\ Selected /\ graph = "ready" /\ downBefore
    /\ graph' = "removed"
    /\ via' = "takeover"
    /\ UNCHANGED <<upBefore, lease, upAfter, announced, downBefore, downAfter,
                   front, ownerLost, retired>>

TakeoverDownAfter ==
    /\ Selected /\ graph = "removed" /\ downBefore /\ ~downAfter
    /\ downAfter' = TRUE
    /\ UNCHANGED <<upBefore, graph, lease, upAfter, announced, downBefore,
                   front, ownerLost, retired, via>>

\* The dead-owner recovery: the run is stopped by its journal, with its route
\* publication, relay and slot, and no down hook runs.
RecoverRemove ==
    /\ Selected /\ graph = "lost"
    /\ graph' = "removed"
    /\ via' = "recovery"
    /\ UNCHANGED <<upBefore, lease, upAfter, announced, downBefore, downAfter,
                   front, ownerLost, retired>>

\* releaseHttpsLease in the recovery's common retirement, by the recorded identity.
DownRelease ==
    /\ Selected /\ graph = "removed" /\ lease = "held"
    /\ ReleaseAfterDownAfter => HooksDone
    /\ lease' = "released"
    /\ UNCHANGED <<upBefore, graph, upAfter, announced, downBefore, downAfter,
                   front, ownerLost, retired, via>>

DownRetire ==
    /\ Selected /\ graph = "removed" /\ lease # "held" /\ HooksDone
    /\ retired' = TRUE
    /\ UNCHANGED <<upBefore, graph, lease, upAfter, announced, downBefore,
                   downAfter, front, ownerLost, via>>

Next ==
    \/ UpBeforeOk \/ UpBeforeFail \/ FailRetire \/ GraphReady
    \/ Acquire \/ UpAfter \/ Announce
    \/ DownBefore \/ FrontRemove \/ OwnerStop \/ DownAfter
    \/ FrontRelease \/ FrontRetire
    \/ OwnerKilled \/ FrontExit \/ FrontUnwind \/ FrontLost
    \/ TakeoverDownBefore \/ TakeoverRemove \/ TakeoverDownAfter
    \/ RecoverRemove \/ DownRelease \/ DownRetire

Spec == Init /\ [][Next]_vars

\* A failed up.before publishes nothing: no owner starts, so no route exists.
NoPublishAfterFailedHook == graph # "none" => upBefore = "ok"

\* up.after and the ready report see a host that already answers.
NoHookedReadyWithoutLease == (upAfter \/ announced) => lease # "none"

\* The lease outlives the run and every down hook that began.
NoReleaseBeforeDownAfter ==
    lease = "released" => (graph = "removed" /\ HooksDone)

\* Once the graph owner was killed, no down hook runs.
NoDownHookAfterOwnerLoss == ownerLost => (~downBefore /\ ~downAfter)

\* A run that is still up has a live frontend, or an interrupted admission
\* lock by which `hack down` selects it.
NoStrandedRun ==
    graph \in {"ready", "lost"} => (~retired /\ front # "unwound")

\* The records retire only over a removed run and a settled lease.
NoRetireOverRun ==
    retired => (graph \in {"none", "removed"} /\ lease # "held")

\* Reachability controls: each complete settlement exists.
NeverStopSettled ==
    ~(retired /\ via = "frontend" /\ lease = "released" /\ downAfter)

NeverTakeoverSettled ==
    ~(retired /\ via = "takeover" /\ lease = "released" /\ downAfter)

NeverRecoverySettled ==
    ~(retired /\ via = "recovery" /\ lease = "released" /\ front = "exited")
=============================================================================
