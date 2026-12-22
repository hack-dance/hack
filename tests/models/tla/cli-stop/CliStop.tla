------------------------------ MODULE CliStop ------------------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLES phase, store, healthy, fresh, canceled, requests, ack, retired, held
vars == <<phase, store, healthy, fresh, canceled, requests, ack, retired, held>>

\* One selected checkout, branch and pool. A missing selection is distinct
\* from a directory that contains unresolved evidence or a private endpoint.
Init == /\ phase = "select"
        /\ store \in {"empty", "blocked", "bound"}
        /\ healthy \in BOOLEAN
        /\ fresh = TRUE /\ canceled = FALSE /\ requests = 0
        /\ ack = FALSE /\ retired = FALSE /\ held = TRUE

\* Movement is observed separately before and after possible dispatch.
Change ==
    /\ phase \in {"select", "dial", "connected"} /\ fresh
    /\ fresh' = FALSE
    /\ UNCHANGED <<phase, store, healthy, canceled, requests, ack, retired, held>>
Cancel ==
    /\ phase \in {"dial", "connected"} /\ ~canceled
    /\ canceled' = TRUE
    /\ UNCHANGED <<phase, store, healthy, fresh, requests, ack, retired, held>>

Select ==
    /\ phase = "select"
    /\ phase' = IF store = "empty" /\ (fresh \/ Fault = "empty")
                   THEN "nothing"
                   ELSE IF (store = "bound" \/ Fault = "skip-pins") /\
                           (healthy \/ Fault = "pool") /\ fresh
                        THEN "dial" ELSE "compat"
    /\ UNCHANGED <<store, healthy, fresh, canceled, requests, ack, retired, held>>
Connect ==
    /\ phase = "dial"
    /\ IF ~fresh \/ canceled
          THEN phase' = "unknown"
          ELSE phase' \in {"connected", "compat", "unknown"}
    /\ UNCHANGED <<store, healthy, fresh, canceled, requests, ack, retired, held>>

\* A write can take effect even when the caller sees an error or loses the
\* result. From this point only the original owner may finish the stop.
Dispatch ==
    /\ phase = "connected"
    /\ IF (fresh \/ Fault = "stale") /\ (~canceled \/ Fault = "canceled")
       THEN /\ requests' = requests + 1 /\ phase' = "sent"
       ELSE /\ UNCHANGED requests /\ phase' = "unknown"
    /\ UNCHANGED <<store, healthy, fresh, canceled, ack, retired, held>>
Observe ==
    /\ phase = "sent"
    /\ ack' \in BOOLEAN /\ retired' \in BOOLEAN /\ held' \in BOOLEAN
    /\ phase' = "check"
    /\ UNCHANGED <<store, healthy, fresh, canceled, requests>>
Finish ==
    /\ phase = "check"
    /\ phase' = IF ~ack /\ Fault = "replay" THEN "compat"
                ELSE IF (ack \/ Fault = "lost") /\ (retired \/ Fault = "retained")
                        /\ (held \/ Fault = "changed")
                     THEN "stopped" ELSE "unknown"
    /\ UNCHANGED <<store, healthy, fresh, canceled, requests, ack, retired, held>>

Next == Change \/ Cancel \/ Select \/ Connect \/ Dispatch \/ Observe \/ Finish
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ phase \in {"select","dial","connected","sent","check","nothing","compat","stopped","unknown"}
    /\ store \in {"empty","blocked","bound"}
    /\ requests \in 0..1
    /\ {healthy, fresh, canceled, ack, retired, held} \subseteq BOOLEAN
Empty == phase = "nothing" => store = "empty" /\ fresh /\ requests = 0
Admitted == requests > 0 => store = "bound" /\ healthy /\ fresh /\ ~canceled
SingleOwner == phase = "compat" => requests = 0
Confirmed == phase = "stopped" => requests = 1 /\ ack /\ retired /\ held
============================================================================
