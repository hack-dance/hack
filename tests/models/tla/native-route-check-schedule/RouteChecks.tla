---- MODULE RouteChecks ----
(* The routing checks of `hack up` and `hack restart` for a native-format
   routed project on the Compose backend, in the order the command makes
   them, and the two that are not made a second time when they directly
   follow another routing check. Source: nativeComposeAdjacentRouteChecks,
   preparedEffectOwnership and startNativeComposeWorkloads in
   src/lib/native-compose-command.ts, markEffectsPossible in
   src/lib/native-compose-route-owner.ts, and the effect phases in
   src/lib/native-compose-generation.ts.

   A step is one of:
     "check"   a routing check that is always made
     "owned"   an ownership check; it reads routing unless it takes the record
               of a verified route transition
     "arm"     the routing check before the claim records that effects may
               follow; not made when the command says its guard came just before
     "verify"  the route transition check after readiness; the command may
               record it
     "effect"  a child on the engine or a durable write by this command

   The shape of the project (storage, a build, an after hook) is chosen once
   and decides the steps. *)
EXTENDS Naturals, Sequences
CONSTANTS ArmPolicy, RecordPolicy
VARIABLES storage, builds, hooks, pc, checked, record, reused, unguarded, blind
vars == <<storage, builds, hooks, pc, checked, record, reused, unguarded, blind>>

S(kind, name) == [kind |-> kind, name |-> name]

Program ==
  << S("check", "prepare"), S("effect", "claim"),
     S("owned", "prepublication"), S("effect", "intent"),
     S("owned", "effect-entry") >>
  \o (IF storage THEN << S("effect", "enroll") >> ELSE << >>)
  \o (IF builds
        THEN << S("owned", "build-open"), S("owned", "build-guard"),
                S("effect", "build"), S("owned", "build-close") >>
        ELSE << >>)
  \o << S("arm", "arm"), S("effect", "armed"),
        S("owned", "final-guard"), S("effect", "compose-up"),
        S("verify", "transition") >>
  \o (IF hooks
        THEN << S("owned", "hook-guard-1"), S("owned", "hook-guard-2"),
                S("effect", "hook-intent"), S("owned", "hook-guard-3"),
                S("effect", "hook") >>
        ELSE << >>)
  \o << S("owned", "finalize"), S("check", "complete"),
        S("effect", "completed"), S("check", "absent"),
        S("effect", "released") >>

\* nativeComposeAdjacentRouteChecks. "always" and "kept" are the faults of the
\* negative controls.
ArmFollowsGuard == IF ArmPolicy = "always" THEN TRUE ELSE ~storage /\ ~builds
RecordAfterVerify == IF RecordPolicy = "kept" THEN TRUE ELSE ~hooks
RecordAfterUse == RecordPolicy = "kept"

Init == /\ storage \in BOOLEAN /\ builds \in BOOLEAN /\ hooks \in BOOLEAN
        /\ pc = 1 /\ checked = FALSE /\ record = FALSE
        /\ reused = {} /\ unguarded = {} /\ blind = {}

\* A check that is not made: it stands on the routing check before it.
Reuse(name) == /\ reused' = reused \cup {name}
               /\ blind' = IF checked THEN blind ELSE blind \cup {name}
               /\ UNCHANGED <<checked, unguarded>>
Read == /\ checked' = TRUE /\ UNCHANGED <<reused, unguarded, blind>>

Step == /\ pc <= Len(Program)
        /\ LET s == Program[pc] IN
             \/ /\ s.kind = "check" /\ Read /\ UNCHANGED record
             \/ /\ s.kind = "verify" /\ Read /\ record' = RecordAfterVerify
             \/ /\ s.kind = "owned"
                /\ IF record
                     THEN Reuse(s.name) /\ record' = RecordAfterUse
                     ELSE Read /\ UNCHANGED record
             \/ /\ s.kind = "arm"
                /\ IF ArmFollowsGuard THEN Reuse(s.name) ELSE Read
                /\ UNCHANGED record
             \/ /\ s.kind = "effect"
                /\ unguarded' = IF checked THEN unguarded
                                ELSE unguarded \cup {s.name}
                /\ checked' = FALSE
                /\ UNCHANGED <<record, reused, blind>>
        /\ pc' = pc + 1
        /\ UNCHANGED <<storage, builds, hooks>>

Spec == Init /\ [][Step]_vars

\* Every effect has a routing check between it and the effect before it.
EffectsGuarded == unguarded = {}
\* A check is left out only when a routing check was made since the last effect.
ReuseFollowsCheck == blind = {}
\* Only the arming check and the first finalization pass are ever left out.
ReuseOnlyThere == reused \subseteq {"arm", "finalize"}

\* Reachability controls (expected to be violated).
NeverReusesGuard == "arm" \notin reused
NeverReusesTransition == "finalize" \notin reused
====
