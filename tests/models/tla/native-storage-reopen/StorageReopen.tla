------------------------- MODULE StorageReopen -------------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLES phase, boot, ownerBoot, runBoot, problem
vars == <<phase, boot, ownerBoot, runBoot, problem>>

\* One original enrollment on boot 1, one intervening consumer, two later
\* starts. A single loss of evidence persists for the rest of an attempt.
History == {"pool", "disk", "origin", "consumer", "pending", "birth"}
Live == {"root", "witness", "lease", "record"}
ValidHistory == problem \notin History \/ Fault = problem
Init == /\ phase = "select"
        /\ boot = 2 /\ ownerBoot = 1 /\ runBoot = 0
        /\ problem \in History \cup Live \cup {"none"}

\* Selection and retirement precede reservation. A new run binds its own boot.
Select == /\ phase = "select"
          /\ phase' = IF ValidHistory THEN "reserve" ELSE "refused"
          /\ UNCHANGED <<boot, ownerBoot, runBoot, problem>>
Reserve == /\ phase = "reserve"
           /\ runBoot' = IF Fault = "stale" THEN ownerBoot ELSE boot
           /\ phase' = "pin"
           /\ UNCHANGED <<boot, ownerBoot, problem>>

\* Reopen the locked original. Re-read history before comparing the volume.
Pin == /\ phase = "pin"
       /\ phase' = IF ValidHistory \/ (Fault = "skipPin" /\ problem = "origin")
                   THEN "inspect" ELSE "refused"
       /\ ownerBoot' = IF Fault = "rewrite" THEN boot ELSE ownerBoot
       /\ UNCHANGED <<boot, runBoot, problem>>
Inspect == /\ phase = "inspect"
           /\ phase' = IF problem # "root" \/ Fault = "root" THEN "verify" ELSE "refused"
           /\ UNCHANGED <<boot, ownerBoot, runBoot, problem>>
Verify == /\ phase = "verify"
          /\ phase' = IF problem # "witness" \/ Fault = "witness" THEN "close" ELSE "refused"
          /\ UNCHANGED <<boot, ownerBoot, runBoot, problem>>
Close == /\ phase = "close"
         /\ phase' = IF problem \notin {"lease", "record"} \/ Fault = problem
                     THEN "verified" ELSE "refused"
         /\ UNCHANGED <<boot, ownerBoot, runBoot, problem>>

\* History can change between the two reads. From Pin onwards the provider
\* lease excludes other supported writers. Inject loss of its final proof, a
\* changed owner inode, or an observation failure before the related check.
LoseEvidence == /\ problem = "none"
                /\ phase \in {"reserve", "pin", "inspect", "verify", "close"}
                /\ problem' \in CASE phase \in {"reserve", "pin"} -> History
                                 [] phase = "inspect" -> Live
                                 [] phase = "verify" -> {"witness", "lease", "record"}
                                 [] OTHER -> {"lease", "record"}
                /\ UNCHANGED <<phase, boot, ownerBoot, runBoot>>
RetireAndBoot == /\ phase = "verified" /\ boot = 2
                 /\ boot' = 3 /\ runBoot' = 0 /\ phase' = "select"
                 /\ UNCHANGED <<ownerBoot, problem>>
Finish == /\ phase = "refused" \/ (phase = "verified" /\ boot = 3)
          /\ UNCHANGED vars
Next == Select \/ Reserve \/ Pin \/ Inspect \/ Verify \/ Close
        \/ LoseEvidence \/ RetireAndBoot \/ Finish
Spec == Init /\ [][Next]_vars
Preserve == /\ phase \in {"select", "reserve", "pin", "inspect", "verify",
                           "close", "verified", "refused"}
            /\ boot \in {2, 3} /\ ownerBoot = 1 /\ runBoot \in {0, boot}
            /\ problem \in History \cup Live \cup {"none"}
            /\ (phase = "verified" => (runBoot = boot /\ problem = "none"))
ReopenedTwice == ~(phase = "verified" /\ boot = 3)
=======================================================================
