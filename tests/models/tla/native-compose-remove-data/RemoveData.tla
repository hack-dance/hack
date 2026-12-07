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
\* slots      - names whose private witness slot directory still exists. A
\*              receipt-recorded v3 witness whose slot is gone reads as pending
\*              carrier work: the stop never settles again, so a retry can
\*              neither forget nor remove that volume.
\*
\* Switches (TRUE is this change):
\*   CheckIdentity - removal checks labels and birth before and at each removal.
\*   RequireStop   - removal starts only after a confirmed stop.
\*   ByOwner       - targets are the receipt's facts; FALSE selects by name
\*                   prefix as well (a broken control).
\*   SaveFirst     - after a removal the receipt is saved without the fact and
\*                   witness before the slot is retired; FALSE retires the slot
\*                   first (the order before the fix, a broken control).
\*
\* Not modelled: the retry. A slot left behind by an interruption after the save
\* is unrecorded; the next removal retires every unrecorded slot first.
EXTENDS FiniteSets
CONSTANTS Owned, CheckIdentity, RequireStop, ByOwner, SaveFirst

VARIABLES pc, running, stopConfirmed, engine, replaced, similar, retained,
          removed, removedForeign, reported, slots
vars == <<pc, running, stopConfirmed, engine, replaced, similar, retained,
          removed, removedForeign, reported, slots>>

States == {"idle", "declined", "stopping", "stopped", "incomplete", "removing",
           "done", "partial", "refused", "interrupted"}
Ended == {"declined", "done", "partial", "refused"}

TypeOK ==
    /\ pc \in States
    /\ running \in BOOLEAN /\ stopConfirmed \in BOOLEAN
    /\ engine \subseteq Owned /\ replaced \subseteq Owned
    /\ similar \in BOOLEAN /\ retained \subseteq Owned
    /\ removed \subseteq Owned /\ removedForeign \in BOOLEAN
    /\ reported \subseteq Owned /\ slots \subseteq Owned

Init ==
    /\ pc = "idle" /\ running \in BOOLEAN /\ stopConfirmed = FALSE
    /\ engine = Owned /\ replaced = {} /\ similar = TRUE
    /\ retained = Owned /\ removed = {} /\ removedForeign = FALSE
    /\ reported = {} /\ slots = Owned

\* A removed target whose receipt save or slot retirement has not run yet.
Inflight == (removed \cap retained) \cup (removed \cap slots)

\* --- The environment ---------------------------------------------------------
\* Another owner replaces a volume at one of the project's names. The mutation
\* lock serializes Hack commands; it does not stop another Docker client.
Replace(v) ==
    /\ pc \notin Ended
    /\ v \in engine /\ v \notin replaced
    /\ replaced' = replaced \cup {v}
    /\ UNCHANGED <<pc, running, stopConfirmed, engine, similar, retained,
                   removed, removedForeign, reported, slots>>

\* --- The command -------------------------------------------------------------
\* `--yes`, or a prompt answered yes. `--json` without `--yes` refuses before
\* this point, as a declined prompt does: nothing is stopped or removed.
Confirm ==
    /\ pc = "idle" /\ pc' = "stopping"
    /\ UNCHANGED <<running, stopConfirmed, engine, replaced, similar, retained,
                   removed, removedForeign, reported, slots>>
Decline ==
    /\ pc = "idle" /\ pc' = "declined"
    /\ UNCHANGED <<running, stopConfirmed, engine, replaced, similar, retained,
                   removed, removedForeign, reported, slots>>

\* The same owned stop as `hack down`: complete only when no owned container or
\* network remains and the stop receipt is saved.
StopComplete ==
    /\ pc = "stopping"
    /\ pc' = "stopped" /\ running' = FALSE /\ stopConfirmed' = TRUE
    /\ UNCHANGED <<engine, replaced, similar, retained, removed,
                   removedForeign, reported, slots>>
StopUncertain ==
    /\ pc = "stopping" /\ pc' = "incomplete"
    /\ UNCHANGED <<running, stopConfirmed, engine, replaced, similar, retained,
                   removed, removedForeign, reported, slots>>

\* Every target is checked before the first removal: a replaced volume refuses
\* the whole removal and nothing is removed.
Verify ==
    /\ \/ pc = "stopped"
       \/ ~RequireStop /\ pc = "incomplete"
    /\ IF CheckIdentity /\ retained \cap replaced /= {}
          THEN pc' = "refused" /\ reported' = removed
          ELSE pc' = "removing" /\ UNCHANGED reported
    /\ UNCHANGED <<running, stopConfirmed, engine, replaced, similar, retained,
                   removed, removedForeign, slots>>

\* One target: checked again and removed. With SaveFirst the receipt is then
\* saved without its fact and witness in the same step; the slot goes after.
\* Without it the slot goes in this step and the receipt save comes after.
RemoveOne(v) ==
    /\ pc = "removing" /\ v \in retained /\ Inflight = {}
    /\ IF CheckIdentity /\ v \in replaced
          THEN /\ pc' = "partial" /\ reported' = removed
               /\ UNCHANGED <<engine, retained, removed, removedForeign, slots>>
          ELSE /\ engine' = engine \ {v}
               /\ removed' = removed \cup {v}
               /\ removedForeign' = (removedForeign \/ v \in replaced)
               /\ IF SaveFirst
                     THEN retained' = retained \ {v} /\ UNCHANGED slots
                     ELSE slots' = slots \ {v} /\ UNCHANGED retained
               /\ UNCHANGED <<pc, reported>>
    /\ UNCHANGED <<running, stopConfirmed, replaced, similar>>

\* SaveFirst: the receipt no longer records v, so its slot is retired.
RetireSlot(v) ==
    /\ SaveFirst /\ pc = "removing" /\ v \in removed \cap slots
    /\ slots' = slots \ {v}
    /\ UNCHANGED <<pc, running, stopConfirmed, engine, replaced, similar,
                   retained, removed, removedForeign, reported>>

\* Broken control: the slot went first; now the receipt is saved without v.
SaveRecord(v) ==
    /\ ~SaveFirst /\ pc = "removing" /\ v \in removed \cap retained
    /\ retained' = retained \ {v}
    /\ UNCHANGED <<pc, running, stopConfirmed, engine, replaced, similar,
                   removed, removedForeign, reported, slots>>

\* The command dies (or a store write fails) between a target's two writes.
Interrupt ==
    /\ pc = "removing" /\ Inflight /= {}
    /\ pc' = "interrupted"
    /\ UNCHANGED <<running, stopConfirmed, engine, replaced, similar, retained,
                   removed, removedForeign, reported, slots>>

\* The engine refuses or fails one removal: the volume and its fact are kept.
RemoveFails(v) ==
    /\ pc = "removing" /\ v \in retained /\ Inflight = {}
    /\ pc' = "partial" /\ reported' = removed
    /\ UNCHANGED <<running, stopConfirmed, engine, replaced, similar, retained,
                   removed, removedForeign, slots>>

\* Broken control: a name-prefix selection also removes the similar volume.
RemoveSimilar ==
    /\ ~ByOwner /\ pc = "removing" /\ similar
    /\ similar' = FALSE /\ removedForeign' = TRUE
    /\ UNCHANGED <<pc, running, stopConfirmed, engine, replaced, retained,
                   removed, reported, slots>>

Finish ==
    /\ pc = "removing" /\ retained = {} /\ Inflight = {}
    /\ pc' = "done" /\ reported' = removed
    /\ UNCHANGED <<running, stopConfirmed, engine, replaced, similar, retained,
                   removed, removedForeign, slots>>

Next ==
    \/ Confirm \/ Decline \/ StopComplete \/ StopUncertain \/ Verify
    \/ Finish \/ RemoveSimilar \/ Interrupt
    \/ \E v \in Owned : \/ Replace(v) \/ RemoveOne(v) \/ RemoveFails(v)
                       \/ RetireSlot(v) \/ SaveRecord(v)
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
\* Every witness the receipt records keeps its slot, even when interrupted, so a
\* retry finds a settled stop and can forget or remove the volume.
WitnessHasSlot == retained \subseteq slots
\* A finished removal leaves no retained fact behind.
DoneIsEmpty == pc = "done" => retained = {} /\ removed = Owned /\ slots = {}

Safe == /\ TypeOK /\ OnlyOwned /\ NoRemovalWithoutStop
        /\ KeptWhenNotConfirmed /\ ReportExact /\ ReceiptMatches
        /\ WitnessHasSlot /\ DoneIsEmpty

\* Reachability controls (expected to fail in the positive model).
NeverDone == pc /= "done"
NeverPartial == ~(pc = "partial" /\ removed /= {})
=============================================================================
