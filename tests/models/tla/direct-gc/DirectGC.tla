----------------------------- MODULE DirectGC -----------------------------
CONSTANT Inherit
VARIABLES launch, gc, parent, pinned, disk
vars == <<launch, gc, parent, pinned, disk>>

Init == /\ launch = "idle" /\ gc = "idle"
        /\ parent = TRUE /\ pinned = FALSE /\ disk = TRUE

\* A shared selection lease lasts until durable intent. A stopped
\* project retains its selection. Model one previously unowned disk.
Select == /\ launch = "idle" /\ disk
          /\ (gc # "scanned" \/ (~parent /\ ~Inherit))
          /\ launch' = "selecting"
          /\ UNCHANGED <<gc, parent, pinned, disk>>

Advance == /\ launch \in {"selecting", "starting", "live"}
           /\ launch' = CASE launch = "selecting" -> "starting"
                          [] launch = "starting" -> "live"
                          [] OTHER -> "stopped"
           /\ UNCHANGED <<gc, parent, pinned, disk>>

Scan == /\ gc = "idle" /\ launch # "selecting"
        /\ pinned' = (launch # "idle") /\ gc' = "scanned"
        /\ UNCHANGED <<launch, parent, disk>>

Crash == /\ gc = "scanned" /\ parent /\ parent' = FALSE
         /\ UNCHANGED <<launch, gc, pinned, disk>>

Collect == /\ gc = "scanned" /\ gc' = "done"
           /\ disk' = pinned
           /\ UNCHANGED <<launch, parent, pinned>>

Next == Select \/ Advance \/ Scan \/ Crash \/ Collect \/ UNCHANGED vars
Spec == Init /\ [][Next]_vars
Preserve == launch # "idle" => disk
=============================================================================
