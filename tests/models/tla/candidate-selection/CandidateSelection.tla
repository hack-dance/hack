------------------------- MODULE CandidateSelection -------------------------
EXTENDS Naturals, FiniteSets
CONSTANT UnsafeReplacement
VARIABLES bundles, selected, writer, snapshot, launch, pinned
vars == <<bundles, selected, writer, snapshot, launch, pinned>>
Launchers == {1, 2}

(* Launcher 1 represents a predecessor already running with its lifetime lease.
   Launcher 2 validates and spawns while a single serialized installer runs.
   The writer's lifetime/publication leases exclude destructive work/other writers.
   Atomic receipt rename is separate from bundle publication; a crash keeps both.
   File/receipt integrity, kernel lock inode identity, fsync and native data-format
   compatibility are assumptions, not properties established by this model. *)
Init == /\ bundles = {1}
        /\ selected = 1
        /\ writer = "idle"
        /\ snapshot = "free"
        /\ launch = [l \in Launchers |-> IF l = 1 THEN "running" ELSE "idle"]
        /\ pinned = [l \in Launchers |-> IF l = 1 THEN 1 ELSE 0]

Download == /\ writer = "idle" /\ writer' = "download"
            /\ UNCHANGED <<bundles, selected, snapshot, launch, pinned>>
Verify == /\ writer = "download" /\ writer' = "ready"
          /\ UNCHANGED <<bundles, selected, snapshot, launch, pinned>>
Publish == /\ writer = "ready" /\ snapshot = "free"
           /\ writer' = "published" /\ snapshot' = "writer"
           /\ bundles' = IF UnsafeReplacement THEN {2} ELSE bundles \cup {2}
           /\ UNCHANGED <<selected, launch, pinned>>
Commit == /\ writer = "published" /\ snapshot = "writer"
          /\ selected' = 2 /\ writer' = "done" /\ snapshot' = "free"
          /\ UNCHANGED <<bundles, launch, pinned>>
(* Install retains a bundle without switching; interruption after publication
   has the same selection/bundle result. Earlier interruption publishes nothing. *)
Keep == /\ writer \in {"download", "ready", "published"}
        /\ writer' = "done"
        /\ snapshot' = IF snapshot = "writer" THEN "free" ELSE snapshot
        /\ UNCHANGED <<bundles, selected, launch, pinned>>
Pin == /\ launch[2] = "idle" /\ snapshot = "free"
       /\ snapshot' = "launch" /\ launch' = [launch EXCEPT ![2] = "pinning"]
       /\ pinned' = [pinned EXCEPT ![2] = selected]
       /\ UNCHANGED <<bundles, selected, writer>>
Spawn == /\ launch[2] = "pinning" /\ snapshot = "launch"
         /\ launch' = [launch EXCEPT ![2] = "running"] /\ snapshot' = "free"
         /\ UNCHANGED <<bundles, selected, writer, pinned>>
Exit(l) == /\ launch[l] = "running"
           /\ launch' = [launch EXCEPT ![l] = "done"]
           /\ UNCHANGED <<bundles, selected, writer, snapshot, pinned>>
Next == Download \/ Verify \/ Publish \/ Commit \/ Keep \/ Pin \/ Spawn
        \/ (\E l \in Launchers: Exit(l))
Spec == Init /\ [][Next]_vars
PinnedRetained == \A l \in Launchers:
                    launch[l] \in {"running", "pinning"} => pinned[l] \in bundles
SelectedRetained == selected \in bundles
PinMatchesSelection == launch[2] = "pinning" => pinned[2] = selected
=============================================================================
