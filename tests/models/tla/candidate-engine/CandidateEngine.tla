-------------------------- MODULE CandidateEngine ---------------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLES pc, managed, pin, evidence, engine, home, first
vars == <<pc, managed, pin, evidence, engine, home, first>>
inputs == <<managed, pin, evidence>>
Engines == {"native", "compose"}
Init ==
  /\ pc = "Caller"
  /\ managed \in BOOLEAN
  /\ pin \in Engines \cup {"auto"}
  /\ evidence \in {"authored", "saved", "owned", "volume", "empty",
                    "unknown", "uncertain", "changed"}
  /\ engine = "none" /\ home = "caller" /\ first = "none"

Choose(e) ==
  /\ pc' = "Selected" /\ engine' = e
  /\ UNCHANGED <<inputs, home, first>>
Advance(stage) ==
  /\ pc' = stage /\ UNCHANGED <<inputs, engine, home, first>>

Resolve ==
  /\ pc = "Caller"
  /\ CASE pin # "auto" -> Choose(pin)
       [] evidence = "authored" -> Choose("native")
       [] evidence = "saved" -> Choose("compose")
       [] OTHER -> Advance("Inspect")

Containers ==
  /\ pc = "Inspect"
  /\ CASE evidence = "owned" -> Choose("compose")
       [] evidence = "unknown" ->
            IF Fault = "guess" THEN Choose("native") ELSE Advance("Refused")
       [] OTHER -> Advance("Volumes")

Storage ==
  /\ pc = "Volumes"
  /\ CASE evidence = "volume" /\ Fault # "ignore" -> Choose("compose")
       [] evidence = "uncertain" -> Advance("Refused")
       [] OTHER -> Advance("Recheck")

Identity ==
  /\ pc = "Recheck"
  /\ IF evidence = "changed" THEN Advance("Refused") ELSE Choose("native")

Bind ==
  /\ pc = "Selected"
  /\ pc' = "Bound"
  /\ home' = IF managed /\ engine = "native" /\ Fault # "home"
             THEN "verified" ELSE "caller"
  /\ UNCHANGED <<inputs, engine, first>>

Dispatch ==
  /\ pc = "Bound" /\ pc' = "Dispatched" /\ first' = engine
  /\ UNCHANGED <<inputs, engine, home>>

Finish ==
  /\ pc \in {"Refused", "Dispatched"}
  /\ IF Fault = "retry" /\ pc = "Dispatched" /\ engine = "native"
     THEN Choose("compose") ELSE UNCHANGED vars

Next == Resolve \/ Containers \/ Storage \/ Identity \/ Bind \/ Dispatch \/ Finish
Spec == Init /\ [][Next]_vars

Preserve ==
  /\ (pc \in {"Inspect", "Volumes", "Recheck"} => pin = "auto")
  /\ (engine # "none" =>
       IF pin # "auto" THEN engine = pin
       ELSE IF evidence \in {"authored", "empty"} THEN engine = "native"
       ELSE evidence \in {"owned", "volume", "saved"} /\ engine = "compose")
  /\ (pc \in {"Bound", "Dispatched"} =>
       (home = "verified") <=> (managed /\ engine = "native"))
  /\ (first # "none" => engine = first)
=============================================================================
