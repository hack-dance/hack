---------------------------- MODULE RoutePublication ----------------------------
(* One native-format run with one HTTP route, its foreground owner and the     *)
(* run's cleanup (HACK-2908). The route has one or more hosts: the project     *)
(* host, and the alias host `oauth.enabled` derives (HACK-3048). One publisher *)
(* claims every host under one reservation and one relay slot. The owner       *)
(* reports ready only after it observed the publication of every host; the    *)
(* run's cleanup retires the host publications, the guest relay and the       *)
(* bridge slot before any container stops, for the owner and for the           *)
(* dead-owner recovery alike.                                                 *)
(* Another instance of the same project (the base, or a branch instance        *)
(* `hack up --branch`, HACK-3048) runs beside this one with its own hosts,     *)
(* reservation and slot. The publication registry refuses a host another       *)
(* graph owns (hostname_claim_conflict); the compiler qualifies a branch       *)
(* instance's hosts with its branch, so the two never share one and both can   *)
(* be ready together. See tests/models/tla/README.md for the mapping.          *)
EXTENDS Naturals

CONSTANTS Hosts,                \* the hosts of the run's route
          OtherHosts,           \* the hosts of the other instance's route
          ClaimGuard,           \* a launch is refused while another graph owns one of its hosts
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
          unsafeReady,\* the ready line was written before every host was observed
          other       \* the other instance's publication: "none" | "claimed"

vars == <<graph, slot, claim, child, proof, earlyExit, reported, owner, cleanup,
          unsafeReady, other>>

\* Hosts both instances name; empty when the branch instance's hosts are
\* qualified with its branch.
Shared == Hosts \cap OtherHosts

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
    /\ other \in {"none", "claimed"}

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
    /\ other = "none"

Starting == owner = "alive" /\ cleanup = "idle" /\ ~reported

\* runtime::run_guarded commits ReadyObserved.
GraphReady ==
    /\ Starting /\ graph = "preparing"
    /\ graph' = "ready"
    /\ UNCHANGED <<slot, claim, child, proof, earlyExit, reported, owner, cleanup, unsafeReady, other>>

\* bridges::reserve_native_route: only against a committed ready run. One
\* reservation and one slot serve every host of the route.
Reserve ==
    /\ Starting /\ graph = "ready" /\ slot = "free" /\ child = "none"
    /\ slot' = "reserved"
    /\ UNCHANGED <<graph, claim, child, proof, earlyExit, reported, owner, cleanup, unsafeReady, other>>

\* bridges::start_bridges.
Relay ==
    /\ Starting /\ slot = "reserved"
    /\ slot' = "relaying"
    /\ UNCHANGED <<graph, claim, child, proof, earlyExit, reported, owner, cleanup, unsafeReady, other>>

\* The owner spawns one `graph publish-bridge` child with every host of the
\* route; the child launches the publication of each. The launch rechecks
\* every claim against the other graphs' (check_hostname_change).
Launch ==
    /\ Starting /\ slot = "relaying" /\ child = "none"
    /\ ClaimGuard => (other = "none" \/ Shared = {})
    /\ child' = "live" /\ claim' = [h \in Hosts |-> "launched"]
    /\ UNCHANGED <<graph, slot, proof, earlyExit, reported, owner, cleanup, unsafeReady, other>>

\* The other instance publishes its own hosts under its own reservation and
\* slot, refused the same way while this run owns one of them.
OtherClaim ==
    /\ other = "none"
    /\ ClaimGuard => (Shared = {} \/ \A h \in Shared : claim[h] = "none")
    /\ other' = "claimed"
    /\ UNCHANGED <<graph, slot, claim, child, proof, earlyExit, reported, owner, cleanup, unsafeReady>>

\* The other instance's own cleanup retires its publications; this run's
\* claims, reservation and slot are not its to touch.
OtherRelease ==
    /\ other = "claimed"
    /\ other' = "none"
    /\ UNCHANGED <<graph, slot, claim, child, proof, earlyExit, reported, owner, cleanup, unsafeReady>>

\* publication::lookup_hostname names this run and reservation for host h.
Observe(h) ==
    /\ claim[h] = "launched" /\ child = "live"
    /\ claim' = [claim EXCEPT ![h] = "observed"]
    /\ UNCHANGED <<graph, slot, child, proof, earlyExit, reported, owner, cleanup, unsafeReady, other>>

\* The ready line. With the guards it follows an observed publication of
\* every host (native/foreground/route.rs `publish` checks all of them).
Report ==
    /\ Starting /\ graph = "ready"
    /\ PublishBeforeReady =>
           /\ child = "live"
           /\ IF ObserveEveryHost THEN AllObserved ELSE SomeObserved
    /\ reported' = TRUE
    /\ unsafeReady' = ~AllObserved
    /\ UNCHANGED <<graph, slot, claim, child, proof, earlyExit, owner, cleanup, other>>

\* The publisher may exit on its own at any time before cleanup stops it.
PublisherExit ==
    /\ child = "live" /\ cleanup \in {"idle", "started"}
    /\ child' = "exited"
    /\ earlyExit' = (earlyExit \/ cleanup = "idle")
    /\ UNCHANGED <<graph, slot, claim, proof, reported, owner, cleanup, unsafeReady, other>>

\* The owner process is killed; its child and durable state stay.
OwnerLost ==
    /\ owner = "alive"
    /\ owner' = "dead"
    /\ UNCHANGED <<graph, slot, claim, child, proof, earlyExit, reported, cleanup, unsafeReady, other>>

\* Signal, refused publication, lost route, or the dead-owner recovery: the
\* run's cleanup starts. A live owner first binds an already-observed exit.
BeginCleanup ==
    /\ cleanup = "idle" /\ graph # "stopped"
    /\ cleanup' = "started"
    /\ proof' = IF owner = "alive" /\ child = "exited" /\ BindExitBeforeCleanup
                THEN TRUE ELSE proof
    /\ UNCHANGED <<graph, slot, claim, child, earlyExit, reported, owner, unsafeReady, other>>

\* bridges::release_native_route under the cleanup's provider lease: the
\* publication of every host of the reservation retires (stopping a live
\* publisher through its control channel), then the relay stops and the slot
\* is dropped.
Release ==
    /\ cleanup = "started"
    /\ claim' = Unclaimed /\ slot' = "free"
    /\ child' = IF child = "live" THEN "exited" ELSE child
    /\ cleanup' = "released"
    /\ UNCHANGED <<graph, proof, earlyExit, reported, owner, unsafeReady, other>>

\* cleanup_using_guarded stops and removes the containers.
StopContainers ==
    /\ \/ cleanup = "released"
       \/ ~ReleaseBeforeStop /\ cleanup = "started"
    /\ graph' = "stopped" /\ cleanup' = "stopped"
    /\ UNCHANGED <<slot, claim, child, proof, earlyExit, reported, owner, unsafeReady, other>>

\* The live owner reaps its child only after the cleanup returned.
Reap ==
    /\ owner = "alive" /\ cleanup = "stopped" /\ child = "exited"
    /\ child' = "reaped"
    /\ UNCHANGED <<graph, slot, claim, proof, earlyExit, reported, owner, cleanup, unsafeReady, other>>

Next ==
    \/ GraphReady \/ Reserve \/ Relay \/ Launch \/ \E h \in Hosts : Observe(h)
    \/ Report \/ PublisherExit \/ OwnerLost \/ BeginCleanup \/ Release
    \/ StopContainers \/ Reap \/ OtherClaim \/ OtherRelease

Spec == Init /\ [][Next]_vars

\* A frontend that read ready may open any host of the route: each was published.
NoReadyWithoutRoute == ~unsafeReady

\* No container stops while the run still holds a slot or any host publication.
NoStopBeforeRelease == graph = "stopped" => slot = "free" /\ claim = Unclaimed

\* A live owner never lets cleanup run past a publisher that exited on its own
\* without first binding that exit to the publication journal.
NoUnboundExit ==
    (owner = "alive" /\ earlyExit /\ cleanup \in {"released", "stopped"}) => proof

\* No host is published for this run and the other instance at once.
NoSharedHost == other = "claimed" => \A h \in Shared : claim[h] = "none"

\* Reachability control: this run is ready, every host observed and not yet
\* cleaned up, while the other instance's publication stands beside it.
NeverSideBySide ==
    ~(reported /\ ~unsafeReady /\ cleanup = "idle" /\ other = "claimed")

\* Reachability control: a complete, clean retirement exists.
NeverRetired == ~(graph = "stopped" /\ slot = "free" /\ claim = Unclaimed /\ child = "reaped")
=============================================================================
