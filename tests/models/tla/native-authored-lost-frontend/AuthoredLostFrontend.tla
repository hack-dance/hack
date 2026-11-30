----------------------- MODULE AuthoredLostFrontend -----------------------
\* HACK-2775: a native authored project started with a foreground `hack up`
\* whose frontend (the CLI) is killed, or whose terminal is closed, while its
\* detached graph owner runs a ready graph. The user then runs `hack down`.
\*
\* Source mapping:
\*   Kill          the frontend's process group gets SIGKILL (the owner is in
\*                 its own group and keeps running)
\*   Hangup        SIGHUP to the frontend's group: native-authored-command.ts
\*                 runAuthoredLifecycle requests the Ctrl-C stop (Hup = FALSE
\*                 is the code before: no handler, so the frontend died)
\*   BeginStop     runtime-core native/foreground.rs serve: the frontend watch
\*                 registered after Ready (watch_started_frontend) wakes the
\*                 owner, which runs its retaining cleanup (Watch = FALSE is
\*                 the code before: no watch, the owner ran on)
\*   FinishStop    the cleanup commits the removed receipt
\*   Exit          the owner exits: with its frontend lost it keeps its
\*                 publication (frontend_lost(), Keep = FALSE finishes it as on
\*                 an answered stop); with its frontend present it finishes it
\*   Die           the owner is killed while running (never during its own
\*                 stop: outside this model, see the coverage notes)
\*   Retire        the present frontend retires its own records and exits (129
\*                 after SIGHUP)
\*   Down          `hack down`: the frontend's stop endpoint refuses
\*                 (StopUnavailable), so the dead-owner recovery runs
\*   Wait          native-authored-project-recovery.ts awaitLostFrontendOwner:
\*                 before any lock, poll while the owner of a lost frontend
\*                 still runs, at most MaxPolls (Wait = FALSE is the code
\*                 before), then refuse with the rerun step
\*   Recover       recovery-selection, recover-live-owner and the retirement
\*                 of the frontend's records; a removed receipt is admitted for
\*                 a ready run (removedAfterReady, AdmitRemoved = FALSE is the
\*                 code before); an absent publication cannot be selected
\*   Rerun         the user follows the "still stopping" refusal
\* why names a refusal: "stopping" (wait, then run hack down again) or
\* "unnamed" (a refusal that names no step that works).
EXTENDS Naturals, TLC
CONSTANTS Watch, Keep, Wait, AdmitRemoved, Hup, MaxPolls
VARIABLES frontend, owner, graph, pub, records, pc, polls, why
vars == <<frontend, owner, graph, pub, records, pc, polls, why>>
downVars == <<pc, polls, why>>

Frontends == {"present", "stopping", "gone"}
Owners == {"running", "stopping", "exited"}
Graphs == {"ready", "stopping", "removed"}
Steps == {"idle", "wait", "recover", "done", "refused"}
Whys == {"none", "stopping", "unnamed"}

TypeOK == /\ frontend \in Frontends /\ owner \in Owners /\ graph \in Graphs
          /\ pub \in BOOLEAN /\ records \in BOOLEAN
          /\ pc \in Steps /\ polls \in 0..MaxPolls /\ why \in Whys

\* A ready foreground run: frontend, owner, publication and records present.
Init == /\ frontend = "present" /\ owner = "running" /\ graph = "ready"
        /\ pub = TRUE /\ records = TRUE
        /\ pc = "idle" /\ polls = 0 /\ why = "none"

Kill == /\ frontend = "present" /\ frontend' = "gone"
        /\ UNCHANGED <<owner, graph, pub, records>> /\ UNCHANGED downVars
\* A closed terminal: the Ctrl-C stop, or (before) a killed frontend.
Hangup == /\ frontend = "present" /\ owner = "running" /\ graph = "ready"
          /\ IF Hup
             THEN /\ frontend' = "stopping" /\ owner' = "stopping"
                  /\ graph' = "stopping"
             ELSE /\ frontend' = "gone" /\ UNCHANGED <<owner, graph>>
          /\ UNCHANGED <<pub, records>> /\ UNCHANGED downVars
BeginStop == /\ Watch /\ frontend = "gone" /\ owner = "running"
             /\ graph = "ready"
             /\ owner' = "stopping" /\ graph' = "stopping"
             /\ UNCHANGED <<frontend, pub, records>> /\ UNCHANGED downVars
FinishStop == /\ owner = "stopping" /\ graph = "stopping"
              /\ graph' = "removed"
              /\ UNCHANGED <<frontend, owner, pub, records>>
              /\ UNCHANGED downVars
\* Checked after the cleanup: a frontend still present gets an answered stop.
Exit == /\ owner = "stopping" /\ graph = "removed"
        /\ owner' = "exited"
        /\ pub' = (frontend = "gone" /\ Keep)
        /\ UNCHANGED <<frontend, graph, records>> /\ UNCHANGED downVars
Die == /\ owner = "running" /\ owner' = "exited"
       /\ UNCHANGED <<frontend, graph, pub, records>> /\ UNCHANGED downVars
Retire == /\ frontend = "stopping" /\ owner = "exited" /\ ~pub
          /\ records' = FALSE /\ frontend' = "gone"
          /\ UNCHANGED <<owner, graph, pub>> /\ UNCHANGED downVars

Refuse(w) == pc' = "refused" /\ why' = w

\* The user runs `hack down` once the frontend is gone and its records remain.
Down == /\ pc = "idle" /\ frontend = "gone" /\ records
        /\ pc' = "wait" /\ UNCHANGED <<polls, why>>
        /\ UNCHANGED <<frontend, owner, graph, pub, records>>
\* Poll while the owner still runs, within the bound; then refuse or recover.
WaitOwner ==
    /\ pc = "wait"
    /\ IF owner = "exited"
       THEN pc' = "recover" /\ UNCHANGED <<polls, why>>
       ELSE IF Wait /\ polls < MaxPolls
            THEN polls' = polls + 1 /\ UNCHANGED <<pc, why>>
            ELSE Refuse(IF Wait THEN "stopping" ELSE "unnamed")
                 /\ UNCHANGED polls
    /\ UNCHANGED <<frontend, owner, graph, pub, records>>
\* The dead-owner recovery: it needs the owner's publication as its evidence.
Recover ==
    /\ pc = "recover"
    /\ IF pub /\ (graph = "ready" \/ (graph = "removed" /\ AdmitRemoved))
       THEN /\ graph' = "removed" /\ pub' = FALSE /\ records' = FALSE
            /\ pc' = "done" /\ UNCHANGED why
       ELSE /\ Refuse("unnamed") /\ UNCHANGED <<graph, pub, records>>
    /\ UNCHANGED <<frontend, owner, polls>>
Rerun == /\ pc = "refused" /\ why = "stopping"
         /\ pc' = "wait" /\ polls' = 0 /\ why' = "none"
         /\ UNCHANGED <<frontend, owner, graph, pub, records>>

OwnerNext == Kill \/ Hangup \/ BeginStop \/ FinishStop \/ Exit \/ Die \/ Retire
DownNext == Down \/ WaitOwner \/ Recover \/ Rerun
Next == OwnerNext \/ DownNext
Spec == Init /\ [][Next]_vars
\* The owner finishes a stop it can take, the frontend its own retirement,
\* and the user runs `hack down` and follows its named rerun. Kill, Hangup and
\* Die are never forced.
FairSpec == /\ Spec
            /\ WF_vars(BeginStop) /\ WF_vars(FinishStop) /\ WF_vars(Exit)
            /\ WF_vars(Retire)
            /\ WF_vars(Down) /\ WF_vars(WaitOwner) /\ WF_vars(Recover)
            /\ WF_vars(Rerun)

\* Success means the run is removed with its data and nothing is left behind.
DoneIsStopped == pc = "done" =>
    /\ graph = "removed" /\ owner = "exited" /\ ~pub /\ ~records
\* Every refusal names a step that works: wait for the owner, then rerun.
NoDeadEnd == pc = "refused" => why = "stopping"
\* A running or stopping owner is never recovered as dead.
NoLiveRecovery == pc = "recover" => owner = "exited"
\* Once the frontend stops or is lost, the project is eventually stopped and
\* its records retired: by the frontend itself after SIGHUP, or by `hack down`.
Stopped == graph = "removed" /\ ~records /\ ~pub
Recovers == (frontend # "present") ~> Stopped
=============================================================================
