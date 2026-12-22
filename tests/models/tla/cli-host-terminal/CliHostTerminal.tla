-------------------------- MODULE CliHostTerminal --------------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLES phase, ready, fresh, key, child, owner, mode, pending, cause, target,
          detached, direct, ack, eof, ended, result
vars == <<phase, ready, fresh, key, child, owner, mode, pending, cause, target,
          detached, direct, ack, eof, ended, result>>

\* One wrapper, an independent group leader, the user's program and an
\* unrelated shell job. The leader never receives the program's payload.
Init ==
    /\ phase = "start" /\ key = FALSE /\ ready \in BOOLEAN /\ fresh \in BOOLEAN
    /\ child = "none" /\ owner = "shell" /\ mode = "shell"
    /\ pending = FALSE /\ cause = "none" /\ target = "none"
    /\ detached = FALSE /\ direct = FALSE /\ ack = FALSE
    /\ eof = FALSE /\ ended = FALSE /\ result = "unset"

Launch ==
    /\ phase = "start"
    /\ IF (ready \/ Fault = "unready") /\ (fresh \/ Fault = "stale")
       THEN /\ phase' = "active" /\ owner' = "job"
            /\ child' = "live" /\ mode' = "program"
       ELSE /\ phase' = "refused" /\ UNCHANGED <<child, owner, mode>>
    /\ UNCHANGED <<ready, fresh, key, pending, cause, target, detached, direct,
                    ack, eof, ended, result>>
Detach ==
    /\ phase = "active" /\ child = "live" /\ ~detached /\ detached' = TRUE
    /\ UNCHANGED <<phase, ready, fresh, key, child, owner, mode, pending, cause,
                    target, direct, ack, eof, ended, result>>
TakeOver ==
    /\ phase \in {"active","suspended","closing"} /\ owner # "other"
    /\ owner' = "other" /\ mode' = "other"
    /\ UNCHANGED <<phase, ready, fresh, key, child, pending, cause, target,
                    detached, direct, ack, eof, ended, result>>

\* A stopped child can be reported to waitid even with WEXITED on Darwin.
Stop ==
    /\ phase = "active" /\ child = "live" /\ owner = "job" /\ ~detached
    /\ phase' = "stopping" /\ child' = "stopped"
    /\ UNCHANGED <<ready, fresh, key, owner, mode, pending, cause, target,
                    detached, direct, ack, eof, ended, result>>
Suspend ==
    /\ phase = "stopping" /\ phase' = "suspended" /\ owner' = "shell"
    /\ mode' = IF Fault = "suspend" THEN mode ELSE "shell"
    /\ UNCHANGED <<ready, fresh, key, child, pending, cause, target, detached,
                    direct, ack, eof, ended, result>>
Resume ==
    /\ phase = "suspended" /\ phase' = "active" /\ child' = "live"
    /\ IF owner = "shell"
       THEN /\ owner' = "job"
            /\ mode' = IF Fault = "resume" THEN mode ELSE "program"
       ELSE UNCHANGED <<owner, mode>>
    /\ UNCHANGED <<ready, fresh, key, pending, cause, target, detached, direct,
                    ack, eof, ended, result>>

\* The wrapper may be stopped independently of its foreground program.
Pause ==
    /\ phase = "active" /\ owner = "job" /\ phase' = "paused"
    /\ UNCHANGED <<ready, fresh, key, child, owner, mode, pending, cause, target,
                    detached, direct, ack, eof, ended, result>>
Keyboard ==
    /\ phase \in {"active","paused","closing"} /\ owner = "job"
    /\ ~pending /\ ~ack /\ pending' = TRUE /\ key' = TRUE
    /\ UNCHANGED <<phase, ready, fresh, child, owner, mode, cause, target,
                    detached, direct, ack, eof, ended, result>>
Wake ==
    /\ phase = "paused" /\ phase' = "active"
    /\ pending' = (pending /\ Fault # "drop-key")
    /\ UNCHANGED <<ready, fresh, key, child, owner, mode, cause, target, detached,
                    direct, ack, eof, ended, result>>
Exit ==
    /\ phase \in {"active","paused"} /\ child = "live" /\ child' = "exited"
    /\ UNCHANGED <<phase, ready, fresh, key, owner, mode, pending, cause, target,
                    detached, direct, ack, eof, ended, result>>
Done ==
    /\ (phase = "active" /\ child = "exited")
        \/ (phase = "stopping" /\ Fault = "stopped")
    /\ phase' = "closing"
    /\ UNCHANGED <<ready, fresh, key, child, owner, mode, pending, cause, target,
                    detached, direct, ack, eof, ended, result>>
Ack ==
    /\ phase = "closing" /\ ~ack /\ ~pending /\ ack' = TRUE
    /\ UNCHANGED <<phase, ready, fresh, key, child, owner, mode, pending, cause,
                    target, detached, direct, eof, ended, result>>
Drain ==
    /\ phase = "closing" /\ ~eof /\ (ack \/ Fault = "no-ack") /\ eof' = TRUE
    /\ UNCHANGED <<phase, ready, fresh, key, child, owner, mode, pending, cause,
                    target, detached, direct, ack, ended, result>>
LeaderExit ==
    /\ phase = "closing" /\ ~ended /\ (ack \/ Fault = "no-ack") /\ ended' = TRUE
    /\ UNCHANGED <<phase, ready, fresh, key, child, owner, mode, pending, cause,
                    target, detached, direct, ack, eof, result>>

\* Loss of the wrapper is observed by the relay before acknowledgment.
\* Loss of the relay is observed by the wrapper. A timeout is available
\* only while waiting for the command, before Done disarms it.
Cancel ==
    /\ \/ /\ phase \in {"active","closing"}
          /\ cause' \in IF pending THEN {"interrupt"} ELSE {"signal","leader"}
       \/ /\ phase = "active" /\ child = "live" /\ ~pending /\ cause' = "timeout"
       \/ /\ phase \in {"active","paused","stopping","suspended","closing"}
          /\ ~ack /\ cause' = "wrapper"
    /\ phase' = "cancel"
    /\ UNCHANGED <<ready, fresh, key, child, owner, mode, pending, target,
                    detached, direct, ack, eof, ended, result>>
Sweep ==
    /\ phase = "cancel"
    /\ target' = CASE Fault = "caller" -> "caller"
                    [] cause = "wrapper" /\ Fault = "abandon" -> "none"
                    [] OTHER -> "group"
    /\ direct' = (cause # "wrapper" /\ detached /\ child = "live" /\ Fault # "no-direct")
    /\ phase' = "swept"
    /\ UNCHANGED <<ready, fresh, key, child, owner, mode, pending, cause,
                    detached, ack, eof, ended, result>>
Release ==
    /\ \/ phase = "swept"
       \/ /\ phase = "closing" /\ (eof \/ Fault = "no-eof")
          /\ (ended \/ Fault = "no-exit")
    /\ phase' = "released"
    /\ IF owner = "other"
       THEN /\ owner' = IF Fault = "seize" THEN "shell" ELSE "other"
            /\ UNCHANGED mode
       ELSE /\ owner' = "shell"
            /\ mode' = IF phase = "closing" \/ Fault = "no-restore" THEN mode ELSE "shell"
    /\ UNCHANGED <<ready, fresh, key, child, pending, cause, target, detached,
                    direct, ack, eof, ended, result>>
Collect ==
    /\ phase = "released" /\ phase' = "finished"
    /\ result' = CASE Fault = "replay" -> "compat"
                    [] cause = "leader" /\ Fault = "lost" -> "program"
                    [] cause = "none" -> "program"
                    [] OTHER -> cause
    /\ target' = IF Fault = "late" THEN "reused" ELSE target
    /\ UNCHANGED <<ready, fresh, key, child, owner, mode, pending, cause,
                    detached, direct, ack, eof, ended>>
Next == Launch \/ Detach \/ TakeOver \/ Stop \/ Suspend \/ Resume \/ Pause
        \/ Keyboard \/ Wake \/ Exit \/ Done \/ Ack \/ Drain \/ LeaderExit
        \/ Cancel \/ Sweep \/ Release \/ Collect
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ phase \in {"start","refused","active","paused","stopping","suspended",
                  "closing","cancel","swept","released","finished"}
    /\ {ready,fresh,key,pending,detached,direct,ack,eof,ended} \subseteq BOOLEAN
    /\ child \in {"none","live","exited","stopped"}
    /\ owner \in {"shell","job","other"} /\ mode \in {"shell","program","other"}
    /\ target \in {"none","group","caller","reused"}
    /\ cause \in {"none","interrupt","timeout","signal","leader","wrapper"}
    /\ result \in {"unset","program","compat","interrupt","timeout","signal","leader","wrapper"}
Admitted == child # "none" => (ready /\ fresh)
NotStopped == phase = "closing" => child = "exited"
Restored ==
    /\ (mode = "other" <=> owner = "other")
    /\ (phase = "suspended" /\ owner = "shell" => mode = "shell")
    /\ (phase = "active" /\ owner = "job" => mode = "program")
    /\ (phase = "released" /\ owner # "other" =>
        owner = "shell" /\ mode = (IF cause = "none" THEN "program" ELSE "shell"))
Delivered == key => result # "program"
Scoped == target \in {"none","group"}
Cleaned ==
    /\ (phase = "swept" => target = "group")
    /\ (phase = "swept" /\ cause # "wrapper" /\ detached /\ child = "live" => direct)
Confirmed == result = "program" => (cause = "none" /\ ~pending /\ ack /\ eof /\ ended)
Once == result # "compat"
=============================================================================
