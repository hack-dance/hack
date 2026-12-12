------------------------ MODULE InterruptedCreate --------------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLES phase, created, recorded, row, json, directory, disks, proc,
          activeBinary, legacyBinary, pc, request, originalRow, originalDirectory,
          recovered, automatic, crashes
vars == <<phase, created, recorded, row, json, directory, disks, proc,
          activeBinary, legacyBinary, pc, request, originalRow, originalDirectory,
          recovered, automatic, crashes>>

Init ==
    /\ phase \in {"creating", "initializing"}
    /\ created \in BOOLEAN /\ recorded \in BOOLEAN
    /\ row \in {"none", "own", "foreign"}
    /\ json \in BOOLEAN /\ disks \in BOOLEAN
    /\ directory \in {"absent", "empty", "partial", "symlink"}
    /\ proc \in {"absent", "active", "legacy", "unknown"}
    /\ activeBinary \in BOOLEAN /\ legacyBinary \in BOOLEAN
    /\ json => directory = "partial"
    /\ phase = "initializing" =>
         /\ ~created /\ ~recorded /\ row = "none" /\ ~json /\ ~disks
         /\ directory = "absent" /\ proc = "absent"
    /\ pc = "idle" /\ request = "none" /\ crashes = 0
    /\ originalRow = row /\ originalDirectory = directory
    /\ recovered = FALSE /\ automatic = FALSE

Legacy == phase = "creating" /\ ~created /\ ~recorded /\ ~json /\ row = "own"
CensusSafe == proc = "absent"
CensusAccepts == CensusSafe
    \/ (Fault = "missing-binary-absent" /\ ~activeBinary /\ proc \in {"active", "unknown"})
    \/ (Fault = "legacy-census-gated" /\ ~legacyBinary /\ proc = "legacy")
Allowed(command) ==
    /\ phase = "creating" /\ ~created /\ ~recorded /\ ~json /\ ~disks
    /\ (row # "foreign" \/ Fault = "cleanup-before-foreign-check") /\ CensusAccepts
    /\ command = "recover" \/ Legacy \/ Fault = "auto-recover-non-legacy"

\* The operation lease covers checks and effects. Admission and tree proofs on up
\* have already succeeded. Refusal is an outcome, never evidence of absence.
Begin(command) ==
    /\ pc = "idle" /\ phase = "creating" /\ request' = command
    /\ pc' = IF Allowed(command) THEN "checked" ELSE "refused"
    /\ automatic' = (command # "recover" /\ Allowed(command))
    /\ UNCHANGED <<phase, created, recorded, row, json, directory, disks, proc,
                   activeBinary, legacyBinary, originalRow, originalDirectory,
                   recovered, crashes>>

CleanDirectory ==
    /\ pc = "checked"
    /\ pc' = IF row = "foreign" THEN "refused"
              ELSE IF directory \in {"absent", "empty"}
                     \/ Fault \in {"recover-ignores-machine-dir", "delete-forced-nonempty"}
               THEN "directory-clean" ELSE "refused"
    /\ directory' = IF (directory = "empty" /\ Fault # "recover-ignores-machine-dir")
                          \/ Fault = "delete-forced-nonempty"
                     THEN "absent" ELSE directory
    /\ UNCHANGED <<phase, created, recorded, row, json, disks, proc, activeBinary,
                   legacyBinary, request, originalRow, originalDirectory,
                   recovered, automatic, crashes>>

DeleteRow ==
    /\ pc = "directory-clean" /\ row' = "none" /\ pc' = "row-deleted"
    /\ UNCHANGED <<phase, created, recorded, json, directory, disks, proc,
                   activeBinary, legacyBinary, request, originalRow, originalDirectory,
                   recovered, automatic, crashes>>

Commit ==
    /\ pc = "row-deleted" /\ phase' = "initializing" /\ pc' = "committed"
    /\ recovered' = TRUE
    /\ UNCHANGED <<created, recorded, row, json, directory, disks, proc,
                   activeBinary, legacyBinary, request, originalRow, originalDirectory,
                   automatic, crashes>>

\* A crash after either filesystem effect but before owner.save leaves creating.
\* With an emptied legacy DB, automatic retry refuses; explicit recover can finish.
Crash ==
    /\ pc \in {"directory-clean", "row-deleted"} /\ crashes = 0
    /\ crashes' = 1 /\ pc' = "idle" /\ request' = "none" /\ automatic' = FALSE
    /\ UNCHANGED <<phase, created, recorded, row, json, directory, disks, proc,
                   activeBinary, legacyBinary, originalRow, originalDirectory, recovered>>

Create ==
    /\ pc = "committed" /\ request = "up" /\ directory = "absent"
    /\ pc' = "create" /\ phase' = "creating"
    /\ UNCHANGED <<created, recorded, row, json, directory, disks, proc,
                   activeBinary, legacyBinary, request, originalRow, originalDirectory,
                   recovered, automatic, crashes>>

\* Explicit recovery and automatic down finish their request without starting.
FinishRecovery ==
    /\ pc = "committed" /\ request \in {"recover", "down"}
    /\ pc' = "idle" /\ request' = "none"
    /\ UNCHANGED <<phase, created, recorded, row, json, directory, disks, proc,
                   activeBinary, legacyBinary, originalRow, originalDirectory,
                   recovered, automatic, crashes>>

FreshUp ==
    /\ pc = "idle" /\ phase = "initializing" /\ ~created /\ ~recorded
    /\ directory = "absent" /\ pc' = "create" /\ phase' = "creating"
    /\ request' = "up"
    /\ UNCHANGED <<created, recorded, row, json, directory, disks, proc,
                   activeBinary, legacyBinary, originalRow, originalDirectory,
                   recovered, automatic, crashes>>

DownStopped ==
    /\ pc = "idle" /\ phase = "initializing" /\ ~created /\ ~recorded
    /\ pc' = "stopped" /\ request' = "down"
    /\ UNCHANGED <<phase, created, recorded, row, json, directory, disks, proc,
                   activeBinary, legacyBinary, originalRow, originalDirectory,
                   recovered, automatic, crashes>>

Next == (\E command \in {"up", "down", "recover"}: Begin(command))
        \/ CleanDirectory \/ DeleteRow \/ Commit \/ Crash \/ Create \/ DownStopped
        \/ FinishRecovery \/ FreshUp
        \* Completed/refused requests are quiescent, not protocol deadlocks.
        \/ (pc \in {"refused", "stopped", "create"} /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars
NoRecoverUnderProcess == recovered => proc = "absent"
NoAutoRecoverNonLegacy == recovered /\ automatic => originalRow = "own"
NoForeignDelete == originalRow = "foreign" => row = "foreign"
NoForeignCleanup == originalRow = "foreign" => directory = originalDirectory
NoStoppedProcess == pc = "stopped" => proc = "absent"
NoDataLoss == originalDirectory \in {"partial", "symlink"} => directory = originalDirectory
NoDeadEnd == pc = "committed" => directory = "absent"
Safety == NoRecoverUnderProcess /\ NoAutoRecoverNonLegacy /\ NoForeignDelete
          /\ NoForeignCleanup /\ NoStoppedProcess /\ NoDataLoss /\ NoDeadEnd
\* These two controls intentionally fail to establish positive-path reachability.
NoRecoveredDown == ~(recovered /\ pc = "stopped")
NoFreshCreate == ~(~recovered /\ pc = "create" /\ originalRow = "none")
=============================================================================
