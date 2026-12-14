------------------------- MODULE CandidateSelection -------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS UnsafeReplacement, UnsafeCleanup, UnsafeRetry
VARIABLES retry, bundles, selected, writer, snapshot, launch, pinned, staged, listed
vars == <<retry, bundles, selected, writer, snapshot, launch, pinned, staged, listed>>
Launchers == {1, 2}

(* Launcher 1 represents a predecessor already running with its lifetime lease.
   Launcher 2 validates and spawns while a single serialized installer runs.
   The writer's lifetime/publication leases exclude destructive work/other writers.
   Atomic receipt rename is separate from bundle publication; a crash keeps both.
   File/receipt integrity, kernel lock inode identity, fsync and native data-format
   compatibility are assumptions, not properties established by this model. *)
Init == /\ retry = "first"
        /\ bundles = {1}
        /\ selected = 1
        /\ writer = "idle"
        /\ snapshot = "free"
        /\ launch = [l \in Launchers |-> IF l = 1 THEN "running" ELSE "idle"]
        /\ pinned = [l \in Launchers |-> IF l = 1 THEN 1 ELSE 0]
        /\ staged = FALSE /\ listed = FALSE

Download == /\ writer = "idle" /\ snapshot = "free"
            /\ writer' = "download" /\ staged' = TRUE
            /\ UNCHANGED <<retry, bundles, selected, snapshot, launch, pinned, listed>>
Verify == /\ writer = "download" /\ writer' = "ready"
          /\ UNCHANGED <<retry, bundles, selected, snapshot, launch, pinned, staged, listed>>
Publish == /\ writer = "ready" /\ snapshot = "free"
           /\ writer' = "published" /\ snapshot' = "writer"
           /\ bundles' = IF UnsafeReplacement THEN {2} ELSE bundles \cup {2}
           /\ UNCHANGED <<retry, selected, launch, pinned, staged, listed>>
Commit == /\ writer = "published" /\ snapshot = "writer"
          /\ selected' = 2 /\ writer' = "done" /\ snapshot' = "free"
          /\ staged' = FALSE
          /\ UNCHANGED <<retry, bundles, launch, pinned, listed>>
(* Install may record the bundle without switching. Earlier interruption
   publishes nothing. A crash before registration is separate below. *)
Keep == /\ writer \in {"download", "ready", "published"}
        /\ writer' = "cleanup"
        /\ UNCHANGED <<retry, bundles, selected, snapshot, launch, pinned, staged, listed>>
(* Verification failure must reacquire the snapshot before root-entry deletion.
   An interrupted install's abandoned stage is reaped under the same guard. *)
Cleanup == /\ writer = "cleanup"
           /\ (UnsafeCleanup \/ snapshot \in {"free", "writer"})
           /\ writer' = "done" /\ staged' = FALSE
           /\ snapshot' = IF snapshot = "writer" THEN "free" ELSE snapshot
           /\ UNCHANGED <<retry, bundles, selected, launch, pinned, listed>>
(* A crash between rename and the selection receipt releases both locks.
   A new writer can retry once. It must re-check the independently verified
   archive, pinned bundle and home lineage under the selection lock. *)
Interrupt == /\ writer = "published" /\ retry = "first"
             /\ writer' = "interrupted" /\ snapshot' = "free"
             /\ UNCHANGED <<retry, bundles, selected, launch, pinned, staged, listed>>
Retry == /\ writer = "interrupted" /\ snapshot = "free"
         /\ writer' = "checking" /\ snapshot' = "writer"
         /\ retry' \in {"match", "mismatch"}
         /\ UNCHANGED <<bundles, selected, launch, pinned, staged, listed>>
Recheck == /\ writer = "checking" /\ snapshot = "writer"
           /\ writer' = IF UnsafeRetry \/ retry = "match" THEN "published" ELSE "cleanup"
           /\ UNCHANGED <<retry, bundles, selected, snapshot, launch, pinned, staged, listed>>
Pin == /\ launch[2] = "idle" /\ snapshot = "free"
       /\ snapshot' = "launch" /\ launch' = [launch EXCEPT ![2] = "pinning"]
       /\ pinned' = [pinned EXCEPT ![2] = selected]
       /\ listed' = staged
       /\ UNCHANGED <<retry, bundles, selected, writer, staged>>
Spawn == /\ launch[2] = "pinning" /\ snapshot = "launch"
         /\ launch' = [launch EXCEPT ![2] = "running"] /\ snapshot' = "free"
         /\ listed' = FALSE
         /\ UNCHANGED <<retry, bundles, selected, writer, pinned, staged>>
Exit(l) == /\ launch[l] = "running"
           /\ launch' = [launch EXCEPT ![l] = "done"]
           /\ UNCHANGED <<retry, bundles, selected, writer, snapshot, pinned, staged, listed>>
Next == Download \/ Verify \/ Publish \/ Commit \/ Keep \/ Cleanup
        \/ Interrupt \/ Retry \/ Recheck \/ Pin \/ Spawn
        \/ (\E l \in Launchers: Exit(l))
Spec == Init /\ [][Next]_vars
PinnedRetained == \A l \in Launchers:
                    launch[l] \in {"running", "pinning"} => pinned[l] \in bundles
SelectedRetained == selected \in bundles
PinMatchesSelection == launch[2] = "pinning" => pinned[2] = selected
ListedStageRetained == listed => staged
VerifiedSelection == selected = 2 => retry # "mismatch"
NoRetryCommit == ~(selected = 2 /\ retry = "match")
=============================================================================
