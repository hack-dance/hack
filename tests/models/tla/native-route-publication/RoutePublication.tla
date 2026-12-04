---------------------------- MODULE RoutePublication ----------------------------
(* One native-format run with one HTTP route, its foreground owner and the     *)
(* run's cleanup (HACK-2908). The owner publishes the route before it reports  *)
(* ready; the run's cleanup retires the host publication, the guest relay and  *)
(* the bridge slot before any container stops, for the owner and for the       *)
(* dead-owner recovery alike. See tests/models/tla/README.md for the mapping.  *)
EXTENDS Naturals

CONSTANTS PublishBeforeReady,   \* the ready line waits for an observed publication
          ReleaseBeforeStop,    \* cleanup releases the route before containers stop
          BindExitBeforeCleanup \* an exited publisher is bound to its journal entry first

VARIABLES graph,      \* "preparing" | "ready" | "stopped"
          slot,       \* "free" | "reserved" | "relaying"
          claim,      \* host publication: "none" | "launched" | "observed"
          child,      \* publisher process: "none" | "live" | "exited" | "reaped"
          proof,      \* the exit of an early-exited publisher is bound to the journal
          earlyExit,  \* the publisher exited on its own before cleanup began
          reported,   \* the owner wrote its ready line
          owner,      \* "alive" | "dead"
          cleanup,    \* "idle" | "started" | "released" | "stopped"
          unsafeReady \* the ready line was written without an observed publication

vars == <<graph, slot, claim, child, proof, earlyExit, reported, owner, cleanup,
          unsafeReady>>

TypeOK ==
    /\ graph \in {"preparing", "ready", "stopped"}
    /\ slot \in {"free", "reserved", "relaying"}
    /\ claim \in {"none", "launched", "observed"}
    /\ child \in {"none", "live", "exited", "reaped"}
    /\ proof \in BOOLEAN
    /\ earlyExit \in BOOLEAN
    /\ reported \in BOOLEAN
    /\ owner \in {"alive", "dead"}
    /\ cleanup \in {"idle", "started", "released", "stopped"}
    /\ unsafeReady \in BOOLEAN

Init ==
    /\ graph = "preparing"
    /\ slot = "free"
    /\ claim = "none"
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

\* bridges::reserve_native_route: only against a committed ready run.
Reserve ==
    /\ Starting /\ graph = "ready" /\ slot = "free" /\ child = "none"
    /\ slot' = "reserved"
    /\ UNCHANGED <<graph, claim, child, proof, earlyExit, reported, owner, cleanup, unsafeReady>>

\* bridges::start_bridges.
Relay ==
    /\ Starting /\ slot = "reserved"
    /\ slot' = "relaying"
    /\ UNCHANGED <<graph, claim, child, proof, earlyExit, reported, owner, cleanup, unsafeReady>>

\* The owner spawns `graph publish-bridge`; the child launches the publication.
Launch ==
    /\ Starting /\ slot = "relaying" /\ child = "none"
    /\ child' = "live" /\ claim' = "launched"
    /\ UNCHANGED <<graph, slot, proof, earlyExit, reported, owner, cleanup, unsafeReady>>

\* publication::lookup_hostname names this run and reservation.
Observe ==
    /\ claim = "launched" /\ child = "live"
    /\ claim' = "observed"
    /\ UNCHANGED <<graph, slot, child, proof, earlyExit, reported, owner, cleanup, unsafeReady>>

\* The ready line. With the guard it follows an observed publication.
Report ==
    /\ Starting /\ graph = "ready"
    /\ PublishBeforeReady => claim = "observed" /\ child = "live"
    /\ reported' = TRUE
    /\ unsafeReady' = (claim # "observed")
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

\* bridges::release_native_route under the cleanup's provider lease: the publication
\* retires (stopping a live publisher through its control channel), then the
\* relay stops and the slot is dropped.
Release ==
    /\ cleanup = "started"
    /\ claim' = "none" /\ slot' = "free"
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
    \/ GraphReady \/ Reserve \/ Relay \/ Launch \/ Observe \/ Report
    \/ PublisherExit \/ OwnerLost \/ BeginCleanup \/ Release \/ StopContainers \/ Reap

Spec == Init /\ [][Next]_vars

\* A frontend that read ready may open the host: it was published.
NoReadyWithoutRoute == ~unsafeReady

\* No container stops while the run still holds a slot or a host publication.
NoStopBeforeRelease == graph = "stopped" => slot = "free" /\ claim = "none"

\* A live owner never lets cleanup run past a publisher that exited on its own
\* without first binding that exit to the publication journal.
NoUnboundExit ==
    (owner = "alive" /\ earlyExit /\ cleanup \in {"released", "stopped"}) => proof

\* Reachability control: a complete, clean retirement exists.
NeverRetired == ~(graph = "stopped" /\ slot = "free" /\ claim = "none" /\ child = "reaped")
=============================================================================
