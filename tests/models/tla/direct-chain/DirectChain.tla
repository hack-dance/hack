----------------------------- MODULE DirectChain -----------------------------
EXTENDS Naturals, FiniteSets

\* Position is a topological rank, not the manifest declaration index.
\* A subset represents the selected targets after any init services are skipped.
CONSTANT Bug
Nodes == 1..4
Forward == {e \in Nodes \X Nodes : e[1] < e[2]}
VARIABLES edges, selected, restart, mode, phase, stopped, started, ready, stopFailed
vars == <<edges, selected, restart, mode, phase, stopped, started, ready, stopFailed>>
fixed == <<edges, selected, restart, mode>>

First(S) == CHOOSE i \in S : \A j \in S : i <= j
Last(S) == CHOOSE i \in S : \A j \in S : i >= j
Adjacent(i, j) == i < j /\ ~(\E k \in selected : i < k /\ k < j)
Chain == \A i, j \in selected : Adjacent(i,j) => <<i,j>> \in edges
ChooseMode ==
    IF Bug = "count" THEN IF Cardinality(selected) <= 1 THEN "primary" ELSE "peers"
    ELSE IF Bug = "unfiltered" /\ (\A i \in 1..3 : <<i, i + 1>> \in edges)
         THEN "primary"
    ELSE IF Chain THEN "primary" ELSE "peers"

\* Independent oracle. Enumerate every legal prefix, then count all ready choices.
Parents(i) == {j \in selected : <<j,i>> \in edges}
Children(i) == {j \in selected : <<i,j>> \in edges}
NoOverlap ==
    \A done \in SUBSET selected :
        (done # selected /\ \A i \in done : Parents(i) \subseteq done)
        => Cardinality({i \in selected \ done : Parents(i) \subseteq done}) = 1

Init ==
    /\ edges \in SUBSET Forward
    /\ selected \in SUBSET Nodes
    /\ restart \in BOOLEAN
    \* Only restart may drop a service that has declared edges.
    /\ (restart \/ (\A e \in edges : e[1] \in selected /\ e[2] \in selected))
    /\ mode = "unset" /\ phase = "select"
    /\ stopped = {} /\ started = {} /\ ready = {} /\ stopFailed = FALSE

Select ==
    /\ phase = "select"
    /\ mode' = ChooseMode
    /\ phase' = IF ChooseMode = "peers" THEN "delegated"
                ELSE IF restart THEN "stop" ELSE "start"
    /\ UNCHANGED <<edges, selected, restart, stopped, started, ready, stopFailed>>
Stop ==
    /\ phase = "stop" /\ stopped # selected
    /\ LET todo == selected \ stopped
           i == IF Bug = "forward" THEN First(todo) ELSE Last(todo)
       IN stopped' = stopped \cup {i}
    /\ UNCHANGED <<fixed, phase, stopFailed, started, ready>>
StopError ==
    /\ phase = "stop" /\ stopped # selected
    /\ stopFailed' = TRUE
    /\ phase' = IF Bug = "retry" THEN "start" ELSE "aborted"
    /\ UNCHANGED <<fixed, stopped, started, ready>>
AfterStops ==
    /\ phase = "stop" /\ stopped = selected
    /\ phase' = "start"
    /\ UNCHANGED <<fixed, stopped, stopFailed, started, ready>>
Start ==
    /\ phase = "start" /\ started # selected
    /\ (started = ready \/ Bug = "early")
    /\ started' = started \cup {First(selected \ started)}
    /\ UNCHANGED <<fixed, phase, stopped, stopFailed, ready>>
Readiness ==
    /\ phase = "start" /\ started # ready
    /\ ready' = ready \cup {First(started \ ready)}
    /\ UNCHANGED <<fixed, phase, stopped, stopFailed, started>>
Abort ==
    /\ phase \in {"stop", "start"}
    /\ phase' = "aborted"
    /\ UNCHANGED <<fixed, stopped, stopFailed, started, ready>>

Next == Select \/ Stop \/ StopError \/ AfterStops \/ Start \/ Readiness \/ Abort
Spec == Init /\ [][Next]_vars
ExactChoice == phase # "select" => ((mode = "primary") = NoOverlap)
StopOrder == \A i \in stopped : Children(i) \subseteq stopped
AllStoppedFirst == restart /\ started # {} => stopped = selected /\ ~stopFailed
ParentsReady == \A i \in started : Parents(i) \subseteq ready
Membership == stopped \subseteq selected /\ ready \subseteq started /\ started \subseteq selected
=============================================================================
