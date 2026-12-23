------------------------- MODULE CliDirectResume -------------------------
EXTENDS Naturals
CONSTANT Fault
\* One repeated up or in-place restart on an existing routed Direct VM.
\* The caller and the process that owns the HTTPS lease can differ.
VARIABLES client, binding, lease, step, sent, outcome, serving
vars == <<client, binding, lease, step, sent, outcome, serving>>
Bindings == {"match", "wrongPort", "wrongRuntime", "changedExecutable"}
\* The original file can still exist after a durable release, or after
\* the runtime can no longer verify the host and upstream socket claims.
Leases == {"original", "missing", "replaced", "released", "unverified"}
Outcomes == {"pending", "verified", "lost", "wrongListener", "wrongRoute"}

Init ==
    /\ client \in {"same", "peer"}
    /\ binding \in Bindings
    /\ lease \in Leases
    /\ step = "check" /\ sent = 0
    /\ outcome = "pending" /\ serving = FALSE

\* Capture the lease and original listener before the runtime request.
Check ==
    /\ step = "check"
    /\ step' = IF (binding = "match" \/ (Fault = "late" /\ binding = "wrongPort"))
               /\ lease = "original" /\ (client = "same" \/ Fault # "rejectPeer")
               THEN "pinned" ELSE "done"
    /\ UNCHANGED <<client, binding, lease, sent, outcome, serving>>

\* A lease may change between observation and the last pre-dispatch check.
Dispatch ==
    /\ step = "pinned"
    /\ lease' \in Leases
    /\ LET ok == \/ lease' = "original"
                 \/ (Fault = "stale" /\ lease' = "replaced")
                 \/ (Fault = "released" /\ lease' = "released")
                 \/ (Fault = "unverified" /\ lease' = "unverified")
       IN /\ sent' = IF ok THEN 1 ELSE 0
          /\ step' = IF ok THEN "sent" ELSE "done"
    /\ UNCHANGED <<client, binding, outcome, serving>>

\* An uncertain result cannot justify another request. Reusing the same
\* port after listener replacement is insufficient for readiness.
Complete ==
    /\ step = "sent"
    /\ outcome' \in Outcomes \ {"pending"}
    /\ lease' \in Leases
    /\ sent' = IF Fault = "retry" /\ outcome' = "lost" THEN sent + 1 ELSE sent
    /\ serving' = ((outcome' = "verified" \/ (Fault = "listener" /\ outcome' = "wrongListener"))
                 /\ (lease' = "original" \/ (Fault = "missing" /\ lease' = "missing")
                     \/ (Fault = "released-ready" /\ lease' = "released"))
                 /\ (Fault # "drop" \/ client # "peer"))
    /\ step' = "done"
    /\ UNCHANGED <<client, binding>>

Next == Check \/ Dispatch \/ Complete
Spec == Init /\ [][Next]_vars
NoDeadEnd == step = "done" \/ ENABLED Next
TypeOK == /\ client \in {"same", "peer"} /\ binding \in Bindings
          /\ lease \in Leases /\ outcome \in Outcomes
          /\ sent \in 0..2 /\ serving \in BOOLEAN
          /\ step \in {"check", "pinned", "sent", "done"}
BeforeRequest == sent > 0 => binding = "match"
LiveLease == step = "sent" => lease = "original"
CanResume == step = "done" /\ binding = "match" /\ lease = "original" => sent > 0
NoReplay == sent <= 1
SameListener == serving => sent = 1 /\ outcome = "verified"
ReportReady == outcome = "verified" /\ lease = "original" => serving
StillHeld == serving => lease = "original"
==============================================================================
