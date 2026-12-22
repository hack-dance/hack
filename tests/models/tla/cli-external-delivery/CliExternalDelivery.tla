----------------------- MODULE CliExternalDelivery -----------------------
EXTENDS Naturals
CONSTANT Fault
\* Two winning keys may share a location. One command owns provider reads
\* and sees at most one change, before use or after a lifecycle hook.
VARIABLES action, plan, stage, calls, event, approved, output, stored, again
vars == <<action,plan,stage,calls,event,approved,output,stored,again>>
Actions == {"get","host","compose","inspect","native","login"}
Plans == {"one","two","override","unknown","control","injection","sibling"}
Events == {"same","cancel","denied","key","layers","model","hook","own-edit"}
Consumers == {"get","host","compose"}
Blocked == plan \in {"override","unknown","sibling"}
        \/ (plan = "control" /\ action # "get")
        \/ (plan = "injection" /\ action = "compose")
Allowed == action \in Consumers /\ ~Blocked
Needed == IF action # "get" /\ plan = "two" THEN 2 ELSE 1
Fresh == event = "same" \/ (event = "own-edit" /\ action = "compose")
Init ==
    /\ action \in Actions /\ plan \in Plans
    /\ stage = "validate" /\ calls = 0 /\ event = "same"
    /\ approved = FALSE /\ output = "empty" /\ stored = "none" /\ again = FALSE

Check ==
    /\ stage = "validate"
    /\ LET read == Allowed
           \/ (Fault = "hidden" /\ plan = "override")
           \/ (Fault = "bad" /\ plan = "unknown")
           \/ (Fault = "repo" /\ plan = "sibling")
           \/ (Fault = "control" /\ plan = "control" /\ action = "host")
           \/ (Fault = "injected" /\ plan = "injection" /\ action = "compose")
           \/ (Fault = "inspect" /\ action = "inspect")
       IN /\ calls' = IF read THEN 1 ELSE 0
          /\ stage' = IF read THEN "provider" ELSE "done"
    /\ UNCHANGED <<action,plan,event,approved,output,stored,again>>
Answer ==
    /\ stage = "provider"
    /\ event' \in (IF action = "compose" THEN Events ELSE Events \ {"model","hook","own-edit"})
    /\ calls' = IF Fault = "duplicate" THEN 3
                ELSE IF event' \in {"denied","cancel"} THEN calls ELSE Needed
    /\ approved' = (event' \notin {"denied","cancel"} \/ Fault = "partial")
    /\ stage' = "check"
    /\ UNCHANGED <<action,plan,output,stored,again>>
Deliver ==
    /\ stage = "check"
    /\ LET launch == (Fault = "cancelled" /\ event = "cancel") \/ (Fault # "lost" /\ approved /\ (Fresh \/ Fault = event
                              \/ (Fault = "partial" /\ event = "denied")))
       IN /\ output' = IF ~launch THEN "empty"
                       ELSE IF action = "compose"
                            THEN IF Fault = "leak" THEN "original" ELSE "generated"
                       ELSE action
          /\ stored' = IF launch /\ action = "compose"
                       THEN IF Fault = "persist" THEN "value" ELSE "reference"
                       ELSE "none"
          /\ again' = (~launch /\ Fault = "replay")
    /\ stage' = "done"
    /\ UNCHANGED <<action,plan,calls,event,approved>>
Next == Check \/ Answer \/ Deliver
Spec == Init /\ [][Next]_vars

Admitted == calls > 0 => Allowed
Once == calls <= Needed
Complete == output # "empty" => approved /\ calls = Needed /\ event \notin {"cancel","denied"}
Bound == output # "empty" => Fresh
Isolated == output # "empty" => output = (IF action = "compose" THEN "generated" ELSE action)
Private == stored # "value"
Owned == calls > 0 => ~again
Progress == stage = "done" /\ Allowed /\ Fresh => output # "empty"
=============================================================================
