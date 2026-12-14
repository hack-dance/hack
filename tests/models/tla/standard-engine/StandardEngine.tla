---------------------------- MODULE StandardEngine ----------------------------
CONSTANT Fault
VARIABLES pin, capable, local, docker, viable, pc, engine, dispatched
inputs == <<pin, capable, local, docker, viable>>
vars == <<inputs, pc, engine, dispatched>>
Init ==
  /\ pin \in {"native", "compose", "auto"}
  /\ capable \in BOOLEAN
  /\ local \in {"clear", "home", "project", "unknown"}
  /\ docker \in {"absent", "present", "unknown"}
  /\ viable \in BOOLEAN
  /\ pc = "Caller" /\ engine = "none" /\ dispatched = "none"

Go(stage, selected) ==
  /\ pc' = stage /\ engine' = selected
  /\ UNCHANGED <<inputs, dispatched>>
Refuse == Go("Refused", "none")
Bind(selected) == Go("Bound", selected)
Choose ==
  /\ pc = "Caller"
  /\ CASE pin # "auto" -> Bind(pin)
       [] local = "unknown" -> Refuse
       [] OTHER -> Go("Inspect", "none")
Inspect ==
  /\ pc = "Inspect"
  /\ CASE docker = "unknown" /\ Fault # "guess" -> Refuse
       [] docker = "present" /\ local = "project" -> Refuse
       [] OTHER -> IF capable THEN Bind(IF docker = "present" THEN "compose" ELSE "native")
                   ELSE Go("Fallback", "none")
Fallback ==
  /\ pc = "Fallback"
  /\ IF (viable \/ Fault = "offline") /\
        (local = "clear" \/ (local = "home" /\ docker = "present") \/ Fault = "state")
     THEN Bind("compose") ELSE Refuse
Dispatch ==
  /\ pc = "Bound" /\ pc' = "Started" /\ dispatched' = engine
  /\ UNCHANGED <<inputs, engine>>
Finish ==
  /\ pc \in {"Refused", "Started"}
  /\ IF pc = "Started" /\ Fault = "retry" /\ engine = "native"
     THEN Bind("compose") ELSE UNCHANGED vars
Spec == Init /\ [][Choose \/ Inspect \/ Fallback \/ Dispatch \/ Finish]_vars
Preserve ==
  /\ (dispatched # "none" => engine = dispatched)
  /\ (engine # "none" =>
        IF pin # "auto" THEN engine = pin
        ELSE /\ local # "unknown" /\ docker # "unknown"
             /\ (engine = "native" => capable /\ docker = "absent")
             /\ (engine = "compose" =>
                   /\ local # "project"
                   /\ (docker = "present" \/ (~capable /\ local = "clear"))
                   /\ (capable \/ viable)))
=============================================================================
