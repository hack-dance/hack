----------------------------- MODULE StorageCall -----------------------------
\* One issued storage-call.pending under an exclusive provider lease.
\* A crash loses the capability to unlink the file. Re-admission is separate.
CONSTANT Policy
VARIABLES phase, op, same, fence, failedAt
vars == <<phase, op, same, fence, failedAt>>

Active == {"Pending", "Sent", "Reply"}
Init ==
    /\ phase = "Pending"
    /\ op \in {"read", "seed"}
    /\ same = TRUE
    /\ fence = TRUE
    /\ failedAt = "none"

\* Dispatch means the command may have started. A full job table rejects
\* admission, so that reply leaves the operation Pending.
\* The full valid response is correlated to the request. A malformed response,
\* bad identity, transport loss or timeout after dispatch is still Sent.
Dispatch ==
    /\ phase = "Pending" /\ same
    /\ phase' = "Sent"
    /\ UNCHANGED <<op, same, fence, failedAt>>
Validate ==
    /\ phase = "Sent"
    /\ phase' = "Reply"
    /\ UNCHANGED <<op, same, fence, failedAt>>
Complete ==
    /\ phase = "Reply" /\ same
    /\ phase' = "Done" /\ fence' = FALSE
    /\ UNCHANGED <<op, same, failedAt>>

\* A guard fails before send or after the reply. Failure in Sent means an
\* unconfirmed exchange. A seed reply still needs its post-effect checks.
Fail ==
    /\ phase \in Active
    /\ failedAt' = phase
    /\ phase' = "Failed"
    /\ UNCHANGED <<op, same, fence>>
Change ==
    /\ phase \in Active \cup {"Failed"}
    /\ same /\ same' = FALSE
    /\ UNCHANGED <<phase, op, fence, failedAt>>
Crash ==
    /\ phase \in Active \cup {"Failed"}
    /\ phase' = "Retained" /\ failedAt' = "crash"
    /\ UNCHANGED <<op, same, fence>>

KnownIdle == failedAt = "Pending" \/ (failedAt = "Reply" /\ op = "read")
CanRelease ==
    /\ Policy # "leak"
    /\ (same \/ Policy = "stale")
    /\ (KnownIdle \/ (Policy = "unknown" /\ failedAt = "Sent")
                  \/ (Policy = "seed" /\ failedAt = "Reply"))
Settle ==
    /\ phase = "Failed"
    /\ phase' = IF CanRelease THEN "Released" ELSE "Retained"
    /\ fence' = ~CanRelease
    /\ UNCHANGED <<op, same, failedAt>>
\* A failed attempt cannot continue. A *fresh* caller must prove ownership.
Reopen ==
    /\ phase = "Released" /\ ~fence /\ same
    /\ phase' = "Recovery"
    /\ UNCHANGED <<op, same, fence, failedAt>>

Next == Dispatch \/ Validate \/ Complete \/ Fail \/ Change \/ Crash \/ Settle \/ Reopen
Spec == Init /\ [][Next]_vars
Safe == /\ (~fence => same /\ (failedAt = "none" \/ KnownIdle))
        /\ (phase = "Retained" => fence)
        /\ (phase = "Done" => failedAt = "none")
NoFalseRetention == ~(phase = "Retained" /\ same /\ KnownIdle)
ReadRecoveryUnreachable == ~(phase = "Recovery" /\ failedAt = "Reply")
UnstartedSeedUnreachable == ~(phase = "Recovery" /\ op = "seed" /\ failedAt = "Pending")
=============================================================================
