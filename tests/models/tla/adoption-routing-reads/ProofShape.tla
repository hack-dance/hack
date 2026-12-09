---------------------------- MODULE ProofShape ----------------------------
(* The inside of one routing proof of a routed adoption (HACK-2986), at the
   level of whole observations. RoutingReads treats a full read and a routing
   window as one step each; this module opens them.

   Shape = "read" is the routing proof inside one full read: an observation,
   an ingress read, the proxy probe, an ingress read, a second observation.
   Shape = "window" is one routing window: an observation, an ingress read,
   an observation, a route read, a middle observation, an ingress read, a
   route read, a last observation.

   - O, an observation: the ingress identity and the container inventory.
   - I, an ingress read: the identity only.
   - P, the probe: asks the proxy for access. Whichever proxy is there
     answers.
   - A, a route read: asks the proxy which routes it serves.

   - ingress: "own" until someone replaces the proxy. A replacement has a new
     identity, so it stays "replaced".
   - sites: "foreign" while another container claims one of the sites.
   - routes: what the proxy serves for the sites. It loads and drops a
     foreign route after a delay.
   - answered: the proxy that answered the probe.
   - blind: a route read was taken while another container claimed a site
     and the proxy had not loaded its route yet.

   The foreign actor replaces the ingress or adds a container that claims a
   site. With Transient = TRUE it may also remove that container again.

   SecondObservation = FALSE is candidate T3a: the full read ends with the
   probe's ingress read. MiddleObservation = FALSE is candidate T3b: the
   window has no observation between its two route reads. *)
EXTENDS Naturals, Sequences

CONSTANTS Shape, SecondObservation, MiddleObservation, Transient

VARIABLES pc, verdict, ingress, sites, routes, answered, blind

vars == <<pc, verdict, ingress, sites, routes, answered, blind>>

Steps ==
  IF Shape = "read"
    THEN <<"O", "I", "P", "I">>
           \o (IF SecondObservation THEN <<"O">> ELSE <<>>)
    ELSE <<"O", "I", "O", "A">>
           \o (IF MiddleObservation THEN <<"O">> ELSE <<>>)
           \o <<"I", "A", "O">>

Init ==
  /\ pc = 1
  /\ verdict = "open"
  /\ ingress = "own"
  /\ sites = "own"
  /\ routes = "none"
  /\ answered = "none"
  /\ blind = FALSE

Open == verdict = "open"
Cur == Steps[pc]

\* What each kind of read compares with the saved proof.
Holds(k) ==
  CASE k = "O" -> ingress = "own" /\ sites = "own"
    [] k = "I" -> ingress = "own"
    [] k = "A" -> routes = "none"
    [] OTHER -> TRUE

\* The last step that passes is the proof's verdict.
Step ==
  /\ Open
  /\ IF Holds(Cur)
       THEN /\ pc' = pc + 1
            /\ verdict' = IF pc = Len(Steps) THEN "accepted" ELSE verdict
       ELSE /\ verdict' = "refused"
            /\ UNCHANGED pc
  /\ answered' = IF Cur = "P" THEN ingress ELSE answered
  /\ blind' = (blind \/ (Cur = "A" /\ sites = "foreign"))
  /\ UNCHANGED <<ingress, sites, routes>>

ReplaceIngress ==
  /\ Open
  /\ ingress = "own"
  /\ ingress' = "replaced"
  /\ UNCHANGED <<pc, verdict, sites, routes, answered, blind>>

AddSite ==
  /\ Open
  /\ sites = "own"
  /\ sites' = "foreign"
  /\ UNCHANGED <<pc, verdict, ingress, routes, answered, blind>>

RemoveSite ==
  /\ Transient
  /\ Open
  /\ sites = "foreign"
  /\ sites' = "own"
  /\ UNCHANGED <<pc, verdict, ingress, routes, answered, blind>>

\* The proxy follows the container inventory after a delay.
ProxyLoad ==
  /\ Open
  /\ routes # (IF sites = "foreign" THEN "foreign" ELSE "none")
  /\ routes' = (IF sites = "foreign" THEN "foreign" ELSE "none")
  /\ UNCHANGED <<pc, verdict, ingress, sites, answered, blind>>

Next == Step \/ ReplaceIngress \/ AddSite \/ RemoveSite \/ ProxyLoad

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ pc \in 1..(Len(Steps) + 1)
  /\ verdict \in {"open", "accepted", "refused"}
  /\ ingress \in {"own", "replaced"}
  /\ sites \in {"own", "foreign"}
  /\ routes \in {"none", "foreign"}
  /\ answered \in {"none", "own", "replaced"}
  /\ blind \in BOOLEAN

Accepted == verdict = "accepted"

\* The proxy that answered the probe is the bound ingress, and the ingress
\* is still the bound one when the proof ends.
ProbeBound ==
  Accepted => /\ ingress = "own"
              /\ Shape = "read" => answered = "own"

\* When the proof ends, no other container claims a site.
AcceptedSitesOwn == Accepted => sites = "own"

\* When the proof ends, the proxy serves no foreign route.
AcceptedRoutesClean == Accepted => routes = "none"

\* No route read of an accepted proof was taken while another container
\* claimed a site.
NoBlindRouteRead == Accepted => ~blind

ShapeSafe ==
  /\ TypeOK
  /\ ProbeBound
  /\ AcceptedSitesOwn
  /\ AcceptedRoutesClean
  /\ NoBlindRouteRead

\* What candidate T3a keeps.
ProbeSafe == TypeOK /\ ProbeBound

\* Reachability: a proof does end accepted.
NeverAccepted == ~Accepted
=============================================================================
