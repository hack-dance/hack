----------------------- MODULE AuthoredLostFrontend -----------------------
\* HACK-2775, HACK-2780: a native authored project started with a foreground
\* `hack up` whose frontend (the CLI) is killed, or whose terminal is closed,
\* while its detached graph owner runs a ready graph. The user then runs
\* `hack down`. With Hooks the project has `down.before` / `down.after` and
\* host processes, which only a frontend may run (the dead-owner recovery
\* runs no hooks), so the owner never stops by itself and plain `hack down`
\* takes over the lost frontend's stop in the frontend's own order.
\*
\* Source mapping:
\*   Kill          the frontend's process group gets SIGKILL (the owner is in
\*                 its own group and keeps running)
\*   Hangup        SIGHUP: native-authored-command.ts runs the Ctrl-C stop
\*                 (with its hooks), exit 129 (Hup = FALSE: the frontend died)
\*   BeginStop     runtime-core native/foreground.rs serve, FrontendLoss::Stop:
\*                 a no-hook owner stops itself once its frontend is lost
\*                 (Watch = FALSE: an owner from an earlier release; with
\*                 Hooks, SelfStopHooks = TRUE is the rejected design)
\*   FinishStop    the cleanup commits the removed receipt
\*   Exit          the owner exits: with its frontend lost it keeps its
\*                 publication (Keep); with its frontend present, or after
\*                 an answered cleanup, it finishes it
\*   Die           the owner is killed while running
\*   Retire        the present frontend retires its own records and exits
\*   Down          `hack down`: the frontend's stop endpoint refuses, so
\*                 native-authored-project-recovery.ts runs
\*   WaitOwner     awaitLostFrontendOwner (no hooks): poll while the owner of
\*                 a lost frontend runs, at most MaxPolls; then, with
\*                 Takeover, take over (an owner that never stops itself),
\*                 else refuse "stopping"
\*   Recover       the dead-owner recovery (recovery-selection and
\*                 recover-live-owner); it needs the owner's publication and
\*                 runs no hooks; it stops host processes
\*   Before*       selectTakeoverIntent: down.before through the successor
\*                 hook journal; a failure vetoes the stop
\*   Cleanup       the owner's own authenticated `control --action cleanup`;
\*                 CleanupUnanswered: the owner died first, so the request
\*                 fails with the rerun refusal (StillStopping)
\*   StopHosts     store.retireHostProcesses (token-bound mux adoption)
\*   After         down.after, only after removal and a successful before
\*   RetireRecords the takeover intent from native removal on
\*   DownCrash     the `hack down` dies between steps (not inside a hook)
\*   Resume        selectFirstIntent: after a crash past Cleanup the run has
\*                 no recovery selection; a removed run resumes the takeover
\*   RecoverFlake  the dead-owner recovery refuses once though the publication
\*                 is there; only a run carrying the takeover mark
\*                 (store.takeoverMark, written once the owner answered its
\*                 cleanup, removed when the intent is committed) resumes
\*                 (MarkGate = FALSE: any)
\*   Rerun         the user follows a named refusal
\*   Load, Unload  HACK-2797: the host becomes loaded (`slow`) or idle again,
\*                 never forced. On a loaded host one process census takes
\*                 one to seven seconds. With CensusBudget the census, the
\*                 waits and the recovery's steps are bounded by the caller's
\*                 budget and by progress, so a loaded host only makes them
\*                 slower. CensusBudget = FALSE is the code before: a fixed
\*                 3 s census, so the wait's first census expired and was read
\*                 as a present frontend (the recovery ran against a live
\*                 owner), and a recovery's forty censuses outran its fixed
\*                 90 s budget (a refusal whose rerun refuses again).
EXTENDS Naturals, TLC
CONSTANTS Watch, Keep, Wait, AdmitRemoved, Hup, MaxPolls,
          Hooks, Takeover, SelfStopHooks, Replay, HostsFirst, AfterGate,
          MarkGate, CensusBudget
VARIABLES frontend, owner, graph, pub, records, pc, polls, why,
          before, after, hosts, beforeRuns, stoppedBy, crashed, marked,
          flaked, slow
vars == <<frontend, owner, graph, pub, records, pc, polls, why,
          before, after, hosts, beforeRuns, stoppedBy, crashed, marked,
          flaked, slow>>
downVars == <<pc, polls, why, crashed, marked, flaked>>
hookVars == <<before, after, hosts, beforeRuns>>

Frontends == {"present", "stopping", "gone"}
Owners == {"running", "stopping", "exited"}
Graphs == {"ready", "stopping", "removed"}
Steps == {"idle", "wait", "recover", "takeover", "done", "refused"}
Whys == {"none", "stopping", "vetoed", "unnamed"}
Stoppers == {"none", "frontend", "owner-self", "takeover", "recovery"}

TypeOK == /\ frontend \in Frontends /\ owner \in Owners /\ graph \in Graphs
          /\ pub \in BOOLEAN /\ records \in BOOLEAN
          /\ pc \in Steps /\ polls \in 0..MaxPolls /\ why \in Whys
          /\ before \in {"none", "ok", "failed"} /\ after \in {"none", "done"}
          /\ hosts \in {"running", "stopped"} /\ beforeRuns \in 0..2
          /\ stoppedBy \in Stoppers /\ crashed \in BOOLEAN
          /\ marked \in BOOLEAN /\ flaked \in BOOLEAN /\ slow \in BOOLEAN

Init == /\ frontend = "present" /\ owner = "running" /\ graph = "ready"
        /\ pub = TRUE /\ records = TRUE
        /\ pc = "idle" /\ polls = 0 /\ why = "none"
        /\ before = "none" /\ after = "none"
        /\ hosts = IF Hooks THEN "running" ELSE "stopped"
        /\ beforeRuns = 0 /\ stoppedBy = "none" /\ crashed = FALSE
        /\ marked = FALSE /\ flaked = FALSE /\ slow = FALSE

\* ---- the frontend and the owner -------------------------------------------
Kill == /\ frontend = "present" /\ frontend' = "gone"
        /\ UNCHANGED <<owner, graph, pub, records, stoppedBy>>
        /\ UNCHANGED downVars /\ UNCHANGED hookVars
\* A closed terminal: the frontend's own stop (it runs the hooks itself).
Hangup == /\ frontend = "present" /\ owner = "running" /\ graph = "ready"
          /\ IF Hup
             THEN /\ frontend' = "stopping" /\ owner' = "stopping"
                  /\ graph' = "stopping" /\ stoppedBy' = "frontend"
             ELSE /\ frontend' = "gone"
                  /\ UNCHANGED <<owner, graph, stoppedBy>>
          /\ UNCHANGED <<pub, records>> /\ UNCHANGED downVars
          /\ UNCHANGED hookVars
SelfStops == IF Hooks THEN SelfStopHooks ELSE Watch
BeginStop == /\ SelfStops /\ frontend = "gone" /\ owner = "running"
             /\ graph = "ready" /\ pc # "takeover"
             /\ owner' = "stopping" /\ graph' = "stopping"
             /\ stoppedBy' = "owner-self"
             /\ UNCHANGED <<frontend, pub, records>> /\ UNCHANGED downVars
             /\ UNCHANGED hookVars
FinishStop == /\ owner = "stopping" /\ graph = "stopping"
              /\ graph' = "removed"
              /\ UNCHANGED <<frontend, owner, pub, records, stoppedBy>>
              /\ UNCHANGED downVars /\ UNCHANGED hookVars
Exit == /\ owner = "stopping" /\ graph = "removed"
        /\ owner' = "exited"
        /\ pub' = (frontend = "gone" /\ Keep)
        /\ UNCHANGED <<frontend, graph, records, stoppedBy>>
        /\ UNCHANGED downVars /\ UNCHANGED hookVars
Die == /\ owner = "running" /\ owner' = "exited"
       /\ UNCHANGED <<frontend, graph, pub, records, stoppedBy>>
       /\ UNCHANGED downVars /\ UNCHANGED hookVars
\* The frontend's own stop ran before, host stop and after itself.
Retire == /\ frontend = "stopping" /\ owner = "exited" /\ ~pub
          /\ records' = FALSE /\ frontend' = "gone"
          /\ hosts' = "stopped"
          /\ UNCHANGED <<owner, graph, pub, before, after, beforeRuns, stoppedBy>>
          /\ UNCHANGED downVars

\* ---- `hack down` -----------------------------------------------------------
Refuse(w) == pc' = "refused" /\ why' = w /\ UNCHANGED <<crashed, marked, flaked>>

Down == /\ pc = "idle" /\ frontend = "gone" /\ records
        /\ pc' = "wait" /\ polls' = 0 /\ why' = "none" /\ UNCHANGED <<crashed, marked, flaked>>
        /\ UNCHANGED <<frontend, owner, graph, pub, records, stoppedBy>>
        /\ UNCHANGED hookVars
\* No-hook owners are waited for; a hook project's owner is taken over at once.
\* Before HACK-2797 a loaded host's expired first census read as a present
\* frontend, so the recovery ran at once.
WaitOwner ==
    /\ pc = "wait"
    /\ IF slow /\ ~CensusBudget /\ polls = 0 /\ owner # "exited"
       THEN pc' = "recover" /\ UNCHANGED <<polls, why, crashed, marked, flaked>>
       ELSE IF owner = "exited"
       THEN pc' = "recover" /\ UNCHANGED <<polls, why, crashed, marked, flaked>>
       ELSE IF Hooks
            THEN IF Takeover
                 THEN pc' = "takeover" /\ UNCHANGED <<polls, why, crashed, marked, flaked>>
                 ELSE Refuse("unnamed") /\ UNCHANGED polls
            ELSE IF Wait /\ polls < MaxPolls
                 THEN polls' = polls + 1 /\ UNCHANGED <<pc, why, crashed, marked, flaked>>
                 ELSE IF Takeover /\ owner = "running"
                      THEN pc' = "takeover" /\ UNCHANGED <<polls, why, crashed, marked, flaked>>
                      ELSE Refuse(IF Wait THEN "stopping" ELSE "unnamed")
                           /\ UNCHANGED polls
    /\ UNCHANGED <<frontend, owner, graph, pub, records, stoppedBy>>
    /\ UNCHANGED hookVars
\* The dead-owner recovery: it needs the owner's publication; it runs no hooks.
\* Without one, a removed run resumes the takeover that removed it.
Recover ==
    /\ pc = "recover"
    /\ IF slow /\ ~CensusBudget
       THEN /\ Refuse("unnamed")
            /\ UNCHANGED <<graph, pub, records, hosts, stoppedBy>>
       ELSE IF pub /\ (graph = "ready" \/ (graph = "removed" /\ AdmitRemoved))
       THEN /\ graph' = "removed" /\ pub' = FALSE /\ records' = FALSE
            /\ hosts' = "stopped" /\ pc' = "done" /\ marked' = FALSE
            /\ UNCHANGED <<why, crashed, flaked>>
            /\ stoppedBy' = IF graph = "ready" THEN "recovery" ELSE stoppedBy
       ELSE IF Takeover /\ ~pub /\ graph = "removed" /\ (marked \/ ~MarkGate)
            THEN /\ pc' = "takeover"
                 /\ UNCHANGED <<graph, pub, records, hosts, why, stoppedBy, crashed, marked, flaked>>
            ELSE /\ Refuse("unnamed")
                 /\ UNCHANGED <<graph, pub, records, hosts, stoppedBy>>
    /\ UNCHANGED <<frontend, owner, polls, before, after, beforeRuns>>

\* The dead-owner recovery refuses once though the owner's publication is
\* there (a census, binary or selection read that does not settle). Only a
\* takeover this command marked may resume from the removed receipt; any
\* other run keeps that refusal and the rerun recovers it (MarkGate = FALSE
\* is the resume that ignored the mark).
RecoverFlake == /\ pc = "recover" /\ pub /\ ~flaked
                /\ flaked' = TRUE
                /\ IF Takeover /\ graph = "removed" /\ (marked \/ ~MarkGate)
                   THEN pc' = "takeover" /\ UNCHANGED why
                   ELSE pc' = "refused" /\ why' = "stopping"
                /\ UNCHANGED <<frontend, owner, graph, pub, records, polls, before, after, hosts, beforeRuns, stoppedBy, crashed, marked>>
\* down.before: ok or failed (a veto: nothing stops, the project runs on).
BeforeOk == /\ pc = "takeover" /\ Hooks /\ graph = "ready"
            /\ (before = "none" \/ (Replay /\ before = "failed"))
            /\ before' = "ok" /\ beforeRuns' = beforeRuns + 1
            /\ UNCHANGED <<frontend, owner, graph, pub, records, after, hosts, stoppedBy>>
            /\ UNCHANGED downVars
BeforeFail == /\ pc = "takeover" /\ Hooks /\ graph = "ready"
              /\ before = "none" /\ beforeRuns < 2
              /\ before' = "failed" /\ beforeRuns' = beforeRuns + 1
              /\ Refuse("vetoed") /\ UNCHANGED polls
              /\ UNCHANGED <<frontend, owner, graph, pub, records, after, hosts, stoppedBy>>
\* The owner's own authenticated cleanup: answered only by the live owner,
\* which then retires its publication and exits. After a veto it is the
\* forced stop the refusal names (no hooks run).
Cleanup == /\ pc = "takeover" /\ owner = "running" /\ graph = "ready"
           /\ (~Hooks \/ before \in {"ok", "failed"})
           /\ ~(Replay /\ before = "failed")
           /\ owner' = "exited" /\ graph' = "removed" /\ pub' = FALSE
           /\ stoppedBy' = "takeover" /\ marked' = TRUE
           /\ UNCHANGED <<frontend, records, pc, polls, why, crashed, flaked>>
           /\ UNCHANGED hookVars
\* The owner died before it answered: the cleanup request fails and the
\* refusal says to rerun, which finds a dead owner for the recovery.
CleanupUnanswered == /\ pc = "takeover" /\ owner = "exited" /\ graph = "ready"
                     /\ Refuse("stopping") /\ UNCHANGED polls
                     /\ UNCHANGED <<frontend, owner, graph, pub, records, stoppedBy>>
                     /\ UNCHANGED hookVars
StopHosts == /\ pc = "takeover" /\ Hooks /\ graph = "removed"
             /\ owner = "exited" /\ hosts = "running"
             /\ hosts' = "stopped"
             /\ UNCHANGED <<frontend, owner, graph, pub, records, before, after, beforeRuns, stoppedBy>>
             /\ UNCHANGED downVars
After == /\ pc = "takeover" /\ Hooks /\ graph = "removed"
         /\ (hosts = "stopped" \/ ~HostsFirst)
         /\ (before = "ok" \/ ~AfterGate) /\ after = "none"
         /\ after' = "done"
         /\ UNCHANGED <<frontend, owner, graph, pub, records, before, hosts, beforeRuns, stoppedBy>>
         /\ UNCHANGED downVars
RetireRecords ==
    /\ pc = "takeover" /\ graph = "removed" /\ owner = "exited"
    /\ (~Hooks \/ hosts = "stopped" \/ ~HostsFirst)
    /\ (~Hooks \/ before # "ok" \/ after = "done")
    /\ records' = FALSE /\ pc' = "done" /\ marked' = FALSE
    /\ UNCHANGED <<frontend, owner, graph, pub, polls, why, before, after, hosts, beforeRuns, stoppedBy, crashed, flaked>>
DownCrash == /\ pc = "takeover" /\ ~crashed
             /\ pc' = "idle" /\ crashed' = TRUE
             /\ UNCHANGED <<polls, why, marked, flaked>>
             /\ UNCHANGED <<frontend, owner, graph, pub, records, stoppedBy>>
             /\ UNCHANGED hookVars
Rerun == /\ pc = "refused" /\ why \in {"stopping", "vetoed"}
         /\ pc' = "wait" /\ polls' = 0 /\ why' = "none" /\ UNCHANGED <<crashed, marked, flaked>>
         /\ UNCHANGED <<frontend, owner, graph, pub, records, stoppedBy>>
         /\ UNCHANGED hookVars

\* HACK-2797: host load comes and goes, never forced.
Load == /\ ~slow /\ slow' = TRUE
        /\ UNCHANGED <<frontend, owner, graph, pub, records, pc, polls, why,
                       before, after, hosts, beforeRuns, stoppedBy, crashed,
                       marked, flaked>>
Unload == /\ slow /\ slow' = FALSE
          /\ UNCHANGED <<frontend, owner, graph, pub, records, pc, polls, why,
                         before, after, hosts, beforeRuns, stoppedBy, crashed,
                         marked, flaked>>

OwnerNext == Kill \/ Hangup \/ BeginStop \/ FinishStop \/ Exit \/ Die \/ Retire
TakeoverNext == BeforeOk \/ BeforeFail \/ Cleanup \/ CleanupUnanswered
                \/ StopHosts \/ After
                \/ RetireRecords \/ DownCrash
DownNext == Down \/ WaitOwner \/ Recover \/ RecoverFlake \/ TakeoverNext \/ Rerun
\* Every other step leaves the host's load as it was; fairness is for those
\* steps, never for a change of load.
Next == ((OwnerNext \/ DownNext) /\ UNCHANGED slow) \/ Load \/ Unload
Spec == Init /\ [][Next]_vars
\* The owner finishes a stop it can take, the frontend its own retirement,
\* and the user runs `hack down` and follows its named reruns. Kill, Hangup,
\* Die, a failing down.before and a crashing `hack down` (at most once) are
\* never forced.
FairSpec == /\ Spec
            /\ WF_vars(BeginStop /\ UNCHANGED slow)
            /\ WF_vars(FinishStop /\ UNCHANGED slow)
            /\ WF_vars(Exit /\ UNCHANGED slow)
            /\ WF_vars(Retire /\ UNCHANGED slow)
            /\ WF_vars(Down /\ UNCHANGED slow)
            /\ WF_vars(WaitOwner /\ UNCHANGED slow)
            /\ WF_vars(Recover /\ UNCHANGED slow)
            /\ WF_vars(BeforeOk /\ UNCHANGED slow)
            /\ WF_vars(Cleanup /\ UNCHANGED slow)
            /\ WF_vars(CleanupUnanswered /\ UNCHANGED slow)
            /\ WF_vars(StopHosts /\ UNCHANGED slow)
            /\ WF_vars(After /\ UNCHANGED slow)
            /\ WF_vars(RetireRecords /\ UNCHANGED slow)
            /\ WF_vars(Rerun /\ UNCHANGED slow)

\* Success means the run is removed with its data and nothing is left behind.
DoneIsStopped == pc = "done" =>
    /\ graph = "removed" /\ owner = "exited" /\ ~pub /\ ~records
    /\ hosts = "stopped"
\* Every refusal names a step that works: wait for the owner and rerun, or
\* rerun after a vetoing down.before, which then stops without hooks.
NoDeadEnd == pc = "refused" => why \in {"stopping", "vetoed"}
\* A running or stopping owner is never recovered as dead.
NoLiveRecovery == pc = "recover" => owner = "exited"
\* With hooks the stop is gated: no owner stops by itself, and a takeover's
\* stop follows down.before (a success, or the failure the rerun forces past).
BeforeGatesStop ==
    /\ (Hooks => stoppedBy # "owner-self")
    /\ (Hooks /\ stoppedBy = "takeover" => before \in {"ok", "failed"})
\* down.before runs at most once, whatever reruns or crashes happen.
HooksAtMostOnce == beforeRuns <= 1
\* down.after only after removal, host processes stopped and before succeeded.
AfterOnlyAfterRemoved == after = "done" =>
    /\ graph = "removed" /\ hosts = "stopped" /\ before = "ok"
\* The frontend's records are retired only once its host processes stopped.
HostsBeforeRetire == ~records => hosts = "stopped"
\* Once the frontend stops or is lost, the project is eventually stopped and
\* its records retired: by the frontend itself after SIGHUP, or by `hack down`.
Stopped == graph = "removed" /\ ~records /\ ~pub
Recovers == (frontend # "present") ~> Stopped
=============================================================================
