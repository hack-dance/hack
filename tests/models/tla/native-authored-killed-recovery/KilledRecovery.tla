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
\*   Follow       the user runs the command the refusal names
EXTENDS TLC
CONSTANTS GuardPending, StartForPending, NameRecover
VARIABLES pool, intent, cli, why, killed, stoppedBy
vars == <<pool, intent, cli, why, killed, stoppedBy>>

Init == /\ pool = "running" /\ intent = "none" /\ cli = "idle" /\ why = "none"
        /\ killed = FALSE /\ stoppedBy = "none"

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
       ELSE IF StartForPending
            THEN /\ pool' = "running" /\ cli' = "recovering" /\ why' = "none"
                 /\ UNCHANGED intent
            ELSE /\ cli' = "refused" /\ why' = "unnamed" /\ UNCHANGED <<pool, intent>>
\* The user follows the named step: `down --recover`, or before, `down` again,
\* which refused the same way.
Follow == /\ cli = "refused"
          /\ \/ why = "recover" /\ DownRecover
             \/ why = "again" /\ UNCHANGED vars

Next == Begin \/ Kill \/ Finish \/ PoolDown \/ PoolForce \/ Down \/ DownRecover
        \/ Follow
Spec == Init /\ [][Next]_vars
\* Kill, PoolDown, PoolForce and DownRecover are never forced. The user runs
\* `hack down` again after a kill, follows its refusal, and a recovery that runs
\* goes to its end.
FairSpec == /\ Spec /\ WF_vars(Begin) /\ WF_vars(Finish) /\ WF_vars(Down)
            /\ WF_vars(Follow)

TypeOK == /\ pool \in {"running", "stopped"}
          /\ intent \in {"none", "pending", "done"}
          /\ cli \in {"idle", "recovering", "refused", "done"}
          /\ why \in {"none", "recover", "again", "unnamed"}
          /\ killed \in BOOLEAN
          /\ stoppedBy \in {"none", "plain", "force"}
\* Every refusal names a command that works: `down --recover` resumes the
\* intent whatever the pool's state. Its own refusal names nothing (unnamed).
NoDeadEnd == cli = "refused" =>
    /\ why = "recover"
    /\ (pool = "stopped" => StartForPending)
\* A plain `runtime down` never stops the pool under an unfinished recovery;
\* only `--force` does, and it says so.
NoPlainStopUnderRecovery ==
    (pool = "stopped" /\ intent = "pending") => stoppedBy = "force"
Recovers == (intent = "pending") ~> (intent = "done")
=============================================================================
