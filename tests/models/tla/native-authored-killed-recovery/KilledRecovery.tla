------------------------- MODULE KilledRecovery -------------------------
\* HACK-2823: a native-authored project whose foreground `hack up` was lost.
\* The user's `hack down` recovers it, and that `hack down` is killed part way
\* (a closed terminal, SIGALRM, `kill`): the recovery intent stays. The user
\* then runs `hack down` again, `hack down --recover`, or stops the pool with
\* `runtime down` (plain, or `--force`).
\*
\* Source mapping:
\*   Begin        native-authored-project-recovery.ts recoverUsing: the intent
\*                is written before any runtime step
\*   Kill         the `hack down` process dies; the intent remains
\*   Finish       the recovery's runtime steps and retirement; they need a
\*                running pool
\*   PoolDown     plain `runtime down`. GuardPending: it refuses while a run has
\*                an unfinished recovery (pool_users::pending_recovery_runs);
\*                FALSE is the code before, which stopped the pool anyway
\*   PoolForce    `runtime down --force`: stops the pool, names the recovery
\*   Down         plain `hack down` over a pending intent refuses once; it names
\*                `down --recover` (NameRecover) or, before, "run hack down
\*                again", which refused the same way
\*   DownRecover  `hack down --recover` resumes the intent. On a stopped pool it
\*                starts the pool first when StartForPending
\*                (nativeAuthoredStoppedPoolRun with recoveryPending); before,
\*                a run whose receipt already read `removed` got no pool start
\*                and the recovery refused, naming nothing that worked
\*   Crash        the VM dies or the host reboots; the pool stops and its boot
\*                ends, never forced. A plain `runtime down` refuses only for a
\*                recovery of the boot that runs (`pending_recovery_runs`), so
\*                after a crash nothing guards and nothing needs to
\*   kind         "plain", or "data" for a run that no cleanup from an ended boot
\*                admits (persistent data, a live source, a custom network or a
\*                managed environment): on a stopped pool `down --recover` gives
\*                that run the named refusal and starts no pool
\*   Follow       the user runs the command the refusal names
EXTENDS TLC
CONSTANTS GuardPending, StartForPending, NameRecover, ReadPending, Recheck
VARIABLES pool, intent, cli, why, killed, stoppedBy, kind, ps, sample
vars == <<pool, intent, cli, why, killed, stoppedBy, kind>>

state == <<vars, ps, sample>>

Init == /\ sample = "none" /\ ps = "none" /\ pool = "running" /\ intent = "none" /\ cli = "idle" /\ why = "none"
        /\ killed = FALSE /\ stoppedBy = "none" /\ kind \in {"plain", "data"}

\* The lost-foreground recovery begins on the running pool it was started in.
Begin == /\ cli = "idle" /\ intent = "none" /\ pool = "running"
         /\ intent' = "pending" /\ cli' = "recovering"
         /\ UNCHANGED <<pool, why, killed, stoppedBy>>
\* One kill: the user does not kill every recovery it starts.
Kill == /\ cli = "recovering" /\ ~killed /\ cli' = "idle" /\ killed' = TRUE
        /\ UNCHANGED <<pool, intent, why, stoppedBy>>
Finish == /\ cli = "recovering" /\ pool = "running"
          /\ intent' = "done" /\ cli' = "done" /\ UNCHANGED <<pool, why, killed, stoppedBy>>
PoolDown == /\ cli = "idle" /\ pool = "running"
            /\ IF GuardPending /\ intent = "pending"
               THEN UNCHANGED vars
               ELSE /\ pool' = "stopped" /\ stoppedBy' = "plain"
                    /\ UNCHANGED <<intent, cli, why, killed>>
PoolForce == /\ cli = "idle" /\ pool = "running" /\ intent = "pending"
             /\ pool' = "stopped" /\ stoppedBy' = "force"
             /\ UNCHANGED <<intent, cli, why, killed>>
Down == /\ cli = "idle" /\ intent = "pending"
        /\ cli' = "refused" /\ why' = IF NameRecover THEN "recover" ELSE "again"
        /\ UNCHANGED <<pool, intent, killed, stoppedBy>>
DownRecover ==
    /\ cli \in {"idle", "refused"} /\ intent = "pending"
    /\ UNCHANGED <<killed, stoppedBy>>
    /\ IF pool = "running"
       THEN cli' = "recovering" /\ why' = "none" /\ UNCHANGED <<pool, intent>>
       ELSE IF kind = "data"
            THEN /\ cli' = "refused" /\ why' = "unsupported" /\ UNCHANGED <<pool, intent>>
       ELSE IF StartForPending
            THEN /\ pool' = "running" /\ cli' = "recovering" /\ why' = "none"
                 /\ UNCHANGED intent
            ELSE /\ cli' = "refused" /\ why' = "unnamed" /\ UNCHANGED <<pool, intent>>
\* The user follows the named step: `down --recover`, or before, `down` again,
\* which refused the same way.
Follow == /\ cli = "refused"
          /\ \/ why = "recover" /\ DownRecover
             \/ why = "again" /\ UNCHANGED vars

Crash == /\ pool = "running" /\ stoppedBy = "none"
         /\ pool' = "stopped" /\ stoppedBy' = "crash"
         /\ cli' = IF cli = "recovering" THEN "idle" ELSE cli
         /\ UNCHANGED <<intent, why, killed>>

\* Hold a selected pending intent through the stopped-pool read. Replacing
\* its inode or changing the recovery invalidates the sample before return.
PsRead == /\ pool = "stopped" /\ intent = "pending" /\ sample = "none"
          /\ sample' = "held" /\ ps' = "none" /\ UNCHANGED vars
ReplaceFile == /\ sample = "held" /\ sample' = "changed" /\ UNCHANGED <<vars, ps>>
PsReply == /\ sample # "none" /\ sample' = "none"
           /\ ps' = IF sample = "changed"
                     THEN IF Recheck THEN "changed-refused" ELSE "stale-accepted"
                     ELSE IF ReadPending THEN "stopped-pending" ELSE "refused"
           /\ UNCHANGED vars

Next == \/ /\ (Begin \/ Kill \/ Finish \/ PoolDown \/ PoolForce \/ Down \/ DownRecover
                \/ Follow \/ Crash)
           /\ UNCHANGED kind /\ ps' = "none"
           /\ sample' = IF sample = "held" /\ intent' # intent
                         THEN "changed" ELSE sample
        \/ PsRead \/ ReplaceFile \/ PsReply
Spec == Init /\ [][Next]_state
\* Kill, PoolDown, PoolForce, DownRecover and Crash are never forced. The user runs
\* `hack down` again after a kill, follows its refusal, and a recovery that runs
\* goes to its end.
FairSpec == /\ Spec /\ WF_vars(Begin /\ UNCHANGED kind)
            /\ WF_vars(Finish /\ UNCHANGED kind) /\ WF_vars(Down /\ UNCHANGED kind)
            /\ WF_vars(Follow /\ UNCHANGED kind)

PsReadsPending == /\ ps # "refused"
                  /\ (ps = "stopped-pending" => intent = "pending")
NoStalePs == ps # "stale-accepted"
TypeOK == /\ sample \in {"none", "held", "changed"}
          /\ ps \in {"none", "stopped-pending", "refused", "changed-refused", "stale-accepted"}
          /\ pool \in {"running", "stopped"}
          /\ intent \in {"none", "pending", "done"}
          /\ cli \in {"idle", "recovering", "refused", "done"}
          /\ why \in {"none", "recover", "again", "unnamed", "unsupported"}
          /\ killed \in BOOLEAN
          /\ stoppedBy \in {"none", "plain", "force", "crash"}
          /\ kind \in {"plain", "data"}
\* Every refusal names a command that works: `down --recover` resumes the
\* intent whatever the pool's state. The one exception is the named refusal of a
\* run that no cleanup from an ended boot admits, which says why and keeps the
\* data; "unnamed" and "again" are refusals that named nothing that worked.
NoDeadEnd == cli = "refused" =>
    \/ why = "recover" /\ (pool = "stopped" /\ kind = "plain" => StartForPending)
    \/ why = "unsupported" /\ kind = "data" /\ pool = "stopped"
\* A plain `runtime down` never stops the pool under an unfinished recovery;
\* only `--force` or a crash does, and `--force` says so.
NoPlainStopUnderRecovery ==
    (pool = "stopped" /\ intent = "pending") => stoppedBy \in {"force", "crash"}
\* A recovery whose run an ended boot's cleanup admits always finishes.
Recovers == (intent = "pending" /\ kind = "plain") ~> (intent = "done")
=============================================================================
