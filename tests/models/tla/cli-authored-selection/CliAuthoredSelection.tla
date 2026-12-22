---------------------- MODULE CliAuthoredSelection ----------------------
EXTENDS Naturals
CONSTANT Fault
\* One selected branch in an existing home. A sibling branch has its
\* own record. Only Ready can offer a run to the existing live handlers.
VARIABLES op, receipt, intent, admission, phase, held, event, answer, offered, step, route, setting, outcome, host, port, display, reads
vars == <<op,receipt,intent,admission,phase,held,event,answer,offered,step,route,setting,outcome,host,port,display,reads>>
Ops == {"ps","exec","run","logs","owner"}
Readers == {"ps","exec","run","logs"}
Intents == {"missing","sibling","valid","foreign","invalid","mismatch"}
Events == {"same","publish","rename","edit","lock","recover","admit","root"}
HasIntent == intent \notin {"missing","sibling"}
Known == intent \in {"missing","sibling","valid"}
Idle == ~receipt /\ ~HasIntent
Stable == event = "same" \/ (event = "admit" /\ ~Idle)
RouteInputs == {"no-route", "single", "alias", "unserved"}
Settings == {"missing", "setup", "machine", "explicit", "partial", "unsafe"}
Outcomes == {"same", "port-change", "host-change", "changed-receipt", "foreign-reply", "stopped", "cancel"}
Init ==
    /\ op \in Ops /\ receipt \in BOOLEAN
    /\ intent \in IF receipt THEN {"valid","missing","mismatch"} ELSE Intents \ {"mismatch"}
    /\ admission \in BOOLEAN
    /\ step = "idle" /\ route = "no-route" /\ setting = "missing"
    /\ outcome = "same" /\ host = "none" /\ port = "none"
    /\ display = FALSE /\ reads = 0
    /\ phase = "inspect" /\ held = "none" /\ event = "same"
    /\ answer = "none" /\ offered = FALSE

\* Read the selected Ready path and startup intent under held directories.
Inspect ==
    /\ phase = "inspect" /\ phase' = "held"
    /\ held' = CASE ~Known /\ Fault # intent -> "defer"
                 [] receipt -> "ready"
                 [] intent = "sibling" /\ Fault = "sibling" -> "pending"
                 [] HasIntent -> IF Fault = "empty" THEN "absent" ELSE "pending"
                 [] admission /\ Fault # "admission" -> "defer"
                 [] OTHER -> "absent"
    /\ UNCHANGED <<op,receipt,intent,admission,event,answer,offered,step,route,setting,outcome,host,port,display,reads>>

Change ==
    /\ phase = "held" /\ phase' = "changed"
    /\ event' \in IF held = "defer" THEN {"same"}
                  ELSE {"same","lock","recover","root"}
                    \cup (IF receipt THEN {} ELSE {"publish"})
                    \cup (IF HasIntent THEN {"rename","edit"} ELSE {})
                    \cup (IF admission THEN {} ELSE {"admit"})
    /\ UNCHANGED <<op,receipt,intent,admission,held,answer,offered,step,route,setting,outcome,host,port,display,reads>>

Check ==
    /\ phase = "changed" /\ phase' = "checked"
    /\ held' = IF Stable \/ Fault = event THEN held ELSE "defer"
    /\ UNCHANGED <<op,receipt,intent,admission,event,answer,offered,step,route,setting,outcome,host,port,display,reads>>

\* "offered" is permission to enter a subsequent live handler. It does
\* not imply that its later owner, binary or service checks will pass.
Report ==
    /\ phase = "checked" /\ phase' = "done"
    /\ offered' = (held = "ready" \/ (held = "pending" /\ Fault = "dispatch"))
    /\ answer' = CASE held \in {"ready","defer"} -> held
                   [] op = "owner" -> IF held = "pending" /\ Fault # "owner"
                                      THEN "defer" ELSE "empty-check"
                   [] op = "logs" /\ Fault # "logs" -> "unavailable"
                   [] held = "pending" /\ Fault # "explain" -> "pending"
                   [] OTHER -> "not-started"
    /\ UNCHANGED <<op,receipt,intent,admission,held,event,step,route,setting,outcome,host,port,display,reads>>

\* The status handler may resolve an optional address after selection.
\* "unserved" means the compiler now prefers a host outside the receipt.
\* A private settings file of unknown authority defers before any request.
Routed == route # "no-route"
KnownPort == setting \in {"setup","machine","explicit"}
ResolveAddress ==
    /\ phase = "done" /\ op = "ps" /\ offered /\ step = "idle"
    /\ route' \in RouteInputs
    /\ setting' \in IF route' = "no-route" THEN {"missing"} ELSE Settings
    /\ step' = IF setting' = "unsafe" /\ Fault # "authority" THEN "transfer" ELSE "prepared"
    /\ host' = CASE route' = "alias" /\ Fault # "preference" -> "second"
                 [] route' = "unserved" /\ Fault = "unserved" -> "third"
                 [] route' # "no-route" -> "first"
                 [] OTHER -> "none"
    /\ port' = CASE setting' = "partial" /\ Fault = "partial" -> "machine"
                 [] setting' \in {"missing","unsafe","partial"} -> "none"
                 [] Fault = "upstream" -> "service"
                 [] OTHER -> setting'
    /\ UNCHANGED <<op,receipt,intent,admission,phase,held,event,answer,offered,outcome,display,reads>>

Observe ==
    /\ step = "prepared" /\ step' = "observed"
    /\ outcome' \in Outcomes
    /\ reads' = IF outcome' = "cancel" THEN 0 ELSE 1
    /\ UNCHANGED <<op,receipt,intent,admission,phase,held,event,answer,offered,route,setting,host,port,display>>

\* A replaced receipt or unrelated live reply cannot supply a row.
\* Re-read advisory configuration after a matching observation.
Display ==
    /\ step = "observed" /\ step' = "finished"
    /\ display' = (host # "none" /\ port # "none" /\ (outcome = "same" \/ Fault = outcome))
    /\ reads' = IF Fault = "replay" /\ outcome = "foreign-reply" THEN 2 ELSE reads
    /\ UNCHANGED <<op,receipt,intent,admission,phase,held,event,answer,offered,route,setting,outcome,host,port>>
Next == Inspect \/ Change \/ Check \/ Report \/ ResolveAddress \/ Observe \/ Display
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ step \in {"idle","transfer","prepared","observed","finished"}
    /\ route \in RouteInputs /\ setting \in Settings /\ outcome \in Outcomes
    /\ host \in {"none","first","second","third"} /\ port \in Settings \cup {"none","service"}
    /\ display \in BOOLEAN /\ reads \in 0..2
    /\ op \in Ops /\ {receipt,admission,offered} \subseteq BOOLEAN
    /\ intent \in Intents /\ event \in Events
    /\ phase \in {"inspect","held","changed","checked","done"}
    /\ held \in {"none","absent","pending","ready","defer"}
    /\ answer \in {"none","ready","defer","empty-check","pending","unavailable","not-started"}
Identity == phase # "inspect" /\ ~Known => held = "defer"
NoBorrow == held = "pending" => HasIntent /\ ~receipt
NoFalseEmpty == held = "absent" => Idle /\ ~admission
Fresh == phase = "checked" /\ ~Stable => held = "defer"
ReadyOnly == offered => receipt /\ Known /\ Stable
Ownership == answer = "empty-check" => Idle /\ ~admission
ClosedLogs == phase = "done" /\ op = "logs" /\ held \in {"absent","pending"} =>
              answer = "unavailable"
Explain == phase = "done" /\ op \in Readers \ {"logs"} /\ ~receipt /\ Known /\ Stable =>
           answer = IF HasIntent THEN "pending" ELSE IF admission THEN "defer" ELSE "not-started"
Authority == setting = "unsafe" => step = "transfer" /\ reads = 0
OneRead == reads <= 1
Served == display => offered /\ Routed /\ outcome = "same"
                     /\ host \in (IF route = "alias" THEN {"first","second"} ELSE {"first"})
FrontendPort == display => KnownPort /\ port = setting
Preferred == step = "finished" /\ outcome = "same" /\ KnownPort /\ Routed =>
            display /\ host = (IF route = "alias" THEN "second" ELSE "first")
============================================================================
