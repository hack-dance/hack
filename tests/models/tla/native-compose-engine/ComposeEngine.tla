---------------------------- MODULE ComposeEngine -----------------------------
\* One checkout, one generation, two responding daemons at one endpoint.
\* The generation already runs on A. B's empty inventory is true of B only.
\* A workload dispatch and its adjacent daemon check are one step. The model
\* cannot observe a complete swap and return between two checks.
EXTENDS FiniteSets
CONSTANTS CheckDispatch, CheckFinal, CheckRecovery, CheckRemoval, CheckRebind

VARIABLES phase, selected, running, pending, retained, volume, committedBy
vars == <<phase, selected, running, pending, retained, volume, committedBy>>
Engines == {"A", "B"}
Choices == Engines \cup {"unreadable", "other-client"}
Open == {"armed", "started", "observed", "lost", "stopping", "absent", "rebound"}
Matches == selected = "A"
Allowed(flag) == Matches \/ (~flag /\ selected = "B")

Init ==
  /\ phase = "saved"
  /\ selected = "A"
  /\ running = {"A"}
  /\ pending = FALSE
  /\ retained \in BOOLEAN
  /\ volume = retained
  /\ committedBy = "A"

Change ==
  /\ selected' \in Choices \ {selected}
  /\ UNCHANGED <<phase, running, pending, retained, volume, committedBy>>

Arm ==
  /\ phase = "saved" /\ Matches
  /\ phase' = "armed" /\ pending' = TRUE
  /\ UNCHANGED <<selected, running, retained, volume, committedBy>>

Dispatch ==
  /\ phase = "armed" /\ Allowed(CheckDispatch)
  /\ phase' \in {"lost", "started"}
  /\ running' = running \cup {selected}
  /\ UNCHANGED <<selected, pending, retained, volume, committedBy>>

Observe ==
  /\ phase = "started" /\ Matches /\ selected \in running
  /\ phase' = "observed"
  /\ UNCHANGED <<selected, running, pending, retained, volume, committedBy>>

Commit ==
  /\ phase = "observed" /\ Allowed(CheckFinal)
  /\ phase' = "ready" /\ pending' = FALSE
  /\ committedBy' = selected
  /\ UNCHANGED <<selected, running, retained, volume>>

\* An interrupted intent can be stopped without replaying startup. A stop on
\* the replacement observes absence even if the original still runs.
Stop ==
  /\ phase \in {"saved", "armed", "lost", "started", "observed", "ready"}
  /\ Allowed(CheckRecovery)
  /\ phase' = "stopping" /\ pending' = TRUE
  /\ UNCHANGED <<selected, running, retained, volume, committedBy>>

StopChild ==
  /\ phase = "stopping" /\ Allowed(CheckRecovery)
  /\ phase' = "absent" /\ running' = running \ {selected}
  /\ UNCHANGED <<selected, pending, retained, volume, committedBy>>

Stopped ==
  /\ phase = "absent" /\ Allowed(CheckRecovery) /\ selected \notin running
  /\ phase' = "stopped" /\ pending' = FALSE /\ committedBy' = selected
  /\ UNCHANGED <<selected, running, retained, volume>>

\* One removal can lose its reply after deleting the original volume. A
\* retry forgets it only after proving absence on the recorded daemon.
Remove ==
  /\ phase = "stopped" /\ Matches /\ volume
  /\ volume' = FALSE
  /\ UNCHANGED <<phase, selected, running, pending, retained, committedBy>>

Forget ==
  /\ phase = "stopped" /\ retained /\ Allowed(CheckRemoval)
  /\ (~volume \/ selected = "B")
  /\ phase' = "reset" /\ retained' = FALSE
  /\ UNCHANGED <<selected, running, pending, volume, committedBy>>

\* End at the first new intent. The completed stop is the evidence of
\* absence. An empty observation on B cannot stand in for that stop.
Rebind ==
  /\ phase = "stopped" /\ selected = "B"
  /\ ~CheckRebind \/ ~retained
  /\ phase' = "rebound" /\ pending' = TRUE /\ committedBy' = selected
  /\ UNCHANGED <<selected, running, retained, volume>>

Next == Change \/ Arm \/ Dispatch \/ Observe \/ Commit \/ Stop \/ StopChild
        \/ Stopped \/ Remove \/ Forget \/ Rebind
Spec == Init /\ [][Next]_vars
OnlyOriginal == running \subseteq {"A"}
VerifiedReady == phase # "ready" \/ (committedBy = "A" /\ running = {"A"})
ConfirmedStop == phase \notin {"stopped", "reset"} \/ running = {}
KeepFacts == volume => retained
Released == phase # "rebound" \/ (running = {} /\ ~retained /\ ~volume)
Safe == /\ OnlyOriginal /\ VerifiedReady /\ ConfirmedStop /\ KeepFacts
        /\ Released
        /\ pending = (phase \in Open)
        /\ selected \in Choices /\ committedBy \in Engines
NeverReady == phase # "ready"
NeverReset == phase # "reset"
NeverRebound == phase # "rebound"
=============================================================================
