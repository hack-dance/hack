------------------------------- MODULE RouteLease -------------------------------
(* The frontend of one routed native-format run and its shared HTTPS lease     *)
(* (HACK-2908). The graph owner has published the route and reported ready    *)
(* (see native-route-publication). The frontend records the lease identity,   *)
(* takes the lease, reports the project ready, and releases the lease only    *)
(* after the run is removed. A frontend lost at any point leaves the record   *)
(* for `hack down`, which releases by identity before it retires the records. *)
(* See tests/models/tla/README.md for the source mapping.                     *)

CONSTANTS RecordBeforeRequest,  \* the identity is durable before the lease request
          LeaseBeforeReady,     \* the project is reported ready only with the lease held
          ReleaseAfterRemoval,  \* the lease is released only once the run is removed
          RetireAfterRelease    \* the frontend's records are retired only after the release

VARIABLES run,        \* "ready" | "removed"
          record,     \* the lease identity file exists
          lease,      \* "none" | "requested" | "held" | "released"
          front,      \* "alive" | "dead"
          announced,  \* the project was reported ready
          retired,    \* the frontend's records are retired
          unsafeReady \* ready was reported without the lease held

vars == <<run, record, lease, front, announced, retired, unsafeReady>>

TypeOK ==
    /\ run \in {"ready", "removed"}
    /\ record \in BOOLEAN
    /\ lease \in {"none", "requested", "held", "released"}
    /\ front \in {"alive", "dead"}
    /\ announced \in BOOLEAN
    /\ retired \in BOOLEAN
    /\ unsafeReady \in BOOLEAN

Init ==
    /\ run = "ready"
    /\ record = FALSE
    /\ lease = "none"
    /\ front = "alive"
    /\ announced = FALSE
    /\ retired = FALSE
    /\ unsafeReady = FALSE

Starting == front = "alive" /\ run = "ready" /\ ~announced /\ ~retired

\* onIntent: admission.httpsLease.record, before the request is delivered.
Record ==
    /\ Starting /\ lease = "none" /\ ~record
    /\ record' = TRUE
    /\ UNCHANGED <<run, lease, front, announced, retired, unsafeReady>>

\* acquireNativeHttpsLease delivers the request to the shared owner.
Request ==
    /\ Starting /\ lease = "none"
    /\ RecordBeforeRequest => record
    /\ lease' = "requested"
    /\ UNCHANGED <<run, record, front, announced, retired, unsafeReady>>

\* The shared owner verified the ready run and admitted the lease.
Grant ==
    /\ lease = "requested" /\ run = "ready"
    /\ lease' = "held"
    /\ UNCHANGED <<run, record, front, announced, retired, unsafeReady>>

\* publishAuthoredReady, after the host answered through the lease.
Announce ==
    /\ Starting
    /\ LeaseBeforeReady => lease = "held"
    /\ announced' = TRUE
    /\ unsafeReady' = (lease # "held")
    /\ UNCHANGED <<run, record, lease, front, retired>>

\* The frontend process is killed; its records and the lease stay.
FrontLost ==
    /\ front = "alive"
    /\ front' = "dead"
    /\ UNCHANGED <<run, record, lease, announced, retired, unsafeReady>>

\* The run is stopped and proven removed, by its frontend or by `hack down`.
Remove ==
    /\ run = "ready"
    /\ run' = "removed"
    /\ UNCHANGED <<record, lease, front, announced, retired, unsafeReady>>

\* releaseAfterCleanup by the live frontend, or recoverNativeHttpsLease by the
\* recorded identity. A dead frontend's lease is reachable only through its record.
Release ==
    /\ lease \in {"requested", "held"}
    /\ ReleaseAfterRemoval => run = "removed"
    /\ front = "alive" \/ record
    /\ lease' = "released"
    /\ UNCHANGED <<run, record, front, announced, retired, unsafeReady>>

\* The record is cleared only after the release is confirmed.
Clear ==
    /\ record /\ lease = "released"
    /\ record' = FALSE
    /\ UNCHANGED <<run, lease, front, announced, retired, unsafeReady>>

\* admission.retire (frontend) or retireAdmission (recovery).
Retire ==
    /\ run = "removed" /\ ~retired
    /\ RetireAfterRelease => lease \in {"none", "released"} /\ ~record
    /\ retired' = TRUE
    /\ UNCHANGED <<run, record, lease, front, announced, unsafeReady>>

Next ==
    \/ Record \/ Request \/ Grant \/ Announce \/ FrontLost
    \/ Remove \/ Release \/ Clear \/ Retire

Spec == Init /\ [][Next]_vars

\* A project reported ready is served through a held lease.
NoReadyWithoutLease == ~unsafeReady

\* The shared owner never loses a lease while its run still exists.
NoReleaseBeforeRemoval == lease = "released" => run = "removed"

\* A lease whose frontend is gone can always be found again by its record.
NoStrandedLease == (front = "dead" /\ lease \in {"requested", "held"}) => record

\* The frontend's records never retire over an unreleased lease.
NoRetireOverLease == retired => lease \in {"none", "released"}

\* Reachability control: a complete settlement exists.
NeverSettled == ~(retired /\ lease = "released" /\ ~record)
=============================================================================
