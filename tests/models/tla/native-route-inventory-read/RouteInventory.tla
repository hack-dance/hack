---- MODULE RouteInventory ----
(* The two-pass route inventory of a native-format routed project on the
   Compose backend while other containers come and go on the same engine
   (HACK-3029). Source: assertNativeComposeRouteInventory in
   src/lib/native-compose-route-inventory.ts.

   "x" and "y" claim none of the project's hostnames. "c" is a foreign
   container that claims one. An engine ID is never reused, so a container
   that went away does not come back. *)
EXTENDS Naturals
CONSTANTS Attempts, CountFailedInspect
Others == {"x", "y", "c"}
VARIABLES live, used, pc, pass, attempt, listed, since, started, repeated
vars == <<live, used, pc, pass, attempt, listed, since, started, repeated>>
Terminal == pc \in {"accepted", "collision", "refused"}

Init == /\ live = {} /\ used = {}
        /\ pc = "list" /\ pass = 1 /\ attempt = 1
        /\ listed = {} /\ since = {} /\ started = FALSE /\ repeated = FALSE

\* The engine: any other container may be created or removed at any step,
\* also before the first list. "since" holds the containers of the first list
\* that are still present.
Appear(c) == /\ ~Terminal /\ c \notin used
             /\ live' = live \cup {c} /\ used' = used \cup {c}
             /\ UNCHANGED <<pc, pass, attempt, listed, since, started, repeated>>
Vanish(c) == /\ ~Terminal /\ c \in live
             /\ live' = live \ {c} /\ since' = since \ {c}
             /\ UNCHANGED <<used, pc, pass, attempt, listed, started, repeated>>

\* The list that opens a pass.
List == /\ pc = "list"
        /\ listed' = live /\ pc' = "inspect" /\ started' = TRUE
        /\ since' = IF started THEN since ELSE live
        /\ UNCHANGED <<live, used, pass, attempt, repeated>>

PassDone == IF pass = 2
              THEN /\ pc' = "accepted" /\ UNCHANGED <<pass, attempt>>
              ELSE /\ pass' = 2 /\ attempt' = 1 /\ pc' = "list"

\* Docker fails the whole inspect when a listed container is already gone. A
\* pass is complete only after one inspect of every container of one list.
\* CountFailedInspect is the fault of the negative control: a failed inspect
\* counts as a completed pass.
Inspect == /\ pc = "inspect"
           /\ IF listed \subseteq live
                THEN IF "c" \in listed
                       THEN /\ pc' = "collision" /\ UNCHANGED <<pass, attempt>>
                       ELSE PassDone
                ELSE IF CountFailedInspect
                       THEN PassDone
                       ELSE /\ pc' = "relist" /\ UNCHANGED <<pass, attempt>>
           /\ UNCHANGED <<live, used, listed, since, started, repeated>>

\* After a failed inspect the containers are listed again. The list differs,
\* because the missing ID cannot return, and the pass starts again on it.
Relist == /\ pc = "relist"
          /\ IF attempt < Attempts
               THEN /\ listed' = live /\ attempt' = attempt + 1
                    /\ pc' = "inspect" /\ repeated' = TRUE
               ELSE /\ pc' = "refused" /\ UNCHANGED <<listed, attempt, repeated>>
          /\ UNCHANGED <<live, used, pass, since, started>>

Next == \/ \E c \in Others : Appear(c) \/ Vanish(c)
        \/ List \/ Inspect \/ Relist
Spec == Init /\ [][Next]_vars

\* A foreign container that claims one of the hostnames and is present from
\* the first list on is never passed over.
Safe == pc = "accepted" => "c" \notin since
Bounded == attempt \in 1..Attempts

\* Reachability controls (expected to be violated).
NeverRefused == pc # "refused"
NeverAcceptedAfterRepeat == ~(pc = "accepted" /\ repeated)
====
