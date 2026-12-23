---------------------------- MODULE CliTerminal ----------------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLES phase, fresh, foreground, signal, launched, target, reply, eof,
          reaped, restore, probe, notice, result
vars == <<phase, fresh, foreground, signal, launched, target, reply, eof,
          reaped, restore, probe, notice, result>>

\* One selected invocation. Changes before the final checks can invalidate
\* the run, environment or foreground group. After launch the guest may run.
Init ==
    /\ phase = "prepare" /\ fresh = TRUE /\ foreground = TRUE /\ signal = "none"
    /\ launched = FALSE /\ target = "none" /\ reply = "missing" /\ eof = FALSE
    /\ reaped = FALSE /\ restore = "pending" /\ probe = "none"
    /\ notice = "none" /\ result = "unset"
Change ==
    /\ phase = "prepare"
    /\ \/ /\ fresh /\ fresh' = FALSE /\ UNCHANGED foreground
       \/ /\ foreground /\ foreground' = FALSE /\ UNCHANGED fresh
    /\ UNCHANGED <<phase, signal, launched, target, reply, eof, reaped,
                    restore, probe, notice, result>>
Interrupt ==
    /\ phase \in {"prepare", "live", "exited", "restored", "observed"}
    /\ signal = "none" /\ signal' = IF launched THEN "after" ELSE "before"
    /\ target' = IF phase = "live"
                 THEN IF Fault = "shared-group" THEN "group" ELSE "child"
                 ELSE target
    /\ UNCHANGED <<phase, fresh, foreground, launched, reply, eof, reaped,
                    restore, probe, notice, result>>
Dispatch ==
    /\ phase = "prepare"
    /\ launched' = ((fresh \/ Fault = "stale") /\
                    (foreground \/ Fault = "background") /\
                    (signal = "none" \/ Fault = "cancel-before"))
    /\ phase' = IF launched' THEN "live" ELSE "declined"
    /\ UNCHANGED <<fresh, foreground, signal, target, reply, eof, reaped,
                    restore, probe, notice, result>>

\* A final line, EOF and reaping are different observations. A line may be
\* drained from the socket after exit, or a descendant may hold it open.
Reports == {"completed", "retained", "foreign", "refused", "uncertain"}
Receive ==
    /\ phase = "live" /\ ~eof /\ reply = "missing" /\ target = "none"
    /\ reply' \in Reports
    /\ UNCHANGED <<phase, fresh, foreground, signal, launched, target,
                    eof, reaped, restore, probe, notice, result>>
Close ==
    /\ phase = "live" /\ ~eof /\ eof' = TRUE
    /\ UNCHANGED <<phase, fresh, foreground, signal, launched, target,
                    reply, reaped, restore, probe, notice, result>>
Reap ==
    /\ phase = "live" /\ phase' = "exited" /\ reaped' = TRUE
    /\ UNCHANGED <<fresh, foreground, signal, launched, target, reply,
                    eof, restore, probe, notice, result>>
Restore ==
    /\ (phase = "exited" \/ (phase = "live" /\ eof /\ Fault = "early-restore"))
    /\ phase' = "restored"
    /\ IF Fault = "skip-restore" THEN restore' = "pending"
       ELSE restore' \in {"ok", "failed"}
    /\ UNCHANGED <<fresh, foreground, signal, launched, target, reply,
                    eof, reaped, probe, notice, result>>

Complete == target = "none" /\ eof /\ reply \in {"completed", "retained"}
NeedsProbe == ~Complete /\ ~(target = "none" /\ eof /\ reply = "refused")
Observe ==
    /\ phase = "restored"
    /\ phase' = IF NeedsProbe /\ Fault = "replay" THEN "declined" ELSE "observed"
    /\ IF NeedsProbe THEN probe' \in {"empty", "same", "other", "unavailable"}
       ELSE probe' = "none"
    /\ notice' = CASE probe' = "none" -> "none"
                    [] probe' = "empty" -> "absent"
                    [] probe' = "same" -> "present"
                    [] OTHER -> IF probe' = "other" /\ Fault = "other-session"
                                THEN "present" ELSE "unknown"
    /\ UNCHANGED <<fresh, foreground, signal, launched, target, reply, eof,
                    reaped, restore, result>>

\* Success models a validated zero exit. A retained successful completion
\* still counts. An empty receipt query cannot prove an exit or non-execution.
Finish ==
    /\ phase = "observed" /\ phase' = "done"
    /\ result' =
        IF signal = "after" /\ Fault # "cancel-after" THEN "canceled"
        ELSE IF (restore = "ok" \/ Fault = "restore-error") /\
                ((Complete /\ ~(reply = "retained" /\ Fault = "retained")) \/
                 (reply = "foreign" /\ eof /\ Fault = "foreign") \/
                 (reply = "completed" /\ ~eof /\ Fault = "unclosed") \/
                 (reply = "missing" /\ probe = "empty" /\ Fault = "lost"))
             THEN "success" ELSE "failure"
    /\ UNCHANGED <<fresh, foreground, signal, launched, target, reply, eof,
                    reaped, restore, probe, notice>>
Next == Change \/ Interrupt \/ Dispatch \/ Receive \/ Close \/ Reap \/ Restore \/ Observe \/ Finish
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ phase \in {"prepare","live","declined","exited","restored","observed","done"}
    /\ {fresh,foreground,launched,eof,reaped} \subseteq BOOLEAN
    /\ signal \in {"none","before","after"} /\ target \in {"none","child","group"}
    /\ reply \in Reports \cup {"missing"} /\ restore \in {"pending","ok","failed"}
    /\ probe \in {"none","empty","same","other","unavailable"}
    /\ notice \in {"none","absent","present","unknown"}
    /\ result \in {"unset","success","failure","canceled"}
Admitted == launched => fresh /\ foreground /\ signal # "before"
Scoped == target # "group"
Once == phase = "declined" => ~launched
Restored == phase \in {"restored","observed","done"} => reaped /\ restore # "pending"
Correlated ==
    /\ (notice = "absent" => probe = "empty")
    /\ (notice = "present" => probe = "same")
    /\ (phase \in {"observed","done"} => ((probe # "none") = NeedsProbe))
Confirmed == result = "success" => Complete /\ restore = "ok"
Preserved == phase = "done" /\ signal = "none" /\ Complete /\ restore = "ok"
             => result = "success"
Canceled == phase = "done" /\ signal = "after" => result = "canceled"
============================================================================
