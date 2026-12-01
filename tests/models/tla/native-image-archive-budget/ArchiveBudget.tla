------------------------ MODULE ArchiveBudget ------------------------
EXTENDS Naturals, FiniteSets
CONSTANT ProtectReader
Old == 1..3
New == 4
Budget == 3
Incoming == 2

VARIABLES phase, active, referenced, reading, retired
vars == <<phase, active, referenced, reading, retired>>
Used == Cardinality(active \cap Old) + (IF New \in active THEN Incoming ELSE 0)
Eligible == (active \cap Old) \ (referenced \cup (IF reading /\ ProtectReader THEN {1} ELSE {}))
Fits == Used + Incoming <= Budget
Possible == Used + Incoming <= Budget + Cardinality(Eligible)

Init == /\ phase = "Verified" /\ active = Old /\ referenced = {}
        /\ reading = FALSE /\ retired = 0

Reference(i) ==
    /\ phase \in {"Verified", "Recovering", "Published", "Refused"}
    /\ i \in active \cap Old
    /\ referenced' = referenced \cup {i}
    /\ UNCHANGED <<phase, active, reading, retired>>

Read ==
    /\ phase \in {"Verified", "Published", "Refused"} /\ 1 \in active
    /\ reading' = TRUE /\ UNCHANGED <<phase, active, referenced, retired>>
FinishRead ==
    /\ reading /\ reading' = FALSE
    /\ UNCHANGED <<phase, active, referenced, retired>>

Plan ==
    /\ phase = "Verified"
    /\ phase' = IF Possible THEN "Admitting" ELSE "Refused"
    /\ UNCHANGED <<active, referenced, reading, retired>>
Retire(i) ==
    /\ phase = "Admitting" /\ ~Fits
    /\ i \in Eligible /\ \A j \in Eligible : i <= j
    /\ retired' = i /\ active' = active \ {i} /\ phase' = "Retired"
    /\ UNCHANGED <<referenced, reading>>
Unlink ==
    /\ phase = "Retired" /\ phase' = "Unlinked"
    /\ UNCHANGED <<active, referenced, reading, retired>>
Clear ==
    /\ phase = "Unlinked" /\ retired' = 0 /\ phase' = "Admitting"
    /\ UNCHANGED <<active, referenced, reading>>
Publish ==
    /\ phase = "Admitting" /\ Fits
    /\ active' = active \cup {New} /\ phase' = "Published"
    /\ UNCHANGED <<referenced, reading, retired>>
Crash ==
    /\ phase \in {"Admitting", "Retired", "Unlinked"} /\ phase' = "Recovering"
    /\ UNCHANGED <<active, referenced, reading, retired>>
Recover ==
    /\ phase = "Recovering" /\ retired' = 0 /\ phase' = "Verified"
    /\ UNCHANGED <<active, referenced, reading>>

Next == (\E i \in Old : Reference(i) \/ Retire(i)) \/ Read \/ FinishRead
        \/ Plan \/ Unlink \/ Clear \/ Publish \/ Crash \/ Recover
        \/ (phase \in {"Published", "Refused"} /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars
Safe == /\ Used <= Budget /\ referenced \subseteq active
        /\ (reading => 1 \in active) /\ retired \notin active
        /\ (phase = "Published" => New \in active /\ retired = 0)
======================================================================
