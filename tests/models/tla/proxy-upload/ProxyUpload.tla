------------------------- MODULE ProxyUpload -------------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLES phase, upload, reply, unread, age, deadline
vars == <<phase, upload, reply, unread, age, deadline>>

Init ==
    /\ phase = "relay" /\ upload = "open" /\ reply = "pending"
    /\ unread = 2 /\ age = 0 /\ deadline = 0

\* The directions can close in either order. A stalled response stays pending.
Relay ==
    /\ phase = "relay"
    /\ \/ /\ upload = "open"
          /\ upload' \in {"eof", "rejected"}
          /\ UNCHANGED reply
       \/ /\ reply = "pending"
          /\ reply' \in {"sent", "failed"}
          /\ UNCHANGED upload
    /\ phase' = CASE Fault = "early" /\ upload' = "rejected" /\ reply' = "pending" -> "drain"
                   [] upload' = "open" \/ reply' = "pending" -> "relay"
                   [] upload' = "rejected" /\ reply' = "sent" ->
                        IF Fault = "drop" THEN "done" ELSE "drain"
                   [] OTHER -> "done"
    /\ deadline' = IF phase' = "drain" THEN 2 ELSE 0
    /\ unread' = IF upload' = "eof" THEN 0 ELSE unread
    /\ UNCHANGED age

\* Read at most one chunk. A new chunk must not renew the deadline.
Drain ==
    /\ phase = "drain" /\ unread > 0
    /\ unread' = unread - 1
    /\ deadline' = IF Fault = "renew" THEN age + 2 ELSE deadline
    /\ UNCHANGED <<phase, upload, reply, age>>

ClientEOF ==
    /\ phase = "drain" /\ unread = 0
    /\ phase' = "done"
    /\ UNCHANGED <<upload, reply, unread, age, deadline>>

\* Poll can wake for the deadline even when no socket is ready.
Tick ==
    /\ phase = "drain" /\ age < deadline
    /\ age' = age + 1
    /\ phase' = IF age' = deadline /\ Fault # "idle" THEN "expired" ELSE "drain"
    /\ UNCHANGED <<upload, reply, unread, deadline>>

Next == Relay \/ Drain \/ ClientEOF \/ Tick \/ (phase \in {"done", "expired"} /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars

Preserve ==
    /\ phase \in {"relay", "drain", "done", "expired"}
    /\ unread \in 0..2
    /\ phase # "relay" => (upload # "open" /\ reply # "pending")
    /\ phase = "done" /\ reply = "sent" => unread = 0
    /\ phase \in {"drain", "expired"} => (upload = "rejected" /\ reply = "sent" /\ deadline = 2)
    /\ phase = "drain" => age < deadline
    /\ phase = "expired" => age = deadline

NoCleanDrain == ~(phase = "done" /\ deadline = 2 /\ age = 1)
NoIdleExpiry == ~(phase = "expired" /\ unread = 2)
=============================================================================
