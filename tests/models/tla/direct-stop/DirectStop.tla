--------------------------- MODULE DirectStop ---------------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLES pc, before, reply, after, live, idle, lost, retryAt, remaining,
          ledger, effects, unsafe
vars == <<pc, before, reply, after, live, idle, lost, retryAt, remaining,
          ledger, effects, unsafe>>

\* One checkout, one enrollment and two acquired claims. live describes
\* the launch receipt, idle the checkout mapping, not the guest's status.
Init == /\ pc = "observe"
        /\ live \in BOOLEAN /\ idle = FALSE
        /\ before \in (IF live THEN {"absent", "bound"}
                       ELSE {"absent", "bound", "provisional"})
        /\ reply = "unknown" /\ after = "unknown"
        /\ lost = "none" /\ retryAt = 0
        /\ remaining = 2 /\ ledger = TRUE /\ effects = 0 /\ unsafe = FALSE

Stop == /\ pc = "observe"
        /\ pc' = "verify"
        /\ reply' \in {"named", "empty", "partial", "foreign", "failed"}
        /\ effects' = effects + 1
        /\ UNCHANGED <<before, after, live, idle, lost, retryAt, remaining, ledger, unsafe>>

\* A failed probe or a leftover worker is not proof of a cleared stack.
Resample == /\ pc = "verify"
            /\ after' \in {"clear", "unknown", "residual"}
            /\ pc' = "confirm"
            /\ UNCHANGED <<before, reply, live, idle, lost, retryAt, remaining, ledger, effects, unsafe>>

Confirm ==
    LET unnamed == (reply = "empty" \/ (Fault = "partial" /\ reply = "partial"))
                   /\ (before # "bound" \/ Fault = "boot")
        ack == reply = "named" \/ unnamed \/ (Fault = "name" /\ reply = "foreign")
    IN /\ pc = "confirm"
       /\ pc' = IF ack /\ (after = "clear" \/ Fault = after)
                THEN "stopped" ELSE "refused"
       /\ UNCHANGED <<before, reply, after, live, idle, lost, retryAt, remaining, ledger, effects, unsafe>>

\* Only a running frontend needs the checkout to go idle before it can
\* finish. A start may not have created a frontend receipt at all.
Select == /\ pc = "stopped"
          /\ idle' = (live \/ Fault = "premature")
          /\ pc' = "release"
          /\ UNCHANGED <<before, reply, after, live, lost, retryAt, remaining, ledger, effects, unsafe>>

\* A single persistent disturbance. A missing required journal counts as
\* a session change. Ledger includes changed generation, epoch or claims.
Loss == /\ pc \in {"release", "claimed", "retry", "finish"} /\ lost = "none"
        /\ lost' \in {"owner", "lock", "session", "finalizer", "ledger"}
        /\ (lost' = "finalizer" => live)
        /\ UNCHANGED <<pc, before, reply, after, live, idle, retryAt, remaining, ledger, effects, unsafe>>

Current == lost = "none" \/ Fault = lost
Acquire == /\ pc = "release" /\ remaining > 0
           /\ pc' = IF Current THEN "claimed" ELSE "refused"
           /\ UNCHANGED <<before, reply, after, live, idle, lost, retryAt, remaining, ledger, effects, unsafe>>

\* A change can occur while waiting for an individual claim lock.
Release ==
    LET allowed == Current \/ Fault = "wait"
    IN /\ pc = "claimed"
       /\ pc' = IF allowed THEN (IF remaining = 1 THEN "finish" ELSE "release")
                ELSE "refused"
       /\ remaining' = IF allowed THEN remaining - 1 ELSE remaining
       /\ unsafe' = (unsafe \/ (allowed /\ lost # "none"))
       /\ UNCHANGED <<before, reply, after, live, idle, lost, retryAt, ledger, effects>>

Interrupt == /\ pc = "claimed" /\ retryAt = 0
             /\ pc' = "retry"
             /\ ledger' = (Fault # "erase")
             /\ UNCHANGED <<before, reply, after, live, idle, lost, retryAt, remaining, effects, unsafe>>
\* Idle requires acknowledged finalization. Starting rechecks the same
\* enrollment. Querying an idle runtime does not issue another stack stop.
Retry == /\ pc = "retry" /\ retryAt = 0
         /\ pc' = IF Current /\ ledger /\ (idle => live) THEN "release" ELSE "refused"
         /\ retryAt' = remaining
         /\ effects' = IF Fault = "replay" THEN effects + 1 ELSE effects
         /\ UNCHANGED <<before, reply, after, live, idle, lost, remaining, ledger, unsafe>>

Finish == /\ pc = "finish"
          /\ pc' = IF Current THEN "released" ELSE "refused"
          /\ ledger' = ~Current
          /\ unsafe' = (unsafe \/ (Current /\ lost # "none"))
          /\ UNCHANGED <<before, reply, after, live, idle, lost, retryAt, remaining, effects>>
Publish == /\ pc = "released" /\ pc' = "cleared" /\ idle' = TRUE
           /\ UNCHANGED <<before, reply, after, live, lost, retryAt, remaining, ledger, effects, unsafe>>
End == /\ pc \in {"cleared", "refused"} /\ UNCHANGED vars
Next == Stop \/ Resample \/ Confirm \/ Select \/ Loss \/ Acquire \/ Release
        \/ Interrupt \/ Retry \/ Finish \/ Publish \/ End
Spec == Init /\ [][Next]_vars

Preserve ==
    /\ pc \in {"observe", "verify", "confirm", "stopped", "release", "claimed",
               "retry", "finish", "released", "cleared", "refused"}
    /\ before \in {"absent", "bound", "provisional"}
    /\ reply \in {"unknown", "named", "empty", "partial", "foreign", "failed"}
    /\ after \in {"unknown", "residual", "clear"}
    /\ lost \in {"none", "owner", "lock", "session", "finalizer", "ledger"}
    /\ live \in BOOLEAN /\ idle \in BOOLEAN /\ retryAt \in 0..2
    /\ remaining \in 0..2 /\ effects \in 0..1 /\ ledger \in BOOLEAN /\ unsafe = FALSE
    /\ (pc \in {"stopped", "release", "claimed", "retry", "finish", "released", "cleared"} =>
        /\ after = "clear"
        /\ reply = "named" \/ (reply = "empty" /\ before \in {"absent", "provisional"}))
    /\ (pc = "retry" => (idle = live))
    /\ (~ledger => (remaining = 0 /\ pc \in {"released", "cleared"}))
    /\ (pc = "cleared" => idle /\ ~ledger)
Recovered == ~(pc = "cleared" /\ retryAt = 1 /\ before = "provisional" /\ reply = "empty")
RunningRecovered == ~(pc = "cleared" /\ retryAt = 2 /\ live /\ before = "bound")
=========================================================================
