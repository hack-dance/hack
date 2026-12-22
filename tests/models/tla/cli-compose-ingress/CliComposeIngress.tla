------------------------- MODULE CliComposeIngress -------------------------
EXTENDS Naturals
CONSTANT Fault

\* One foreground run with internal DNS enabled, one global stack and
\* one optional recorded pair. Configuration and Docker replies are
\* already classified. A fresh read supplies both services, even when
\* an explicit environment address wins for one of them.
VARIABLES source, phase, hit, probes, evidence, current, record, override,
          starts, child, result, refreshed
vars == <<source, phase, hit, probes, evidence, current, record, override,
          starts, child, result, refreshed>>
Origin == {"trusted","missing","unsettled","generation","engine","invalid"}
Reply == {"same","changed","partial","gone","transport","error"}
Old == IF source = "missing" THEN "absent" ELSE "original"
Both == evidence \in {"same","changed"}
Complete == IF Both THEN "written"
            ELSE IF evidence \in {"partial","gone"} THEN "absent" ELSE Old
NeedsRefresh == evidence \in {"changed","partial","gone","transport"}

Init ==
    /\ source \in Origin /\ phase = "select" /\ hit = FALSE
    /\ probes = 0 /\ evidence = "none" /\ current = TRUE
    /\ record = Old /\ override = "none" /\ starts = 0
    /\ child = "none" /\ result = "none" /\ refreshed = FALSE

Select ==
    /\ phase = "select"
    /\ hit' = (source = "trusted" \/ Fault = source)
    /\ phase' = IF hit' THEN "prepare" ELSE "read"
    /\ UNCHANGED <<source, probes, evidence, current, record, override,
                   starts, child, result, refreshed>>

Read ==
    /\ phase = "read" /\ phase' = "observed" /\ probes' = probes + 1
    /\ evidence' \in Reply /\ current' \in BOOLEAN
    /\ UNCHANGED <<source, hit, record, override, starts, child, result, refreshed>>

\* A changed directory, generation, launcher context or previous record
\* observed before publication cannot be replaced by this observation.
Commit ==
    /\ phase = "observed"
    /\ IF (~current /\ Fault # "overwrite") \/ evidence = "error"
       THEN /\ phase' = "done" /\ record' = record
            /\ result' = IF Fault = "replay" THEN "transfer"
                          ELSE IF child = "none" THEN "error" ELSE child
       ELSE /\ phase' = IF starts = 0 THEN "prepare" ELSE "refresh"
            /\ record' = CASE Fault = "forget" /\ evidence = "transport" -> "absent"
                           [] Fault = "partial" /\ evidence = "partial" -> "written"
                           [] Fault = "retain" /\ evidence = "gone" -> "original"
                           [] OTHER -> Complete
            /\ result' = "none"
    /\ UNCHANGED <<source, hit, probes, evidence, current, override,
                   starts, child, refreshed>>

Prepare ==
    /\ phase = "prepare" /\ phase' = "ready"
    /\ override' = IF hit THEN "original"
                    ELSE IF evidence \in {"gone","transport"} /\ Fault # "unused" THEN "none"
                    ELSE "fresh"
    /\ UNCHANGED <<source, hit, probes, evidence, current, record,
                   starts, child, result, refreshed>>

Dispatch ==
    /\ phase = "ready" /\ current' \in BOOLEAN
    /\ IF current' \/ Fault = "drift"
       THEN /\ phase' = "returned" /\ starts' = 1 /\ child' \in {"ok","failed"}
            /\ result' = "none"
       ELSE /\ phase' = "done" /\ starts' = 0 /\ child' = "none" /\ result' = "error"
    /\ UNCHANGED <<source, hit, probes, evidence, record, override, refreshed>>

Return ==
    /\ phase = "returned"
    /\ IF (hit /\ child = "failed") \/ (Fault = "again" /\ ~hit /\ child = "failed")
          \/ (Fault = "success" /\ hit /\ child = "ok")
       THEN /\ phase' = "read" /\ result' = "none"
       ELSE /\ phase' = "done" /\ result' = child
    /\ UNCHANGED <<source, hit, probes, evidence, current, record,
                   override, starts, child, refreshed>>

\* A failed refresh, including a competing edit, cannot replace the
\* command's result. A repair is for the next invocation only.
Refresh ==
    /\ phase = "refresh" /\ phase' = "done" /\ current' \in BOOLEAN
    /\ refreshed' = (NeedsRefresh /\ (current' \/ Fault = "winner") /\ Fault # "skip")
    /\ override' = IF ~refreshed' THEN override
                    ELSE IF evidence \in {"gone","transport"} THEN "none" ELSE "fresh"
    /\ starts' = IF Fault = "retry" /\ refreshed' THEN 2 ELSE starts
    /\ result' = IF Fault = "mask" THEN "ok" ELSE child
    /\ UNCHANGED <<source, hit, probes, evidence, record, child>>

Cancel ==
    /\ phase \in {"read","observed","ready"} /\ child = "none"
    /\ phase' = "done" /\ result' = "cancel"
    /\ starts' = IF Fault = "late" THEN 1 ELSE 0
    /\ UNCHANGED <<source, hit, probes, evidence, current, record, override, child, refreshed>>

Next == Select \/ Read \/ Commit \/ Prepare \/ Dispatch \/ Return \/ Refresh \/ Cancel
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ source \in Origin /\ phase \in {"select","read","observed","prepare","ready","returned","refresh","done"}
    /\ hit \in BOOLEAN /\ current \in BOOLEAN /\ probes \in 0..2
    /\ evidence \in Reply \cup {"none"} /\ record \in {"original","absent","written"}
    /\ override \in {"original","fresh","none"} /\ starts \in 0..2
    /\ child \in {"none","ok","failed"} /\ refreshed \in BOOLEAN
    /\ result \in {"none","ok","failed","error","transfer","cancel"}
Trusted == hit => source = "trusted"
Protected == phase \in {"prepare","refresh"} => current
Proof == phase \in {"prepare","refresh"} /\ probes > 0 => record = Complete
NoReplay == result # "transfer"
Plan == phase = "ready" => (override = IF hit THEN "original" ELSE
                           IF evidence \in {"gone","transport"} THEN "none" ELSE "fresh")
Recheck == phase = "returned" => current
OneRead == probes <= 1
OnlyFailure == phase = "read" /\ starts = 1 => child = "failed"
Once == starts <= 1
Status == phase = "done" /\ child # "none" => result = child
Winner == refreshed => current
NextUse == phase = "done" /\ hit /\ child = "failed" /\ NeedsRefresh /\ current => refreshed
Cancelled == result = "cancel" => starts = 0
=============================================================================
