---------------------------- MODULE FailedStartRetry ----------------------------
EXTENDS Naturals

\* One ordinary up sees graph_foreground_owner_running for a retained run.
\* A failure during warming can explain the refusal, never authorize a restore.
CONSTANTS Retry, CheckAgain
VARIABLES step, owner, mapped, canceled, reads
vars == <<step, owner, mapped, canceled, reads>>

Init ==
    /\ step = "inspect"
    /\ owner \in {"live", "unknown", "cleaning", "stopped"}
    /\ mapped = TRUE
    /\ canceled = FALSE
    /\ reads = 0

\* "cleaning" includes failure publication before the phase changes.
\* It and "stopped" require an exact complete receipt and matching failure.
\* "unknown" includes a mismatch or missing evidence.
Finishing == owner \in {"cleaning", "stopped", "retired"}
Active == step \notin {"selected", "refused"}

\* The failure survives the stop. A stopped owner can still be published.
Finish ==
    /\ owner \in {"cleaning", "stopped"}
    /\ owner' = IF owner = "cleaning" THEN "stopped" ELSE "retired"
    /\ UNCHANGED <<step, mapped, canceled, reads>>

Replace ==
    /\ mapped
    /\ mapped' = FALSE
    /\ UNCHANGED <<step, owner, canceled, reads>>

Cancel ==
    /\ ~canceled
    /\ canceled' = TRUE
    /\ UNCHANGED <<step, owner, mapped, reads>>

Inspect ==
    /\ step = "inspect"
    /\ step' = IF Retry /\ Finishing THEN "check" ELSE "refused"
    /\ UNCHANGED <<owner, mapped, canceled, reads>>

Check ==
    /\ step = "check"
    /\ step' = IF mapped /\ ~canceled THEN "read" ELSE "refused"
    /\ UNCHANGED <<owner, mapped, canceled, reads>>

\* A successful preflight checked the retired publication under the lease.
\* Two observations model bounded polling, with expiry also possible in flight.
Preflight ==
    /\ step = "read"
    /\ reads' = reads + 1
    /\ step' = IF canceled THEN "refused"
               ELSE IF owner = "retired" THEN "verify"
               ELSE IF reads = 0 THEN "check" ELSE "refused"
    /\ UNCHANGED <<owner, mapped, canceled>>

Verify ==
    /\ step = "verify"
    /\ step' = IF ~canceled /\ (mapped \/ ~CheckAgain) THEN "selected" ELSE "refused"
    /\ UNCHANGED <<owner, mapped, canceled, reads>>

Next == Active /\ (Finish \/ Replace \/ Cancel \/ Inspect \/ Check \/ Preflight \/ Verify)
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ step \in {"inspect", "check", "read", "verify", "selected", "refused"}
    /\ owner \in {"live", "unknown", "cleaning", "stopped", "retired"}
    /\ mapped \in BOOLEAN /\ canceled \in BOOLEAN /\ reads \in 0..2

OnlyFailedStop == reads > 0 => Finishing
FreshSelection == step = "selected" => (mapped /\ ~canceled /\ reads > 0 /\ owner = "retired")
\* With no interruption the initial refusal alone cannot end an eligible retry.
NoStaleRefusal == (step = "refused" /\ reads = 0 /\ mapped /\ ~canceled) => ~Finishing
\* Reachability control: the first retry can still see the owner, then succeed.
NeverSelectedOnRetry == ~(step = "selected" /\ reads = 2)
=============================================================================
