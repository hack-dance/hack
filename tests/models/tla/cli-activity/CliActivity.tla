----------------------------- MODULE CliActivity -----------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fault
VARIABLES phase, eligible, result, returned, locked, private, current, opened, writes
vars == <<phase, eligible, result, returned, locked, private, current, opened, writes>>

\* One stop. The complete handler must own any additional lifecycle work.
\* The command outcome is determined independently of its journal.
Init ==
    /\ phase = "select" /\ eligible \in BOOLEAN
    /\ result \in {0, 1, 143} /\ returned = result
    /\ locked \in BOOLEAN /\ private \in BOOLEAN
    /\ current = 0 /\ opened = 0 /\ writes = {}

Select ==
    /\ phase = "select"
    /\ phase' = IF eligible \/ Fault = "skip-handoff" THEN "record" ELSE "compat"
    /\ UNCHANGED <<eligible, result, returned, locked, private, current, opened, writes>>

\* A timeout admits an unlocked append, never an unlocked rotation.
\* The current generation may already have rotated when the write lands.
Open ==
    /\ phase = "record"
    /\ phase' = IF private \/ Fault = "unsafe" THEN "open" ELSE "dropped"
    /\ opened' = current
    /\ UNCHANGED <<eligible, result, returned, locked, private, current, writes>>

Rotate ==
    /\ phase \in {"open", "written"}
    /\ (~locked \/ Fault = "rotate-locked") /\ current < 2
    /\ current' = current + 1
    /\ UNCHANGED <<phase, eligible, result, returned, locked, private, opened, writes>>

Append ==
    /\ phase = "open"
    /\ phase' = "written" /\ writes' = writes \cup {opened}
    /\ UNCHANGED <<eligible, result, returned, locked, private, current, opened>>

\* The kept generation still counts as linked. Only an unlinked
\* descriptor permits another write of this record.
Check ==
    /\ phase = "written"
    /\ phase' = IF (opened + 1 < current /\ Fault # "retired")
                   \/ (Fault = "repeat" /\ opened < current)
                THEN "record" ELSE "saved"
    /\ UNCHANGED <<eligible, result, returned, locked, private, current, opened, writes>>

Fail ==
    /\ phase \in {"record", "open", "written"}
    /\ phase' = "dropped" /\ returned' = IF Fault = "change-exit" THEN 1 ELSE returned
    /\ UNCHANGED <<eligible, result, locked, private, current, opened, writes>>

Next == Select \/ Open \/ Rotate \/ Append \/ Check \/ Fail
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ phase \in {"select","compat","record","open","written","saved","dropped"}
    /\ opened \in 0..current /\ current \in 0..2
    /\ writes \subseteq 0..current /\ result \in {0,1,143} /\ returned \in {0,1,143}
    /\ {eligible, locked, private} \subseteq BOOLEAN
OneHandler == ~eligible => phase \in {"select","compat"}
BestEffort == returned = result
PrivateFile == writes # {} => private
Serialized == locked => current = 0
Visible == {generation \in writes : generation + 1 >= current}
Retained == phase = "saved" => Cardinality(Visible) >= 1
AtMostOnce == Cardinality(Visible) <= 1
=============================================================================
