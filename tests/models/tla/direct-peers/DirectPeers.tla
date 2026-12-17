--------------------------- MODULE DirectPeers ---------------------------
EXTENDS Naturals, FiniteSets

\* Project the pool onto one negotiated session. Other sockets are independent.
\* Either of two workers can check it out, including across stop then start.
CONSTANT Bug
Workers == {1, 2}
VARIABLES phase, held, pool, age, clean, identity, issued, ack, failed
vars == <<phase, held, pool, age, clean, identity, issued, ack, failed>>
peer == <<age, clean, identity>>
history == <<issued, ack, failed>>

Init ==
    /\ phase = "stop" /\ held = {} /\ pool = "new"
    /\ age = "recent" /\ clean = TRUE
    /\ identity \in {"primary", "otherBoot", "otherAgent"}
    /\ issued = {} /\ ack = {} /\ failed = FALSE

\* A checkout starts a fresh expiry window. Age can exceed the window even
\* before the previous owner returns the connection. A late return is legal.
Expire ==
    /\ pool \in {"idle", "active"} /\ age = "recent"
    /\ age' = "expired"
    /\ UNCHANGED <<phase, held, pool, clean, identity, history>>
Pending ==
    /\ pool = "idle" /\ clean /\ clean' = FALSE
    /\ UNCHANGED <<phase, held, pool, age, identity, history>>
\* Fault injection mirrors the Rust test that seeds a valid peer belonging
\* to a different primary. A live socket never changes identity on its own.
SeedForeign ==
    /\ phase = "start" /\ pool = "idle" /\ issued = {"stop"}
    /\ identity = "primary" /\ identity' \in {"otherBoot", "otherAgent"}
    /\ UNCHANGED <<phase, held, pool, age, clean, history>>
Take(w) ==
    /\ phase \in {"stop", "start"} /\ phase \notin issued
    /\ (pool \in {"new", "idle"} \/ (Bug = "share" /\ pool = "checking"))
    /\ (age = "recent" \/ Bug = "old") /\ (clean \/ Bug = "dirty")
    /\ held' = held \cup {w} /\ pool' = "checking"
    /\ UNCHANGED <<phase, peer, history>>
Discard ==
    /\ pool = "idle" /\ (age = "expired" \/ ~clean)
    /\ pool' = "closed"
    /\ UNCHANGED <<phase, held, peer, history>>
Reject ==
    /\ pool = "checking"
    \* Cancellation, expired command deadline or an identity mismatch.
    /\ pool' = "closed" /\ held' = {}
    /\ UNCHANGED <<phase, peer, history>>
Dispatch ==
    /\ pool = "checking"
    /\ (identity = "primary" \/ (Bug = "foreign" /\ phase = "start"))
    /\ issued' = issued \cup {phase}
    /\ age' = "recent" /\ pool' = "active"
    /\ UNCHANGED <<phase, held, identity, clean, ack, failed>>
Reply ==
    /\ pool = "active" /\ ack' = ack \cup {phase}
    /\ pool' = "idle" /\ held' = {}
    /\ UNCHANGED <<phase, peer, issued, failed>>
LostReply ==
    /\ pool = "active"
    /\ failed' = TRUE
    /\ pool' = CASE Bug = "retry" -> "checking"
                  [] Bug = "return" -> "idle"
                  [] OTHER -> "closed"
    /\ held' = IF Bug = "retry" THEN held ELSE {}
    /\ UNCHANGED <<phase, peer, issued, ack>>
NextPhase ==
    /\ phase = "stop" /\ "stop" \in ack /\ pool = "idle"
    /\ phase' = "start"
    /\ UNCHANGED <<held, pool, peer, history>>
Finish ==
    /\ phase # "done" /\ held = {}
    /\ phase' = "done"
    /\ pool' = IF Bug = "leak" /\ pool = "idle" THEN "idle" ELSE "closed"
    /\ UNCHANGED <<held, peer, history>>

Next == Expire \/ Pending \/ SeedForeign \/ (\E w \in Workers : Take(w)) \/ Discard
        \/ Reject \/ Dispatch \/ Reply \/ LostReply \/ NextPhase \/ Finish
Spec == Init /\ [][Next]_vars
Exclusive == Cardinality(held) <= 1 /\ ((held # {}) = (pool \in {"checking", "active"}))
Fresh == pool = "checking" => age = "recent"
Quiet == pool = "checking" => clean
Matching == pool = "active" => identity = "primary"
CompletedOnly == pool = "idle" => issued = ack
NoReplay == pool = "checking" => phase \notin issued
Scoped == phase = "done" => pool = "closed"
==========================================================================
