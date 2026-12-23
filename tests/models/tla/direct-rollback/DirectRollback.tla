-------------------------- MODULE DirectRollback --------------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLES pc, kind, db, api, age, budget, limit, interrupt, primary, sent,
          late, result
vars == <<pc, kind, db, api, age, budget, limit, interrupt, primary, sent,
          late, result>>

\* The scheduler has received the first failure. A database is still
\* probing, or a chain db -> completed init -> api was already ready.
Init ==
    /\ pc = "failure" /\ kind \in {"writer", "reader", "restart"}
    /\ db \in {"probing", "ready"}
    /\ api = IF db = "ready" THEN "ready" ELSE "absent"
    /\ age = 0 /\ budget \in 1..4 /\ limit = 0
    /\ interrupt = FALSE /\ primary = TRUE /\ sent = "none"
    /\ late = FALSE /\ result = "start error"

Min(a, b) == IF a < b THEN a ELSE b
Grace == Min(2, budget)
Eligible == kind = "writer" /\ db = "probing"

Close ==
    /\ pc = "failure"
    /\ pc' = IF (Eligible /\ Fault # "cut") \/ (Fault = "reader" /\ kind = "reader" /\ db = "probing")
             THEN "drain" ELSE IF db = "probing" THEN "cancel" ELSE "joined"
    /\ UNCHANGED db
    /\ limit' = Grace
    /\ UNCHANGED <<kind, api, age, budget, interrupt, primary, sent, late, result>>

Cancel ==
    /\ pc = "cancel" /\ pc' = "joined" /\ db' = "unknown"
    /\ UNCHANGED <<kind, api, age, budget, limit, interrupt, primary, sent, late, result>>

\* A later failure or an ordinary timer tick cannot restart the grace.
Tick ==
    /\ pc \in {"drain", "stop"} /\ age < limit /\ ~interrupt
    /\ age' = age + 1
    /\ limit' = IF pc = "drain" /\ Fault = "renew" THEN Min(age' + 2, budget) ELSE limit
    /\ UNCHANGED <<pc, kind, db, api, budget, interrupt, primary, sent, late, result>>

Interrupt ==
    /\ pc \in {"drain", "joined", "stop"} /\ ~interrupt
    /\ interrupt' = TRUE
    /\ UNCHANGED <<pc, kind, db, api, age, budget, limit, primary, sent, late, result>>

\* A positive answer was already in flight or arrives while draining.
\* Failed, interrupted or unconfirmed probes confer no stop authority.
Join ==
    /\ pc = "drain"
    /\ pc' = "joined"
    /\ db' \in {"ready", "unknown"}
    /\ late' = (db' = "ready")
    /\ api' = IF late' /\ Fault = "dispatch" THEN "ready" ELSE api
    /\ UNCHANGED <<kind, age, budget, limit, interrupt, primary, sent, result>>

BeginStop ==
    /\ pc = "joined" /\ pc' = "stop"
    /\ limit' = Min(age + 1, budget)
    /\ UNCHANGED <<kind, db, api, age, budget, interrupt, primary, sent, late, result>>

Lose ==
    /\ pc = "stop" /\ primary /\ primary' = FALSE
    /\ UNCHANGED <<pc, kind, db, api, age, budget, limit, interrupt, sent, late, result>>

Ready == api = "ready" \/ db = "ready"
CanStop == kind # "restart" /\ primary /\ ~interrupt /\ age < limit
Allowed == (kind # "restart" \/ Fault = "restart")
           /\ (primary \/ Fault = "replace")
           /\ (~interrupt \/ Fault = "interrupt")
           /\ (age < limit \/ Fault = "expire")

\* Check the original session and budget at dispatch. A reply may be
\* lost after dispatch. No attempt is replayed, even on a fresh socket.
Send ==
    /\ pc = "stop" /\ Allowed /\ Ready
    /\ sent' = IF api = "ready" /\ Fault # "order" THEN "api" ELSE "db"
    /\ pc' = "pending"
    /\ UNCHANGED <<kind, db, api, age, budget, limit, interrupt, primary, late, result>>

Reply ==
    /\ pc = "pending" /\ pc' = "stop"
    /\ primary' \in BOOLEAN
    /\ api' = IF sent = "api" THEN "attempted" ELSE api
    /\ db' = IF sent = "db" THEN (IF primary' THEN "answered" ELSE "unknown") ELSE db
    /\ sent' = "none"
    /\ limit' = IF Fault = "refresh" THEN Min(age + 2, budget) ELSE limit
    /\ result' = IF ~primary' /\ Fault = "mask" THEN "stop error" ELSE result
    /\ UNCHANGED <<kind, age, budget, interrupt, late>>

Retire ==
    /\ pc = "stop" /\ (~Allowed \/ ~Ready \/ Fault = "omit")
    /\ pc' = "done"
    /\ UNCHANGED <<kind, db, api, age, budget, limit, interrupt, primary, sent, late, result>>

Next == Close \/ Cancel \/ Tick \/ Interrupt \/ Join \/ BeginStop \/ Lose \/ Send \/ Reply
        \/ Retire \/ (pc = "done" /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars

Preserve ==
    /\ pc \in {"failure", "cancel", "drain", "joined", "stop", "pending", "done"}
    /\ kind \in {"writer", "reader", "restart"}
    /\ db \in {"probing", "ready", "answered", "unknown"}
    /\ api \in {"absent", "ready", "attempted"}
    /\ age \in 0..budget /\ limit \in 0..budget /\ budget \in 1..4
    /\ interrupt \in BOOLEAN /\ primary \in BOOLEAN /\ late \in BOOLEAN
    /\ sent \in {"none", "api", "db"} /\ result = "start error"
    /\ (pc = "drain" => Eligible /\ limit = Grace)
    /\ (pc = "cancel" => ~Eligible)
    /\ (late => api = "absent")
    /\ (pc = "pending" => CanStop /\ (sent = "db" => db = "ready" /\ api # "ready"))
    /\ (pc = "stop" => limit <= age + 1)
    /\ (pc = "done" /\ CanStop => ~Ready)

Recovered == ~(pc = "done" /\ late /\ db = "answered")
Expired == ~(pc = "done" /\ db = "unknown" /\ age = 2 /\ limit = 3
             /\ budget = 4 /\ ~interrupt /\ ~late /\ primary)
Lost == ~(pc = "done" /\ late /\ db = "unknown" /\ ~primary)
=============================================================================
