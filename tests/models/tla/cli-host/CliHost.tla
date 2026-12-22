------------------------------ MODULE CliHost ------------------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLES phase, fresh, launched, child, cancel, target, swept, receipt,
          result, observation, current, retired
vars == <<phase, fresh, launched, child, cancel, target, swept, receipt,
          result, observation, current, retired>>

\* One nonterminal invocation and one group. A slow observer can succeed
\* or fail on either side of exit. It never owns cancellation or reaping.
Init ==
    /\ phase = "prepare" /\ fresh \in BOOLEAN /\ launched = FALSE
    /\ child = "absent" /\ cancel = "none" /\ target = "none" /\ swept = FALSE
    /\ receipt = "pending" /\ result = "unset" /\ observation = "none"
    /\ current = "none" /\ retired = "none"

Launch ==
    /\ phase = "prepare"
    /\ launched' = (fresh \/ Fault = "stale")
    /\ phase' = IF launched' THEN "active" ELSE "compat"
    /\ child' = IF launched' THEN "live" ELSE "absent"
    /\ UNCHANGED <<fresh, cancel, target, swept, receipt, result, observation,
                    current, retired>>
RecordStart ==
    /\ phase = "active" /\ receipt = "pending"
    /\ receipt' \in {"running","failed"}
    /\ UNCHANGED <<phase, fresh, launched, child, cancel, target, swept, result,
                    observation, current, retired>>
Cancel ==
    /\ phase = "active" /\ cancel = "none"
    /\ (child = "live" \/ (child = "reaped" /\ Fault = "reaped"))
    /\ cancel' \in {"signal","timeout"}
    /\ target' = CASE Fault = "caller" -> "caller"
                    [] child = "reaped" -> "late"
                    [] OTHER -> "owned"
    /\ UNCHANGED <<phase, fresh, launched, child, swept, receipt, result,
                    observation, current, retired>>
Exit ==
    /\ phase = "active" /\ child = "live" /\ child' = "exited"
    /\ UNCHANGED <<phase, fresh, launched, cancel, target, swept, receipt, result,
                    observation, current, retired>>
\* On grace expiry, a second signal, or an early leader exit. Sending
\* SIGKILL to the group is not proof that every descendant has exited.
Sweep ==
    /\ phase = "active" /\ child \in {"live","exited"}
    /\ cancel # "none" /\ ~swept /\ swept' = TRUE
    /\ target' = IF Fault = "leader" THEN "pid" ELSE "owned"
    /\ UNCHANGED <<phase, fresh, launched, child, cancel, receipt, result,
                    observation, current, retired>>
Reap ==
    /\ phase = "active" /\ child = "exited"
    /\ (cancel = "none" \/ swept \/ Fault = "no-sweep")
    /\ child' = "reaped"
    /\ UNCHANGED <<phase, fresh, launched, cancel, target, swept, receipt,
                    result, observation, current, retired>>
Expected == IF cancel = "none" THEN "child" ELSE cancel
Complete ==
    /\ phase = "active" /\ child = "reaped" /\ receipt # "pending"
    /\ IF receipt = "running" THEN receipt' \in {"finished", "running"}
       ELSE receipt' = receipt
    /\ result' = CASE Fault = "storage" /\ receipt' = "failed" -> "error"
                    [] Fault = "timeout" /\ cancel = "timeout" -> "child"
                    [] OTHER -> Expected
    /\ phase' = IF Fault = "handoff" THEN "compat" ELSE "done"
    /\ UNCHANGED <<fresh, launched, child, cancel, target, swept, observation,
                    current, retired>>
LoseWrapper ==
    /\ phase = "active" /\ receipt = "running" /\ phase' = "lost"
    /\ UNCHANGED <<fresh, launched, child, cancel, target, swept, receipt,
                    result, observation, current, retired>>

\* A later read cannot signal. An absent process, a PID with unknown
\* measurements and a complete identity match have different meanings.
Inspect ==
    /\ phase \in {"done","lost"} /\ receipt = "running"
    /\ phase' = "read" /\ observation' \in {"live","unknown","gone"}
    /\ current' \in {"same","newer","removed"}
    /\ target' = IF Fault = "saved-pid" THEN "saved" ELSE target
    /\ UNCHANGED <<fresh, launched, child, cancel, swept, receipt, result, retired>>
Reconcile ==
    /\ phase = "read" /\ phase' = "checked"
    /\ retired' = IF ((observation = "gone" \/ (observation = "unknown" /\ Fault = "incomplete"))
                      /\ (current = "same" \/ Fault = "replacement"))
                  THEN "interrupted" ELSE "none"
    /\ UNCHANGED <<fresh, launched, child, cancel, target, swept, receipt,
                    result, observation, current>>
Expire ==
    /\ phase \in {"checked","done","lost"}
    /\ (receipt = "finished" \/ retired = "interrupted"
        \/ (receipt = "running" /\ Fault = "expire-running"))
    /\ phase' = "expired"
    /\ UNCHANGED <<fresh, launched, child, cancel, target, swept, receipt,
                    result, observation, current, retired>>

Next == Launch \/ RecordStart \/ Cancel \/ Exit \/ Sweep \/ Reap \/ Complete
        \/ LoseWrapper \/ Inspect \/ Reconcile \/ Expire
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ phase \in {"prepare","compat","active","done","lost","read","checked","expired"}
    /\ {fresh,launched,swept} \subseteq BOOLEAN
    /\ child \in {"absent","live","exited","reaped"}
    /\ cancel \in {"none","signal","timeout"}
    /\ target \in {"none","owned","pid","caller","late","saved"}
    /\ receipt \in {"pending","running","finished","failed"}
    /\ result \in {"unset","child","signal","timeout","error"}
    /\ observation \in {"none","live","unknown","gone"}
    /\ current \in {"none","same","newer","removed"}
    /\ retired \in {"none","interrupted"}
Admitted == launched => fresh
Once == phase = "compat" => ~launched
Scoped == target \in {"none","owned"}
Cleaned == child = "reaped" /\ cancel # "none" => swept
Preserved == result # "unset" => (child = "reaped" /\ result = Expected)
Confirmed == retired = "interrupted" => observation = "gone" /\ current = "same"
Retained == phase = "expired" => receipt = "finished" \/ retired = "interrupted"
=============================================================================
