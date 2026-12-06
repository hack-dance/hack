--------------------------- MODULE ImageResolve ---------------------------
(* HACK-3008: the "resolve image" step of a native-format `hack up`, from the
   static checks to the serving graph request. Two image references, asked
   in the order of their text; each resolves to one of two content IDs. *)
EXTENDS Naturals
CONSTANTS AdmitFirst, BindReview, Reresolve, StopAtFailure
VARIABLES form, policy, phase, pool, vmStarts, asked, failed, pins, reviewed,
          runs

Refs == {1, 2}
Ids == {"a", "b"}
\* "frontend": a form this frontend refuses; "runtime": a form only the
\* runtime's own check (runtime admit-image) refuses.
Forms == {"ok", "frontend", "runtime"}
Maps == [Refs -> Ids \cup {"none"}]
Empty == [r \in Refs |-> "none"]
vars == <<form, policy, phase, pool, vmStarts, asked, failed, pins, reviewed,
          runs>>

Init ==
    /\ form \in [Refs -> Forms]
    /\ policy \in BOOLEAN
    /\ phase = "static"
    /\ pool \in {"stopped", "running"}
    /\ vmStarts = 0
    /\ asked = {}
    /\ failed = FALSE
    /\ pins = Empty
    /\ reviewed = Empty
    /\ runs = Empty

TypeOK ==
    /\ form \in [Refs -> Forms]
    /\ policy \in BOOLEAN
    /\ phase \in {"static", "admit", "vm", "pull", "plan", "serve", "started",
                  "refused"}
    /\ pool \in {"stopped", "running"}
    /\ vmStarts \in 0..1
    /\ asked \subseteq Refs
    /\ failed \in BOOLEAN
    /\ pins \in Maps
    /\ reviewed \in Maps
    /\ runs \in Maps

\* A pull_policy, or a form this frontend refuses: no runtime request at all.
StaticCheck ==
    /\ phase = "static"
    /\ phase' = IF policy \/ \E r \in Refs: form[r] = "frontend"
                  THEN "refused" ELSE "admit"
    /\ UNCHANGED <<form, policy, pool, vmStarts, asked, failed, pins,
                   reviewed, runs>>

\* runtime admit-image for every reference: pure, no VM and no registry.
AdmitForms ==
    /\ phase = "admit"
    /\ phase' = IF AdmitFirst /\ \E r \in Refs: form[r] = "runtime"
                  THEN "refused" ELSE "vm"
    /\ UNCHANGED <<form, policy, pool, vmStarts, asked, failed, pins,
                   reviewed, runs>>

\* A pull needs the running VM; a VM that cannot start refuses the start.
StartPool ==
    /\ phase = "vm"
    /\ \/ /\ pool = "running"
          /\ phase' = "pull"
          /\ UNCHANGED <<pool, vmStarts>>
       \/ /\ pool = "stopped"
          /\ vmStarts' = vmStarts + 1
          /\ \/ pool' = "running" /\ phase' = "pull"
             \/ pool' = "stopped" /\ phase' = "refused"
    /\ UNCHANGED <<form, policy, asked, failed, pins, reviewed, runs>>

ToAsk == Refs \ asked
First == CHOOSE r \in ToAsk: \A q \in ToAsk: r <= q

\* runtime ensure-image for the next reference: a content ID, or a failure
\* (not found, registry unreachable, refused access, rate limit, form).
Ensure ==
    /\ phase = "pull"
    /\ ToAsk # {}
    /\ asked' = asked \cup {First}
    /\ \/ /\ form[First] = "ok"
          /\ \E id \in Ids: pins' = [pins EXCEPT ![First] = id]
          /\ UNCHANGED <<phase, failed>>
       \/ /\ pins' = pins
          /\ failed' = TRUE
          /\ phase' = IF StopAtFailure THEN "refused" ELSE phase
    /\ UNCHANGED <<form, policy, pool, vmStarts, reviewed, runs>>

PullsDone ==
    /\ phase = "pull"
    /\ ToAsk = {}
    /\ phase' = IF failed THEN "refused" ELSE "plan"
    /\ UNCHANGED <<form, policy, pool, vmStarts, asked, failed, pins,
                   reviewed, runs>>

\* The planning source carries the pins; the review is bound to their hash.
Plan ==
    /\ phase = "plan"
    /\ reviewed' = pins
    /\ phase' = "serve"
    /\ UNCHANGED <<form, policy, pool, vmStarts, asked, failed, pins, runs>>

\* Not a step of the frontend, which resolves once: a serving source that
\* carries other pins than the review's (a tag looked up again).
Repin ==
    /\ Reresolve
    /\ phase = "serve"
    /\ \E r \in Refs, id \in Ids:
        /\ id # pins[r]
        /\ pins' = [pins EXCEPT ![r] = id]
    /\ UNCHANGED <<form, policy, phase, pool, vmStarts, asked, failed,
                   reviewed, runs>>

\* serve --expect-review: other pins than the review's are stale.
Serve ==
    /\ phase = "serve"
    /\ IF BindReview /\ pins # reviewed
         THEN phase' = "refused" /\ runs' = runs
         ELSE phase' = "started" /\ runs' = pins
    /\ UNCHANGED <<form, policy, pool, vmStarts, asked, failed, pins,
                   reviewed>>

Done ==
    /\ phase \in {"started", "refused"}
    /\ UNCHANGED vars

Next ==
    StaticCheck \/ AdmitForms \/ StartPool \/ Ensure \/ PullsDone \/ Plan
    \/ Repin \/ Serve \/ Done

Spec == Init /\ [][Next]_vars

\* A project with a pull_policy or a refused form starts no VM and no pull.
FormsBeforeEffects ==
    (policy \/ \E r \in Refs: form[r] # "ok")
        => (vmStarts = 0 /\ asked = {} /\ phase # "started")
PullsNeedRunningPool == asked # {} => pool = "running"
\* No pull is requested after the first reference that failed.
StopsAtFirstFailure ==
    \A r \in asked: \A q \in Refs: q < r => pins[q] # "none"
PlanHasEveryPin ==
    phase \in {"plan", "serve", "started"} => \A r \in Refs: pins[r] # "none"
RunsWhatWasReviewed ==
    phase = "started" => (runs = reviewed /\ \A r \in Refs: runs[r] # "none")
RefusedStartsNothing == phase = "refused" => runs = Empty
\* Reachability control only: a start does complete.
NeverStarted == phase # "started"
=============================================================================
