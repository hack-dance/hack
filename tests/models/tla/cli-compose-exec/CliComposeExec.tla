--------------------------- MODULE CliComposeExec ---------------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLES phase, selection, copy, updated, fresh, pending, warned, admission, outcome,
          probe, evidence, result
inputs == <<selection, copy, updated>>
vars == <<phase, inputs, fresh, pending, warned, admission, outcome,
          probe, evidence, result>>

\* A foreground command on one base or branch. A change means a recheck
\* would see different project, launch, env or generated files.
Init ==
    /\ phase = "check" /\ selection \in {"plain","changed","mismatch","unsupported"}
    /\ copy \in {"base", "branch"} /\ updated = FALSE
    /\ fresh = TRUE /\ pending = FALSE /\ warned = FALSE
    /\ admission = "none" /\ outcome = "none" /\ probe = "none"
    /\ evidence = "none" /\ result = "none"

Change ==
    /\ phase # "done" /\ fresh /\ fresh' = FALSE
    /\ UNCHANGED <<phase, inputs, pending, warned, admission, outcome,
                    probe, evidence, result>>
Signal ==
    /\ phase # "done" /\ ~pending /\ pending' = TRUE
    /\ UNCHANGED <<phase, inputs, fresh, warned, admission, outcome,
                    probe, evidence, result>>

\* An attempt to update local usage commits a branch command, including
\* a best-effort failure. The check before this action can still transfer.
RecordUsage ==
    /\ phase = "check" /\ fresh /\ ~pending
    /\ copy = "branch" \/ Fault = "base"
    /\ selection # "unsupported" \/ Fault = "early"
    /\ phase' = "recorded" /\ updated' = TRUE
    /\ UNCHANGED <<selection, copy, fresh, pending, warned, admission,
                   outcome, probe, evidence, result>>

Ready == phase = "recorded" \/ (phase = "check" /\ (copy = "base" \/ Fault = "skip-usage"))

\* A warning commits output. Check again after a potentially blocked write.
Warn ==
    /\ Ready /\ selection = "changed" /\ fresh /\ ~pending
    /\ phase' = "warning" /\ warned' = TRUE
    /\ UNCHANGED <<inputs, fresh, pending, admission, outcome, probe,
                    evidence, result>>
Decline ==
    /\ phase \in {"check","recorded","warning"}
    /\ pending \/ ~fresh \/ selection = "unsupported" \/ (selection = "mismatch" /\ Ready)
    /\ phase' = "done"
    /\ result' = CASE pending -> "signal"
                    [] warned -> IF Fault = "warning" THEN "compat" ELSE "error"
                    [] updated /\ ~fresh -> IF Fault = "replay-usage" THEN "compat" ELSE "error"
                    [] selection = "mismatch" /\ fresh -> "refused"
                    [] OTHER -> "compat"
    /\ UNCHANGED <<inputs, fresh, pending, warned, admission, outcome,
                    probe, evidence>>

\* Admission is the last observation before spawn. A later change is
\* possible. This does not model a lock over the child's filesystem reads.
Dispatch ==
    /\ Ready \/ phase = "warning"
    /\ selection = "plain" \/ warned \/ (selection = "mismatch" /\ Fault = "overlay")
    /\ fresh \/ (~warned /\ Fault = "stale") \/ (warned /\ Fault = "after-warning")
       \/ (phase = "recorded" /\ Fault = "after-usage")
    /\ ~pending \/ Fault = "cancel"
    /\ admission' = CASE ~fresh -> "stale" [] pending -> "cancelled" [] OTHER -> "valid"
    /\ phase' = "attempt"
    /\ UNCHANGED <<inputs, fresh, pending, warned, outcome, probe, evidence, result>>
Return ==
    /\ phase = "attempt" /\ outcome' \in {"failed-spawn","success","one","other"}
    /\ phase' = "returned"
    /\ UNCHANGED <<inputs, fresh, pending, warned, admission, probe, evidence, result>>

\* Exit 1 may be the application's own status. Observe the target only
\* for that code, and only if it still belongs to this invocation.
Inspect ==
    /\ phase = "returned" /\ ~pending
    /\ outcome = "one" \/ (outcome = "other" /\ Fault = "wrong-exit")
    /\ fresh \/ Fault = "old-project"
    /\ probe' = IF fresh THEN "current" ELSE "stale"
    /\ phase' = "listing"
    /\ UNCHANGED <<inputs, fresh, pending, warned, admission, outcome, evidence, result>>
Finish ==
    /\ phase = "returned" /\ (pending \/ ~fresh \/ outcome # "one")
    /\ phase' = "done"
    /\ result' = CASE pending /\ (Fault # "ignore" \/ outcome # "other") -> "signal"
                    [] outcome = "other" /\ Fault = "changed-exit" -> "error"
                    [] outcome = "failed-spawn" /\ Fault = "retry" -> "compat"
                    [] outcome = "failed-spawn" -> "error"
                    [] OTHER -> "child"
    /\ UNCHANGED <<inputs, fresh, pending, warned, admission, outcome, probe, evidence>>
Explain ==
    /\ phase = "listing" /\ evidence' \in {"unknown","running","stopped"}
    /\ phase' = "done"
    /\ result' = CASE pending -> "signal"
                    [] ~fresh /\ Fault # "replacement" -> "child"
                    [] evidence' = "unknown" /\ Fault # "incomplete" -> "error"
                    [] evidence' = "running" /\ Fault # "running" -> "child"
                    [] OTHER -> "hint"
    /\ UNCHANGED <<inputs, fresh, pending, warned, admission, outcome, probe>>

Next == Change \/ Signal \/ RecordUsage \/ Warn \/ Decline \/ Dispatch \/ Return \/ Inspect \/ Finish \/ Explain
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ phase \in {"check","recorded","warning","attempt","returned","listing","done"}
    /\ selection \in {"plain","changed","mismatch","unsupported"}
    /\ copy \in {"base", "branch"}
    /\ {fresh,pending,warned,updated} \subseteq BOOLEAN
    /\ admission \in {"none","valid","cancelled","stale"}
    /\ outcome \in {"none","failed-spawn","success","one","other"}
    /\ probe \in {"none","current","stale"}
    /\ evidence \in {"none","running","stopped","unknown"}
    /\ result \in {"none","signal","compat","error","refused","child","hint"}
Admitted == admission # "none" => (admission = "valid" /\ selection \in {"plain","changed"})
Once == result = "compat" => (admission = "none" /\ ~warned /\ ~updated)
Usage ==
    /\ updated => copy = "branch" /\ selection # "unsupported"
    /\ (admission # "none" \/ warned \/ result = "refused") => (updated <=> copy = "branch")
Scoped == probe # "none" => (probe = "current" /\ outcome = "one")
Confirmed == result = "hint" => (fresh /\ evidence = "stopped" /\ outcome = "one")
Interrupted == phase = "done" /\ pending => result = "signal"
Preserved == phase = "done" /\ ~pending /\ outcome \in {"success","other"} => result = "child"
=============================================================================
