--------------------- MODULE CliAuthoredRoutes ---------------------
EXTENDS Naturals
CONSTANT Fault
\* One writer, the old generation and its replacement, and a separately
\* rendered, unadvertised run. A failure after dispatch cannot be retried.
VARIABLES op, phase, event, claims, intent, armed, calls, projection,
          targets, absent, stopSource, replay
vars == <<op,phase,event,claims,intent,armed,calls,projection,
          targets,absent,stopSource,replay>>
Before == IF op = "up" THEN {} ELSE {"old"}
Keep == IF op = "run" THEN Before ELSE {"new"}
Held == Before \cup Keep
Bound == op # "run" \/ projection = "private"
Valid == event \notin {"lost","replaced","corrupt","cancel"}
Init ==
    /\ op \in {"up","restart","run"}
    /\ phase = "check" /\ event = "ok"
    /\ claims = Before /\ intent = "none" /\ armed = FALSE /\ calls = 0
    /\ projection = "none" /\ targets = FALSE /\ absent = FALSE
    /\ stopSource = "none" /\ replay = FALSE

Select ==
    /\ phase = "check" /\ event' \in {"ok","foreign","stale"}
    /\ phase' = IF event' = "ok" \/ Fault = "foreign" THEN "held" ELSE "refused"
    /\ claims' = IF phase' = "held" THEN Held ELSE Before
    /\ UNCHANGED <<op,intent,armed,calls,projection,targets,absent,stopSource,replay>>
Publish ==
    /\ phase = "held" /\ event' \in {"ok","drift"}
    /\ phase' = IF event' = "drift" THEN "refused" ELSE "pending"
    /\ intent' = IF phase' = "pending" THEN op ELSE "none"
    /\ projection' = IF op = "run" /\ phase' = "pending"
                     THEN IF Fault = "labels" THEN "advertised" ELSE "private"
                     ELSE "none"
    /\ claims' = IF phase' = "refused"
                   THEN IF Fault = "rollback" THEN {} ELSE Before
                   ELSE claims
    /\ UNCHANGED <<op,armed,calls,targets,absent,stopSource,replay>>
Arm ==
    /\ phase = "pending" /\ phase' = "armed"
    /\ armed' = (Fault # "unarmed")
    /\ UNCHANGED <<op,event,claims,intent,calls,projection,targets,absent,stopSource,replay>>
Dispatch ==
    /\ phase = "armed" /\ phase' = "sent" /\ calls' = calls + 1
    /\ UNCHANGED <<op,event,claims,intent,projection,armed,targets,absent,stopSource,replay>>
Inspect ==
    /\ phase = "sent" /\ phase' = "observed"
    /\ event' \in {"ok","lost","cancel","replaced"} \cup
                    (IF op = "run" THEN {"corrupt"} ELSE {})
    /\ targets' = (event' = "ok")
    /\ projection' = IF event' = "corrupt" THEN "broken" ELSE projection
    /\ UNCHANGED <<op,claims,intent,calls,armed,absent,stopSource,replay>>
Finish ==
    /\ phase = "observed"
    /\ phase' = IF (targets /\ Bound /\ Valid) \/ Fault = "trust-exit"
                   THEN "ready" ELSE "uncertain"
    /\ claims' = IF phase' = "ready" THEN Keep
                  ELSE IF Fault = "forget" THEN {} ELSE claims
    /\ intent' = IF phase' = "ready" THEN "none" ELSE intent
    /\ replay' = (phase' = "uncertain" /\ Fault = "replay")
    /\ calls' = IF replay' THEN calls + 1 ELSE calls
    /\ UNCHANGED <<op,event,armed,projection,targets,absent,stopSource>>
Stop ==
    /\ phase \in {"ready","uncertain"} /\ phase' = "stopping"
    /\ stopSource' = IF Fault = "oneoff" /\ op = "run"
                     THEN projection ELSE "generation"
    /\ intent' = "down"
    /\ UNCHANGED <<op,event,claims,armed,calls,projection,targets,absent,replay>>
Prove ==
    /\ phase = "stopping" /\ phase' = "proof"
    /\ event' \in {"ok","container","proxy","rebound"}
    /\ absent' = (event' = "ok")
    /\ UNCHANGED <<op,claims,intent,armed,calls,projection,targets,stopSource,replay>>
Release ==
    /\ phase = "proof"
    /\ phase' = IF absent \/ Fault = "release" THEN "stopped" ELSE "retained"
    /\ claims' = IF phase' = "stopped" \/ Fault = "drop-early" THEN {} ELSE claims
    /\ intent' = IF phase' = "stopped" THEN "none" ELSE "down"
    /\ UNCHANGED <<op,event,armed,calls,projection,targets,absent,stopSource,replay>>
Recover ==
    /\ phase = "retained" /\ phase' = "stopping" /\ intent' = "down"
    /\ replay' = (Fault = "recover-run")
    /\ calls' = IF replay' THEN calls + 1 ELSE calls
    /\ UNCHANGED <<op,event,claims,armed,projection,targets,absent,stopSource>>
Next == Select \/ Publish \/ Arm \/ Dispatch \/ Inspect \/ Finish \/ Stop \/ Prove \/ Release \/ Recover
Spec == Init /\ [][Next]_vars

Authority == phase = "held" => event = "ok"
Rollback == phase = "refused" => claims = Before /\ calls = 0
Private == phase \in {"pending","armed","sent"} => Bound
Fence == phase = "sent" => armed /\ intent = op /\ claims = Held
Ready == phase = "ready" => targets /\ Valid /\ Bound /\ claims = Keep /\ intent = "none"
Pending == phase = "uncertain" => claims = Held /\ intent = op
Once == calls <= 1 /\ ~replay
Original == phase = "stopping" => stopSource = "generation"
Retire == phase = "stopped" => absent /\ claims = {} /\ intent = "none"
Preserve == phase = "retained" => ~absent /\ Keep \subseteq claims /\ intent = "down"
=============================================================================
