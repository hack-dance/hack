------------------------------- MODULE RouteLease -------------------------------
(* The frontend of one routed native-format run and its shared HTTPS lease     *)
(* (HACK-2908). The graph owner has published the route and reported ready    *)
(* (see native-route-publication). The frontend records the lease identity,   *)
(* takes the lease, reports the project ready, and releases the lease only    *)
(* after the run is removed. A frontend lost at any point leaves the record   *)
(* for `hack down`, which releases by identity before it retires the records. *)
(* A live frontend whose release is refused retires its other records and     *)
(* keeps only the lease record; `hack down` (HACK-2959) or the next start     *)
(* then releases by that record, and a refused retry keeps it.                *)
(* The route has one or more hosts (the project host and the alias host       *)
(* `oauth.enabled` derives, HACK-3048). One lease serves every host; the       *)
(* project is reported ready only after each host answered through it.        *)
(* Another instance of the same project (the base, or a branch instance        *)
(* `hack up --branch`, HACK-3048) holds its own lease beside this one, in the   *)
(* same run store. Lease records are keyed by the instance's branch, so the    *)
(* sweeps of `hack down`, of the next start and of the dead-frontend recovery  *)
(* select only this instance's records and never release the other's lease.   *)
(* See COVERAGE.md beside this file for the source mapping.                   *)
EXTENDS Naturals

CONSTANTS Hosts,                \* the hosts of the run's route
          RecordBeforeRequest,  \* the identity is durable before the lease request
          LeaseBeforeReady,     \* the project is reported ready only with the lease held
          AnswerEveryHost,      \* ... and only after every host answered through it
          ReleaseAfterRemoval,  \* the lease is released only once the run is removed
          RetireAfterRelease,   \* the frontend's records are retired only after the release
          KeepRecordOnRefusal,  \* a refused `hack down` release keeps the lease record
          MaxDownRefusals,      \* bound on refused `hack down` releases of one record
          RecordPerInstance     \* lease records are keyed by instance, not by project

ASSUME Hosts # {}

VARIABLES run,        \* "ready" | "removed"
          record,     \* the lease identity file exists
          lease,      \* "none" | "requested" | "held" | "released"
          front,      \* "alive" | "dead"
          announced,  \* the project was reported ready
          retired,    \* the frontend's records are retired
          answered,   \* per host, it answered through the held lease
          unsafeReady,\* ready was reported without the lease held or a host answering
          leaseKept,  \* a refused release left only the lease record behind
          downRefused,\* refused `hack down` releases of that record so far
          via,        \* who released: "none" | "frontend" | "recovery" | "down" | "start"
          other,      \* the other instance's lease: "none" | "held"
          otherLost   \* a sweep of this instance released the other's held lease

vars == <<run, record, lease, front, announced, retired, answered, unsafeReady,
          leaseKept, downRefused, via, other, otherLost>>

\* Unchanged by every step before a release is refused.
leftoverVars == <<leaseKept, downRefused, via>>
otherVars == <<other, otherLost>>

\* A sweep of this instance's records: with records keyed by project it
\* would also find, and release, the other instance's held lease.
Sweep ==
    IF ~RecordPerInstance /\ other = "held"
    THEN other' = "none" /\ otherLost' = TRUE
    ELSE UNCHANGED otherVars

TypeOK ==
    /\ run \in {"ready", "removed"}
    /\ record \in BOOLEAN
    /\ lease \in {"none", "requested", "held", "released"}
    /\ front \in {"alive", "dead"}
    /\ announced \in BOOLEAN
    /\ retired \in BOOLEAN
    /\ answered \in [Hosts -> BOOLEAN]
    /\ unsafeReady \in BOOLEAN
    /\ leaseKept \in BOOLEAN
    /\ downRefused \in 0..MaxDownRefusals
    /\ via \in {"none", "frontend", "recovery", "down", "start"}
    /\ other \in {"none", "held"}
    /\ otherLost \in BOOLEAN

Init ==
    /\ run = "ready"
    /\ record = FALSE
    /\ lease = "none"
    /\ front = "alive"
    /\ announced = FALSE
    /\ retired = FALSE
    /\ answered = [h \in Hosts |-> FALSE]
    /\ unsafeReady = FALSE
    /\ leaseKept = FALSE
    /\ downRefused = 0
    /\ via = "none"
    /\ other = "none"
    /\ otherLost = FALSE

Starting == front = "alive" /\ run = "ready" /\ ~announced /\ ~retired

\* onIntent: admission.httpsLease.record, before the request is delivered.
Record ==
    /\ Starting /\ lease = "none" /\ ~record
    /\ record' = TRUE
    /\ UNCHANGED <<run, lease, front, announced, retired, answered, unsafeReady>>
    /\ UNCHANGED <<leftoverVars, otherVars>>

\* acquireNativeHttpsLease delivers the request to the shared owner.
Request ==
    /\ Starting /\ lease = "none"
    /\ RecordBeforeRequest => record
    /\ lease' = "requested"
    /\ UNCHANGED <<run, record, front, announced, retired, answered, unsafeReady>>
    /\ UNCHANGED <<leftoverVars, otherVars>>

\* The shared owner verified the ready run and admitted the lease.
Grant ==
    /\ lease = "requested" /\ run = "ready"
    /\ lease' = "held"
    /\ UNCHANGED <<run, record, front, announced, retired, answered, unsafeReady>>
    /\ UNCHANGED <<leftoverVars, otherVars>>

AllAnswered == \A h \in Hosts : answered[h]

\* routeHttps.acquire: host h answered through the held lease. The hosts are
\* asked one after another, all under the one lease.
Answer(h) ==
    /\ Starting /\ lease = "held" /\ ~answered[h]
    /\ answered' = [answered EXCEPT ![h] = TRUE]
    /\ UNCHANGED <<run, record, lease, front, announced, retired, unsafeReady>>
    /\ UNCHANGED <<leftoverVars, otherVars>>

\* publishAuthoredReady, after every host answered through the lease.
Announce ==
    /\ Starting
    /\ LeaseBeforeReady =>
           /\ lease = "held"
           /\ IF AnswerEveryHost THEN AllAnswered ELSE \E h \in Hosts : answered[h]
    /\ announced' = TRUE
    /\ unsafeReady' = (lease # "held" \/ ~AllAnswered)
    /\ UNCHANGED <<run, record, lease, front, retired, answered>>
    /\ UNCHANGED <<leftoverVars, otherVars>>

\* The frontend process is killed; its records and the lease stay.
FrontLost ==
    /\ front = "alive"
    /\ front' = "dead"
    /\ UNCHANGED <<run, record, lease, announced, retired, answered, unsafeReady>>
    /\ UNCHANGED <<leftoverVars, otherVars>>

\* The run is stopped and proven removed, by its frontend or by `hack down`.
Remove ==
    /\ run = "ready"
    /\ run' = "removed"
    /\ UNCHANGED <<record, lease, front, announced, retired, answered, unsafeReady>>
    /\ UNCHANGED <<leftoverVars, otherVars>>

\* releaseAfterCleanup by the live frontend, or recoverNativeHttpsLease by the
\* recorded identity in the dead frontend's recovery, both before the records
\* retire. A dead frontend's lease is reachable only through its record.
Release ==
    /\ lease \in {"requested", "held"} /\ ~retired
    /\ ReleaseAfterRemoval => run = "removed"
    /\ front = "alive" \/ record
    /\ lease' = "released"
    /\ via' = IF front = "alive" THEN "frontend" ELSE "recovery"
    /\ IF front = "alive" THEN UNCHANGED otherVars ELSE Sweep
    /\ UNCHANGED <<run, record, front, announced, retired, answered, unsafeReady>>
    /\ UNCHANGED <<leaseKept, downRefused>>

\* The live frontend's release was refused, or outlasted its bound
\* (`beforeRetire`): it retires its other records and keeps the lease record.
KeepLease ==
    /\ front = "alive" /\ run = "removed" /\ ~retired
    /\ lease \in {"requested", "held"} /\ record
    /\ retired' = TRUE
    /\ leaseKept' = TRUE
    /\ UNCHANGED <<run, record, lease, front, announced, answered, unsafeReady>>
    /\ UNCHANGED <<downRefused, via>>
    /\ UNCHANGED otherVars

\* Only a lease record is left of the run: nothing else is retained.
Leftover == retired /\ record /\ lease \in {"requested", "held"}

\* `hack down` with nothing else retained releases the recorded lease
\* (releaseLeftoverLeases, HACK-2959).
DownRelease ==
    /\ Leftover
    /\ ReleaseAfterRemoval => run = "removed"
    /\ lease' = "released"
    /\ via' = "down"
    /\ Sweep
    /\ UNCHANGED <<run, record, front, announced, retired, answered, unsafeReady>>
    /\ UNCHANGED <<leaseKept, downRefused>>

\* That release was refused: the command fails and the record stays, so the
\* same step can be tried again.
DownRefused ==
    /\ Leftover /\ downRefused < MaxDownRefusals
    /\ downRefused' = downRefused + 1
    /\ record' = KeepRecordOnRefusal
    /\ UNCHANGED <<run, lease, front, announced, retired, answered, unsafeReady>>
    /\ UNCHANGED <<leaseKept, via>>
    /\ UNCHANGED otherVars

\* The next start's sweep releases the recorded lease before anything else
\* (releasePendingRouteLeases). Its refusal changes nothing and is a stutter.
StartRelease ==
    /\ Leftover
    /\ ReleaseAfterRemoval => run = "removed"
    /\ lease' = "released"
    /\ via' = "start"
    /\ Sweep
    /\ UNCHANGED <<run, record, front, announced, retired, answered, unsafeReady>>
    /\ UNCHANGED <<leaseKept, downRefused>>

\* The record is cleared only after the release is confirmed.
Clear ==
    /\ record /\ lease = "released"
    /\ record' = FALSE
    /\ UNCHANGED <<run, lease, front, announced, retired, answered, unsafeReady>>
    /\ UNCHANGED <<leftoverVars, otherVars>>

\* admission.retire (frontend) or retireAdmission (recovery).
Retire ==
    /\ run = "removed" /\ ~retired
    /\ RetireAfterRelease => lease \in {"none", "released"} /\ ~record
    /\ retired' = TRUE
    /\ UNCHANGED <<run, record, lease, front, announced, answered, unsafeReady>>
    /\ UNCHANGED <<leftoverVars, otherVars>>

\* The other instance takes and later releases its own lease, recorded under
\* its own instance key; this run's lease and records are not its to touch.
OtherTake ==
    /\ other = "none" /\ ~otherLost
    /\ other' = "held"
    /\ UNCHANGED <<run, record, lease, front, announced, retired, answered, unsafeReady>>
    /\ UNCHANGED <<leftoverVars, otherLost>>

OtherDone ==
    /\ other = "held"
    /\ other' = "none"
    /\ UNCHANGED <<run, record, lease, front, announced, retired, answered, unsafeReady>>
    /\ UNCHANGED <<leftoverVars, otherLost>>

Next ==
    \/ OtherTake \/ OtherDone
    \/ Record \/ Request \/ Grant \/ \E h \in Hosts : Answer(h)
    \/ Announce \/ FrontLost
    \/ Remove \/ Release \/ Clear \/ Retire
    \/ KeepLease \/ DownRelease \/ DownRefused \/ StartRelease

Spec == Init /\ [][Next]_vars

\* A project reported ready is served through a held lease, and every host of
\* its route answered through it.
NoReadyWithoutLease == ~unsafeReady

\* The shared owner never loses a lease while its run still exists.
NoReleaseBeforeRemoval == lease = "released" => run = "removed"

\* A lease whose frontend is gone, or has retired its other records, can
\* always be found again by its record.
NoStrandedLease ==
    (lease \in {"requested", "held"} /\ (front = "dead" \/ retired)) => record

\* The frontend's records retire over an unreleased lease only after a
\* refused release, which keeps the lease record.
NoRetireOverLease == retired => (lease \in {"none", "released"} \/ leaseKept)

\* Only a refused release leaves a lease record behind, and `hack down` or
\* the next start releases only such a record.
LeftoverOnlyAfterRefusal ==
    /\ leaseKept => retired
    /\ via \in {"down", "start"} => leaseKept

\* No sweep of this instance releases the other instance's lease while its
\* run is up.
NoForeignRelease == ~otherLost

\* Reachability control: this project is reported ready through its held
\* lease while the other instance holds its own.
NeverSideBySide == ~(announced /\ ~unsafeReady /\ lease = "held" /\ other = "held")

\* Reachability control: a complete settlement exists.
NeverSettled == ~(retired /\ lease = "released" /\ ~record)

\* Reachability control: after a refused `hack down` kept the record, a later
\* `hack down` releases the lease and the record is cleared.
NeverDownRetry ==
    ~(via = "down" /\ downRefused > 0 /\ lease = "released" /\ ~record)
=============================================================================
