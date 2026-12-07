------------------------------ MODULE RemoveData ------------------------------
\* HACK-3019: `hack down --remove-data` for a native-format project on the
\* Compose backend. The question: after the user confirms, does the command
\* remove only the data volumes the project owns, and only once the stop is
\* confirmed, and does a partial removal report exactly what it removed?
\*
\* Owned      - the volume names the receipt retains for this instance.
\* pc         - the command: "idle", "declined", "stopping", "stopped",
\*              "incomplete" (the stop could not be confirmed), "removing",
\*              "done", "partial" (a removal failed or refused part-way) or
\*              "refused" (the check before any removal refused).
\* running    - the project's containers or network may still exist.
\* stopConfirmed - the owned stop finished and was confirmed.
\* engine     - the owned names that still hold a volume on the engine.
\* replaced   - names whose volume another owner replaced (labels or birth no
\*              longer match the receipt).
\* similar    - a foreign volume whose name starts like the project's exists.
\* retained   - the receipt's retained storage facts.
\* removed    - what this command removed; removedForeign: it removed a volume
\*              it does not own (a replaced one, or the similar one).
\* reported   - what the command reported as removed.
\*
\* Switches (TRUE is this change):
\*   CheckIdentity - removal checks labels and birth before and at each removal.
\*   RequireStop   - removal starts only after a confirmed stop.
\*   ByOwner       - targets are the receipt's facts; FALSE selects by name
\*                   prefix as well (a broken control).
EXTENDS FiniteSets
CONSTANTS Owned, CheckIdentity, RequireStop, ByOwner

VARIABLES pc, running, stopConfirmed, engine, replaced, similar, retained,
          removed, removedForeign, reported
vars == <<pc, running, stopConfirmed, engine, replaced, similar, retained,
          removed, removedForeign, reported>>

States == {"idle", "declined", "stopping", "stopped", "incomplete", "removing",
           "done", "partial", "refused"}
Ended == {"declined", "done", "partial", "refused"}

TypeOK ==
    /\ pc \in States
    /\ running \in BOOLEAN /\ stopConfirmed \in BOOLEAN
    /\ engine \subseteq Owned /\ replaced \subseteq Owned
    /\ similar \in BOOLEAN /\ retained \subseteq Owned
    /\ removed \subseteq Owned /\ removedForeign \in BOOLEAN
    /\ reported \subseteq Owned

Init ==
    /\ pc = "idle" /\ running \in BOOLEAN /\ stopConfirmed = FALSE
    /\ engine = Owned /\ replaced = {} /\ similar = TRUE
    /\ retained = Owned /\ removed = {} /\ removedForeign = FALSE
    /\ reported = {}

\* --- The environment ---------------------------------------------------------
\* Another owner replaces a volume at one of the project's names. The mutation
\* lock serializes Hack commands; it does not stop another Docker client.
Replace(v) ==
    /\ pc \notin Ended
    /\ v \in engine /\ v \notin replaced
    /\ replaced' = replaced \cup {v}
    /\ UNCHANGED <<pc, running, stopConfirmed, engine, similar, retained,
                   removed, removedForeign, reported>>

\* --- The command -------------------------------------------------------------
\* `--yes`, or a prompt answered yes. `--json` without `--yes` refuses before
\* this point, as a declined prompt does: nothing is stopped or removed.
Confirm ==
    /\ pc = "idle" /\ pc' = "stopping"
    /\ UNCHANGED <<running, stopConfirmed, engine, replaced, similar, retained,
                   removed, removedForeign, reported>>
Decline ==
    /\ pc = "idle" /\ pc' = "declined"
    /\ UNCHANGED <<running, stopConfirmed, engine, replaced, similar, retained,
                   removed, removedForeign, reported>>

\* The same owned stop as `hack down`: complete only when no owned container or
\* network remains and the stop receipt is saved.
StopComplete ==
    /\ pc = "stopping"
    /\ pc' = "stopped" /\ running' = FALSE /\ stopConfirmed' = TRUE
    /\ UNCHANGED <<engine, replaced, similar, retained, removed,
                   removedForeign, reported>>
StopUncertain ==
    /\ pc = "stopping" /\ pc' = "incomplete"
    /\ UNCHANGED <<running, stopConfirmed, engine, replaced, similar, retained,
                   removed, removedForeign, reported>>

\* Every target is checked before the first removal: a replaced volume refuses
\* the whole removal and nothing is removed.
Verify ==
    /\ \/ pc = "stopped"
       \/ ~RequireStop /\ pc = "incomplete"
    /\ IF CheckIdentity /\ retained \cap replaced /= {}
          THEN pc' = "refused" /\ reported' = removed
          ELSE pc' = "removing" /\ UNCHANGED reported
    /\ UNCHANGED <<running, stopConfirmed, engine, replaced, similar, retained,
                   removed, removedForeign>>

\* One target: checked again, removed, then dropped from the receipt.
RemoveOne(v) ==
    /\ pc = "removing" /\ v \in retained
    /\ IF CheckIdentity /\ v \in replaced
          THEN /\ pc' = "partial" /\ reported' = removed
               /\ UNCHANGED <<engine, retained, removed, removedForeign>>
          ELSE /\ engine' = engine \ {v} /\ retained' = retained \ {v}
               /\ removed' = removed \cup {v}
               /\ removedForeign' = (removedForeign \/ v \in replaced)
               /\ UNCHANGED <<pc, reported>>
    /\ UNCHANGED <<running, stopConfirmed, replaced, similar>>

\* The engine refuses or fails one removal: the volume and its fact are kept.
RemoveFails(v) ==
    /\ pc = "removing" /\ v \in retained
    /\ pc' = "partial" /\ reported' = removed
    /\ UNCHANGED <<running, stopConfirmed, engine, replaced, similar, retained,
                   removed, removedForeign>>

\* Broken control: a name-prefix selection also removes the similar volume.
RemoveSimilar ==
    /\ ~ByOwner /\ pc = "removing" /\ similar
    /\ similar' = FALSE /\ removedForeign' = TRUE
    /\ UNCHANGED <<pc, running, stopConfirmed, engine, replaced, retained,
                   removed, reported>>

Finish ==
    /\ pc = "removing" /\ retained = {}
    /\ pc' = "done" /\ reported' = removed
    /\ UNCHANGED <<running, stopConfirmed, engine, replaced, similar, retained,
                   removed, removedForeign>>

Next ==
    \/ Confirm \/ Decline \/ StopComplete \/ StopUncertain \/ Verify
    \/ Finish \/ RemoveSimilar
    \/ \E v \in Owned : Replace(v) \/ RemoveOne(v) \/ RemoveFails(v)
Spec == Init /\ [][Next]_vars

\* Never remove a volume the project does not own.
OnlyOwned == ~removedForeign
\* Never remove anything unless the user confirmed and the stop was confirmed.
NoRemovalWithoutStop == removed /= {} => stopConfirmed
\* A declined prompt, an unconfirmed stop or a refused check removes nothing.
KeptWhenNotConfirmed ==
    pc \in {"declined", "incomplete", "refused"} => removed = {}
\* The report names exactly what was removed.
ReportExact == pc \in Ended => reported = removed
\* The receipt never keeps a fact for a removed volume, and keeps every other.
ReceiptMatches == /\ retained \cap removed = {}
                  /\ retained \cup removed = Owned
\* A finished removal leaves no retained fact behind.
DoneIsEmpty == pc = "done" => retained = {} /\ removed = Owned

Safe == /\ TypeOK /\ OnlyOwned /\ NoRemovalWithoutStop
        /\ KeptWhenNotConfirmed /\ ReportExact /\ ReceiptMatches
        /\ DoneIsEmpty

\* Reachability controls (expected to fail in the positive model).
NeverDone == pc /= "done"
NeverPartial == ~(pc = "partial" /\ removed /= {})
=============================================================================
