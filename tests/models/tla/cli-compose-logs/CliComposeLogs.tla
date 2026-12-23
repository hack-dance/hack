--------------------------- MODULE CliComposeLogs ---------------------------
EXTENDS Naturals
CONSTANT Fault

\* One Docker reader. "implicit" has an inactive local logging stack.
\* "forced" cannot fall back. "other" belongs to the full handler.
VARIABLES mode, phase, closed, status, diagnostic, grace, result, ending
vars == <<mode, phase, closed, status, diagnostic, grace, result, ending>>
Pipes == {"stdout","stderr"}
Init ==
    /\ mode \in {"implicit","forced","other"} /\ phase = "select"
    /\ closed = {} /\ status = "running" /\ diagnostic = FALSE
    /\ grace = "unused" /\ result = "none" /\ ending = "none"

Select ==
    /\ phase = "select"
    /\ IF mode = "other" /\ Fault # "unsupported"
       THEN /\ phase' = "done" /\ result' = "transfer"
       ELSE /\ phase' = "launch" /\ result' = "none"
    /\ UNCHANGED <<mode,closed,status,diagnostic,grace,ending>>

\* A launch attempt commits this request even if spawn fails. A successful
\* spawn writes start before consuming either pipe.
Spawn ==
    /\ phase = "launch"
    /\ \/ /\ phase' = "done"
          /\ result' = IF Fault = "retry" THEN "transfer" ELSE "failed"
       \/ /\ phase' = "reading" /\ result' = "none"
    /\ UNCHANGED <<mode,closed,status,diagnostic,grace,ending>>

Close ==
    /\ phase = "reading"
    /\ \E p \in Pipes \ closed: closed' = closed \cup {p}
    /\ UNCHANGED <<mode,phase,status,diagnostic,grace,result,ending>>

\* The final diagnostic can arrive before or after the leader's exit.
Driver ==
    /\ phase = "reading" /\ "stderr" \notin closed /\ ~diagnostic
    /\ diagnostic' = TRUE
    /\ UNCHANGED <<mode,phase,closed,status,grace,result,ending>>

Exit ==
    /\ phase = "reading" /\ status = "running"
    /\ status' \in {"zero","nonzero"} /\ grace' = "active"
    /\ UNCHANGED <<mode,phase,closed,diagnostic,result,ending>>

\* A writer retained by another process cannot restart the grace period.
\* Expire stands for a poll that still lacks EOF at the deadline.
Expire ==
    /\ phase = "reading" /\ grace = "active" /\ closed # Pipes
    /\ grace' = IF Fault = "extend" THEN "restarted" ELSE "expired"
    /\ phase' = "done" /\ result' = "incomplete"
    /\ ending' = IF Fault = "timeout" THEN "eof" ELSE "none"
    /\ UNCHANGED <<mode,closed,status,diagnostic>>

Cancel ==
    /\ phase = "reading" /\ phase' = "done"
    /\ result' \in {"signal","closed-reader"}
    /\ ending' = IF (Fault = "signal" /\ result' = "signal") \/
                     (Fault = "closed-reader" /\ result' = "closed-reader")
                  THEN "eof" ELSE "none"
    /\ UNCHANGED <<mode,closed,status,diagnostic,grace>>

Finish ==
    /\ phase = "reading"
    /\ status # "running" \/ Fault = "no-exit"
    /\ "stdout" \in closed \/ Fault = "no-stdout"
    /\ "stderr" \in closed \/ Fault = "no-stderr"
    /\ phase' = "done"
    /\ result' = IF (mode = "implicit" \/ Fault = "forced")
                    /\ (status = "nonzero" \/ Fault = "zero")
                    /\ (diagnostic \/ Fault = "no-diagnostic") /\ Fault # "ignore"
                 THEN "disabled" ELSE "child"
    /\ ending' = IF status = "zero" \/ Fault = "wrong-code"
                 THEN "eof" ELSE IF result' = "disabled" THEN "exit:1" ELSE "exit:N"
    /\ UNCHANGED <<mode,closed,status,diagnostic,grace>>

Next == Select \/ Spawn \/ Close \/ Driver \/ Exit \/ Expire \/ Cancel \/ Finish
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ mode \in {"implicit","forced","other"}
    /\ phase \in {"select","launch","reading","done"}
    /\ closed \subseteq Pipes /\ status \in {"running","zero","nonzero"}
    /\ diagnostic \in BOOLEAN
    /\ grace \in {"unused","active","expired","restarted"}
    /\ result \in {"none","transfer","failed","incomplete","signal",
                  "closed-reader","disabled","child"}
    /\ ending \in {"none","eof","exit:1","exit:N"}
Ownership ==
    /\ (phase \in {"launch","reading"} => mode # "other")
    /\ (result = "transfer" => mode = "other")
Deadline == grace # "restarted"
Interrupted == (result \in {"incomplete","signal","closed-reader"}) => ending = "none"
Complete == ending # "none" => status # "running" /\ closed = Pipes
Fallback == result \in {"child","disabled"} =>
    ((result = "disabled") <=> (mode = "implicit" /\ diagnostic /\ status = "nonzero"))
ExitCode == result \in {"child","disabled"} =>
    ending = IF status = "zero" THEN "eof" ELSE IF result = "disabled" THEN "exit:1" ELSE "exit:N"
=============================================================================
