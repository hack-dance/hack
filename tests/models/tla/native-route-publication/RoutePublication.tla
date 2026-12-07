---------------------------- MODULE RoutePublication ----------------------------
(* One native-format run with one HTTP route, its foreground owner and the     *)
(* run's cleanup (HACK-2908). The route has one or more hosts: the project     *)
(* host, and the alias host `oauth.enabled` derives (HACK-3048). One publisher *)
(* claims every host under one reservation and one relay slot. The owner       *)
(* reports ready only after it observed the publication of every host; the    *)
(* run's cleanup retires the host publications, the guest relay and the       *)
(* bridge slot before any container stops, for the owner and for the           *)
(* dead-owner recovery alike. See tests/models/tla/README.md for the mapping.  *)
EXTENDS Naturals

CONSTANTS Hosts,                \* the hosts of the run's route
          PublishBeforeReady,   \* the ready line waits for an observed publication
          ObserveEveryHost,     \* ... of every host, not only of one of them
          ReleaseBeforeStop,    \* cleanup releases the route before containers stop
          BindExitBeforeCleanup \* an exited publisher is bound to its journal entry first

ASSUME Hosts # {}

VARIABLES graph,      \* "preparing" | "ready" | "stopped"
          slot,       \* "free" | "reserved" | "relaying"
          claim,      \* per host, its publication: "none" | "launched" | "observed"
          child,      \* publisher process: "none" | "live" | "exited" | "reaped"
          proof,      \* the exit of an early-exited publisher is bound to the journal
          earlyExit,  \* the publisher exited on its own before cleanup began
          reported,   \* the owner wrote its ready line
          owner,      \* "alive" | "dead"
          cleanup,    \* "idle" | "started" | "released" | "stopped"
          unsafeReady \* the ready line was written before every host was observed

vars == <<graph, slot, claim, child, proof, earlyExit, reported, owner, cleanup,
          unsafeReady>>

Claims == {"none", "launched", "observed"}

TypeOK ==
    /\ graph \in {"preparing", "ready", "stopped"}
    /\ slot \in {"free", "reserved", "relaying"}
    /\ claim \in [Hosts -> Claims]
    /\ child \in {"none", "live", "exited", "reaped"}
    /\ proof \in BOOLEAN
    /\ earlyExit \in BOOLEAN
    /\ reported \in BOOLEAN
    /\ owner \in {"alive", "dead"}
    /\ cleanup \in {"idle", "started", "released", "stopped"}
    /\ unsafeReady \in BOOLEAN

Unclaimed == [h \in Hosts |-> "none"]
AllObserved == \A h \in Hosts : claim[h] = "observed"
SomeObserved == \E h \in Hosts : claim[h] = "observed"

Init ==
    /\ graph = "preparing"
    /\ slot = "free"
    /\ claim = Unclaimed
    /\ child = "none"
    /\ proof = FALSE
    /\ earlyExit = FALSE
    /\ reported = FALSE
    /\ owner = "alive"
    /\ cleanup = "idle"
    /\ unsafeReady = FALSE

Starting == owner = "alive" /\ cleanup = "idle" /\ ~reported

\* runtime::run_guarded commits ReadyObserved.
GraphReady ==
    /\ Starting /\ graph = "preparing"
    /\ graph' = "ready"
    /\ UNCHANGED <<slot, claim, child, proof, earlyExit, reported, owner, cleanup, unsafeReady>>

\* bridges::reserve_native_route: only against a committed ready run. One
\* reservation and one slot serve every host of the route.
Reserve ==
    /\ Starting /\ graph = "ready" /\ slot = "free" /\ child = "none"
    /\ slot' = "reserved"
    /\ UNCHANGED <<graph, claim, child, proof, earlyExit, reported, owner, cleanup, unsafeReady>>

\* bridges::start_bridges.
Relay ==
    /\ Starting /\ slot = "reserved"
    /\ slot' = "relaying"
    /\ UNCHANGED <<graph, claim, child, proof, earlyExit, reported, owner, cleanup, unsafeReady>>

\* The owner spawns one `graph publish-bridge` child with every host of the
\* route; the child launches the publication of each.
Launch ==
    /\ Starting /\ slot = "relaying" /\ child = "none"
    /\ child' = "live" /\ claim' = [h \in Hosts |-> "launched"]
    /\ UNCHANGED <<graph, slot, proof, earlyExit, reported, owner, cleanup, unsafeReady>>

\* publication::lookup_hostname names this run and reservation for host h.
Observe(h) ==
    /\ claim[h] = "launched" /\ child = "live"
    /\ claim' = [claim EXCEPT ![h] = "observed"]
    /\ UNCHANGED <<graph, slot, child, proof, earlyExit, reported, owner, cleanup, unsafeReady>>

\* The ready line. With the guards it follows an observed publication of
\* every host (native/foreground/route.rs `publish` checks all of them).
Report ==
    /\ Starting /\ graph = "ready"
    /\ PublishBeforeReady =>
           /\ child = "live"
           /\ IF ObserveEveryHost THEN AllObserved ELSE SomeObserved
    /\ reported' = TRUE
    /\ unsafeReady' = ~AllObserved
    /\ UNCHANGED <<graph, slot, claim, child, proof, earlyExit, owner, cleanup>>

\* The publisher may exit on its own at any time before cleanup stops it.
PublisherExit ==
    /\ child = "live" /\ cleanup \in {"idle", "started"}
    /\ child' = "exited"
    /\ earlyExit' = (earlyExit \/ cleanup = "idle")
    /\ UNCHANGED <<graph, slot, claim, proof, reported, owner, cleanup, unsafeReady>>

\* The owner process is killed; its child and durable state stay.
OwnerLost ==
    /\ owner = "alive"
    /\ owner' = "dead"
    /\ UNCHANGED <<graph, slot, claim, child, proof, earlyExit, reported, cleanup, unsafeReady>>

\* Signal, refused publication, lost route, or the dead-owner recovery: the
\* run's cleanup starts. A live owner first binds an already-observed exit.
BeginCleanup ==
    /\ cleanup = "idle" /\ graph # "stopped"
    /\ cleanup' = "started"
    /\ proof' = IF owner = "alive" /\ child = "exited" /\ BindExitBeforeCleanup
                THEN TRUE ELSE proof
    /\ UNCHANGED <<graph, slot, claim, child, earlyExit, reported, owner, unsafeReady>>

\* bridges::release_native_route under the cleanup's provider lease: the
\* publication of every host of the reservation retires (stopping a live
\* publisher through its control channel), then the relay stops and the slot
\* is dropped.
Release ==
    /\ cleanup = "started"
    /\ claim' = Unclaimed /\ slot' = "free"
    /\ child' = IF child = "live" THEN "exited" ELSE child
    /\ cleanup' = "released"
    /\ UNCHANGED <<graph, proof, earlyExit, reported, owner, unsafeReady>>

\* cleanup_using_guarded stops and removes the containers.
StopContainers ==
    /\ \/ cleanup = "released"
       \/ ~ReleaseBeforeStop /\ cleanup = "started"
    /\ graph' = "stopped" /\ cleanup' = "stopped"
    /\ UNCHANGED <<slot, claim, child, proof, earlyExit, reported, owner, unsafeReady>>

\* The live owner reaps its child only after the cleanup returned.
Reap ==
    /\ owner = "alive" /\ cleanup = "stopped" /\ child = "exited"
    /\ child' = "reaped"
    /\ UNCHANGED <<graph, slot, claim, proof, earlyExit, reported, owner, cleanup, unsafeReady>>

Next ==
    \/ GraphReady \/ Reserve \/ Relay \/ Launch \/ \E h \in Hosts : Observe(h)
    \/ Report \/ PublisherExit \/ OwnerLost \/ BeginCleanup \/ Release
    \/ StopContainers \/ Reap

Spec == Init /\ [][Next]_vars

\* A frontend that read ready may open any host of the route: each was published.
NoReadyWithoutRoute == ~unsafeReady

\* No container stops while the run still holds a slot or any host publication.
NoStopBeforeRelease == graph = "stopped" => slot = "free" /\ claim = Unclaimed

\* A live owner never lets cleanup run past a publisher that exited on its own
\* without first binding that exit to the publication journal.
NoUnboundExit ==
    (owner = "alive" /\ earlyExit /\ cleanup \in {"released", "stopped"}) => proof

\* Reachability control: a complete, clean retirement exists.
NeverRetired == ~(graph = "stopped" /\ slot = "free" /\ claim = Unclaimed /\ child = "reaped")
=============================================================================
