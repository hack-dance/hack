------------------------- MODULE CliComposeOwnership -------------------------
EXTENDS Naturals
CONSTANT Fault

\* A desktop key and one request. The captured listing includes stopped
\* containers. "mixed" has one owned and one foreign selected replica.
VARIABLES op, key, phase, first, listing, last, current, result
args == <<op, key>>
vars == <<args, phase, first, listing, last, current, result>>
Rows == {"empty", "owned", "other", "oneOff", "foreign", "mixed",
         "unknown", "invalid", "failed"}
Eligible == listing \in {"empty", "owned", "other", "oneOff"}
Accept ==
    \/ Eligible /\ ~(Fault = "other" /\ listing = "other")
                /\ ~(Fault = "oneOff" /\ listing = "oneOff")
                /\ ~(Fault = "empty" /\ listing = "empty")
    \/ Fault = listing /\ listing \in {"mixed", "foreign", "unknown", "invalid", "failed"}

Init ==
    /\ op \in {"logs", "exec"} /\ key \in {"exact", "stale", "ambiguous"}
    /\ phase = "select"
    /\ first = "none" /\ listing = "none" /\ last = "none"
    /\ current = TRUE /\ result = "none"

Select ==
    /\ phase = "select"
    /\ IF key = "exact" \/ (Fault = "stale" /\ key = "stale")
       THEN /\ phase' = "verify" /\ result' = "none"
       ELSE /\ phase' = "done"
            /\ result' = IF key = "stale" THEN "refused" ELSE "transfer"
    /\ UNCHANGED <<args, first, listing, last, current>>

\* "ok" includes a launch with no recorded fingerprint to check.
Verify ==
    /\ phase = "verify" /\ first' \in {"ok", "refused"}
    /\ IF first' = "ok" \/ Fault = "first"
       THEN /\ phase' = "list" /\ result' = "none"
       ELSE /\ phase' = "done" /\ result' = "engine"
    /\ UNCHANGED <<args, listing, last, current>>

List ==
    /\ phase = "list" /\ listing' \in Rows
    /\ phase' = IF op = "logs" /\ ~(Fault = "skip" /\ listing' = "failed")
                 THEN "verifyAgain" ELSE "decide"
    /\ UNCHANGED <<args, first, last, current, result>>

\* A failed log listing still has to pass through the second check.
VerifyAgain ==
    /\ phase = "verifyAgain" /\ last' \in {"ok", "refused"}
    /\ IF last' = "refused" /\ Fault # "last"
       THEN /\ phase' = "done" /\ result' = "engine"
       ELSE /\ phase' = "decide" /\ result' = "none"
    /\ UNCHANGED <<args, first, listing, current>>

Decide ==
    /\ phase = "decide"
    /\ phase' = IF Accept THEN "recheck" ELSE "done"
    /\ result' = IF Accept THEN "none"
                 ELSE IF Fault = "replay" THEN "transfer" ELSE "refused"
    /\ UNCHANGED <<args, first, listing, last, current>>

\* The recheck sees the project, launch and relevant files as one snapshot.
Dispatch ==
    /\ phase = "recheck" /\ current' \in BOOLEAN /\ phase' = "done"
    /\ result' = IF current' \/ Fault = "change" THEN "dispatch" ELSE "refused"
    /\ UNCHANGED <<args, first, listing, last>>

Cancel ==
    /\ phase \in {"list", "verifyAgain", "decide", "recheck"}
    /\ phase' = "done"
    /\ result' = IF Fault = "signal" THEN "transfer" ELSE "signal"
    /\ UNCHANGED <<args, first, listing, last, current>>

Next == Select \/ Verify \/ List \/ VerifyAgain \/ Decide \/ Dispatch \/ Cancel
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ phase \in {"select", "verify", "list", "verifyAgain", "decide", "recheck", "done"}
    /\ first \in {"none", "ok", "refused"} /\ listing \in Rows \cup {"none"}
    /\ last \in {"none", "ok", "refused"} /\ current \in BOOLEAN
    /\ result \in {"none", "transfer", "engine", "refused", "dispatch", "signal"}
Exact == phase \notin {"select", "done"} => key = "exact"
Engine ==
    /\ phase = "list" => first = "ok"
    /\ phase = "decide" /\ op = "logs" => last = "ok"
Ownership == phase = "recheck" => Eligible
Scope == result = "refused" /\ Eligible => ~current
Fresh == result = "dispatch" => current
NoReplay == result = "transfer" => key = "ambiguous" /\ first = "none"
=============================================================================
