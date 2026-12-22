----------------------- MODULE CliCommandTimings -----------------------
EXTENDS Naturals
CONSTANT Fault

\* At most one read-only provider request and one live owner stop. The
\* request outcome and final command outcome are separate observations.
VARIABLES input, mode, phase, probe, stops, result, event, file, root, display
vars == <<input,mode,phase,probe,stops,result,event,file,root,display>>
Status == {"absent","observed","stopped","drift"}
Down == {"empty","budget","refused","confirmed","unknown"}
Requests == {"observed","stopped","drift","refused","confirmed","unknown"}
Sends == {"confirmed","unknown"}
Failed == {"budget","drift","unknown"}
Offered == mode \in {"file","both"}
Print == mode \in {"display","both"}
Error == input \in Failed
Collision == event \in {"exists","replaced"}
Init ==
    /\ input \in Status \cup Down
    /\ mode \in {"off","display","file","both"}
    /\ phase = "prepared" /\ probe = "none" /\ stops = 0
    /\ result = "pending" /\ event = "same" /\ file = "none"
    /\ root = "none" /\ display = "none"

Inspect ==
    /\ phase = "prepared" /\ phase' = "observed"
    /\ probe' = CASE input \notin Requests -> "none"
                  [] input = "stopped" -> "error"
                  [] OTHER -> "ok"
    /\ file' = IF Fault = "early" /\ Offered THEN "created" ELSE "none"
    /\ UNCHANGED <<input,mode,stops,result,event,root,display>>

\* A refused connection sends no request. An unconfirmed response after
\* dispatch cannot transfer to recovery. The owner may already have stopped.
Decide ==
    /\ phase = "observed"
    /\ stops' = IF input \in Sends THEN 1 ELSE 0
    /\ IF input = "refused" \/ (Fault = "retry" /\ input = "unknown")
       THEN /\ phase' = "done" /\ result' = "transfer"
       ELSE /\ phase' = "committed" /\ result' = IF Error THEN "error" ELSE "ok"
    /\ UNCHANGED <<input,mode,probe,event,file,root,display>>

\* Sample a cancellation or destination change after selection, before
\* attempting exclusive creation. A later failure can leave a partial file.
Change ==
    /\ phase = "committed" /\ phase' = "publish"
    /\ event' \in IF Offered THEN {"same","exists","replaced","write","cancel"}
                  ELSE {"same","cancel"}
    /\ UNCHANGED <<input,mode,probe,stops,result,file,root,display>>

Publish ==
    /\ phase = "publish" /\ phase' = "render"
    /\ file' = CASE ~Offered -> "none"
                 [] event = "cancel" /\ Fault # "cancel" -> "none"
                 [] Collision /\ Fault # event -> "warning"
                 [] event = "write" -> "partial"
                 [] OTHER -> "created"
    /\ root' = CASE event = "cancel" \/ Collision -> "none"
                 [] mode = "off" /\ Fault # "disabled" -> "none"
                 [] Fault = "probe" /\ probe = "error" -> "error"
                 [] Fault = "drift" /\ input = "drift" -> "ok"
                 [] OTHER -> result
    /\ result' = CASE event = "cancel" -> "cancelled"
                   [] event = "write" /\ Fault = "write" -> "transfer"
                   [] OTHER -> result
    /\ UNCHANGED <<input,mode,probe,stops,event,display>>

Render ==
    /\ phase = "render" /\ phase' = "done"
    /\ display' = CASE ~Print \/ event = "cancel" -> "none"
                    [] Collision /\ Fault # "warning" -> "none"
                    [] Fault = "inline" -> "stdout"
                    [] Error /\ Fault # "order" -> "before"
                    [] OTHER -> "after"
    /\ UNCHANGED <<input,mode,probe,stops,result,event,file,root>>
Next == Inspect \/ Decide \/ Change \/ Publish \/ Render
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ input \in Status \cup Down /\ mode \in {"off","display","file","both"}
    /\ phase \in {"prepared","observed","committed","publish","render","done"}
    /\ probe \in {"none","ok","error"} /\ stops \in 0..1
    /\ result \in {"pending","ok","error","transfer","cancelled"}
    /\ event \in {"same","exists","replaced","write","cancel"}
    /\ file \in {"none","created","warning","partial"}
    /\ root \in {"none","ok","error"} /\ display \in {"none","before","after","stdout"}
Delayed == phase \in {"prepared","observed","committed","publish"} => file = "none"
Transfer == result = "transfer" =>
    input = "refused" /\ stops = 0 /\ file = "none" /\ root = "none" /\ display = "none"
Exclusive == phase \in {"render","done"} /\ Collision => file = "warning" /\ root = "none"
Cancelled == result = "cancelled" => file = "none" /\ root = "none" /\ display = "none"
Disabled == mode = "off" => file = "none" /\ root = "none" /\ display = "none"
Outcome == phase \in {"render","done"} /\ result \in {"ok","error"} /\ ~Collision
           /\ mode # "off" => root = IF Error THEN "error" ELSE "ok"
Streams == display # "stdout" /\ (Collision => display = "none")
Ordering == phase = "done" /\ Print /\ ~Collision /\ result \in {"ok","error"} =>
    display = IF result = "ok" THEN "after" ELSE "before"
============================================================================
