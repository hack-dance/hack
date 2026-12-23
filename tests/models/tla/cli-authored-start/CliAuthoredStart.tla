------------------------ MODULE CliAuthoredStart ------------------------
EXTENDS Naturals
CONSTANT Fault

\* One detached up or one empty down. The selected generation and all
\* preconditions are observations, not promises about future liveness.
VARIABLES input, limit, store, trace, phase, answer, owned, timing, event,
          remove, result
vars == <<input, limit, store, trace, phase, answer, owned, timing, event,
          remove, result>>
Up == {"setup","targeted","fresh","unknown","ready","partial","mismatch"}
Down == {"budget","empty","retained"}
Stores == {"none","pinned","unsafe","no-home"}
Traces == {"off","free","exists"}
Events == {"same","swapped","marker","cancel","child","output","new-run","io"}
Observe == input \in {"ready","partial","mismatch","empty"}
Success == answer \in {"ready","empty"}
Init ==
    /\ input \in Up \cup Down
    /\ limit \in IF input \in Up THEN {"ok","long","override"} ELSE {"ok"}
    /\ store \in IF input \in Up THEN Stores \ {"no-home"} ELSE Stores
    /\ trace \in IF input \in Up THEN Traces ELSE {"off"}
    /\ phase = "inspect" /\ answer = "none" /\ owned = FALSE
    /\ timing = "none" /\ event = "same" /\ remove = FALSE /\ result = "pending"

Choose ==
    /\ phase = "inspect" /\ phase' = "chosen"
    /\ answer' = CASE input = "setup" /\ Fault # "setup" -> "setup"
                  [] input = "targeted" /\ Fault # "targeted" -> "targeted"
                  [] input = "budget" /\ Fault # "budget" -> "budget"
                  [] input = "fresh" -> IF (limit = "long" /\ Fault # "cap")
                       \/ (limit = "override" /\ Fault = "override") THEN "cap" ELSE "transfer"
                  [] input = "unknown" /\ Fault = "unknown" -> "ready"
                  [] input \in {"unknown","retained"} -> "transfer"
                  [] store = "unsafe" /\ Fault # "unsafe" -> "transfer"
                  [] input = "ready" /\ limit = "long" /\ Fault = "repeat" -> "cap"
                  [] OTHER -> IF Observe THEN input ELSE "transfer"
    /\ UNCHANGED <<input,limit,store,trace,owned,timing,event,remove,result>>

Commit ==
    /\ phase = "chosen"
    /\ owned' = (answer # "transfer")
    /\ IF answer = "transfer"
       THEN /\ phase' = "done" /\ result' = "transfer"
            /\ timing' = IF Fault = "early" /\ trace = "free" THEN "created" ELSE "none"
       ELSE /\ phase' = "check" /\ result' = result
            /\ timing' = CASE trace = "free" -> "created"
                          [] trace = "exists" -> IF Fault = "overwrite" THEN "created" ELSE "warning"
                          [] OTHER -> "none"
    /\ UNCHANGED <<input,limit,store,trace,answer,event,remove>>

Change ==
    /\ phase = "check" /\ phase' = "retire"
    /\ event' \in IF Success /\ store = "pinned" THEN Events ELSE {"same"}
    /\ UNCHANGED <<input,limit,store,trace,answer,owned,timing,remove,result>>

\* "remove" means an attempt on the captured name. Failure to unlink
\* does not change a repeat start into a fresh launch or a second stop.
Retire ==
    /\ phase = "retire" /\ phase' = "done"
    /\ remove' = ((Success \/ Fault = "refusal") /\
                (store = "pinned" \/ (store = "no-home" /\ Fault = "home")) /\
                (event \in {"same","io"} \/ Fault = event) /\ Fault # "skip")
    /\ result' = CASE event = "cancel" -> "cancelled"
                 [] event = "io" /\ Fault = "replay" -> "transfer"
                 [] event = "new-run" /\ answer = "empty" /\ Fault # "false-empty" -> "changed"
                 [] OTHER -> "complete"
    /\ UNCHANGED <<input,limit,store,trace,answer,owned,timing,event>>
Next == Choose \/ Commit \/ Change \/ Retire
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ input \in Up \cup Down /\ limit \in {"ok","long","override"}
    /\ store \in Stores /\ trace \in Traces /\ event \in Events
    /\ phase \in {"inspect","chosen","check","retire","done"}
    /\ answer \in Up \cup Down \cup {"none","transfer","cap"}
    /\ {owned,remove} \subseteq BOOLEAN
    /\ timing \in {"none","created","warning"}
    /\ result \in {"pending","complete","transfer","cancelled","changed"}
Order == phase # "inspect" /\ input \in {"setup","targeted","budget"} => answer = input
Launch == phase # "inspect" /\ input = "fresh" =>
    answer = IF limit = "long" THEN "cap" ELSE "transfer"
Verified == answer = "ready" => input = "ready"
Repeat == input = "ready" => answer # "cap"
Safe == Observe /\ store = "unsafe" => ~owned
Transfer == result = "transfer" => ~owned /\ timing = "none" /\ ~remove
Exclusive == owned /\ trace = "exists" => timing = "warning"
Eligible == remove => Success /\ store = "pinned"
Checked == remove => event \in {"same","io"}
Retired == phase = "done" /\ Success /\ store = "pinned" /\ event = "same" => remove
Empty == answer = "empty" /\ event = "new-run" => result # "complete"
============================================================================
