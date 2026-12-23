------------------------ MODULE CliComposeCompanion ------------------------
EXTENDS Naturals
CONSTANT Fault
\* One fixed Compose label and one service selection. "mixed" requests a
\* persistent service and a declared container. "journal" has no log yet.
VARIABLES request, source, follow, phase, docker, cursor, generation, pending, result
args == <<request, source, follow>>
vars == <<args, phase, docker, cursor, generation, pending, result>>
Requests == {"all", "container", "persistent", "unknown", "mixed"}
Sources == {"absent", "journal", "file", "unsafe", "changed"}
Available == source \in {"journal", "file"} \/ follow
WantsDocker == request \in {"container", "all", "mixed"} \/ ~Available
Live == follow /\ docker # "exited"

Init ==
    /\ request \in Requests /\ source \in Sources /\ follow \in BOOLEAN
    /\ request \in {"persistent", "mixed"} => source \in {"journal", "file"}
    /\ phase = "select" /\ docker = "off" /\ cursor = "off"
    /\ generation = "none" /\ pending = "none" /\ result = "none"

Select ==
    /\ phase = "select"
    /\ IF (source = "unsafe" /\ Fault # "unsafe") \/
          (source = "changed" /\ Fault # "changed")
       THEN /\ phase' = "done" /\ result' = "transfer"
            /\ UNCHANGED <<docker, cursor, generation>>
       ELSE /\ phase' = "read" /\ result' = "none"
            /\ docker' = IF (WantsDocker /\ ~(Fault = "omit" /\ request = "mixed"))
                           \/ (Fault = "persistent" /\ request = "persistent")
                           \/ (Fault = "unknown" /\ request = "unknown" /\ follow)
                        THEN "running" ELSE "off"
            /\ cursor' = IF source = "file" THEN "open"
                        ELSE IF Available /\ ~(Fault = "late" /\ source = "absent")
                             THEN "waiting" ELSE "off"
            /\ generation' = IF source = "file" THEN "first" ELSE "none"
    /\ UNCHANGED <<args, pending>>

Partial ==
    /\ phase = "read" /\ cursor = "open" /\ pending = "none"
    /\ pending' = generation
    /\ UNCHANGED <<args, phase, docker, cursor, generation, result>>

\* A late creation, replacement or observed truncation opens one generation.
Rotate ==
    /\ phase = "read" /\ Live /\ cursor \in {"open", "waiting"}
    /\ generation # "next"
    /\ generation' = "next" /\ cursor' = "open"
    /\ pending' = IF Fault = "splice" THEN pending ELSE "none"
    /\ UNCHANGED <<args, phase, docker, result>>

\* The file or a parent has become unsafe. This is a terminal read error.
Refuse ==
    /\ phase = "read" /\ Live /\ cursor \in {"open", "waiting"}
    /\ phase' = "done" /\ generation' = "unsafe"
    /\ result' = IF Fault = "replay" THEN "transfer" ELSE "refused"
    /\ UNCHANGED <<args, docker, cursor, pending>>

\* CliComposeLogs checks the two EOFs and exit that enable this observation.
DockerDone ==
    /\ phase = "read" /\ docker = "running" /\ docker' = "exited"
    /\ UNCHANGED <<args, phase, cursor, generation, pending, result>>

Drain ==
    /\ phase = "read" /\ cursor \in {"open", "waiting"}
    /\ ~Live \/ Fault = "detach"
    /\ cursor' = "drained" /\ pending' = "none"
    /\ UNCHANGED <<args, phase, docker, generation, result>>

Cancel ==
    /\ phase = "read" /\ phase' = "done"
    /\ result' = IF Fault = "cancel" /\ follow /\ cursor = "waiting"
                    THEN "transfer" ELSE "interrupted"
    /\ UNCHANGED <<args, docker, cursor, generation, pending>>

Finish ==
    /\ phase = "read" /\ (docker # "running" \/ Fault = "docker")
    /\ (cursor \in {"off", "drained"}
        \/ (Fault = "drain" /\ ~follow /\ cursor = "open")
        \/ (Fault = "idle" /\ Live /\ docker = "off" /\ cursor = "waiting"))
    /\ phase' = "done" /\ result' = "end"
    /\ UNCHANGED <<args, docker, cursor, generation, pending>>

Next == Select \/ Partial \/ Rotate \/ Refuse \/ DockerDone \/ Drain \/ Cancel \/ Finish
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ request \in Requests /\ source \in Sources /\ follow \in BOOLEAN
    /\ phase \in {"select", "read", "done"}
    /\ docker \in {"off", "running", "exited"}
    /\ cursor \in {"off", "waiting", "open", "drained"}
    /\ generation \in {"none", "first", "next", "unsafe"} /\ pending \in {"none", "first", "next"}
    /\ result \in {"none", "transfer", "interrupted", "refused", "end"}
Selection == phase = "read" =>
    /\ source \notin {"unsafe", "changed"}
    /\ ((docker # "off") <=> WantsDocker)
    /\ ((cursor # "off") <=> Available)
NoReplay == result = "transfer" => source \in {"unsafe", "changed"}
StayAttached == phase = "read" /\ Live => cursor # "drained"
CleanStart == generation = "next" => pending # "first"
Complete == result = "end" =>
    /\ docker # "running"
    /\ cursor \in {"off", "drained"}
    /\ ~Live
=============================================================================
