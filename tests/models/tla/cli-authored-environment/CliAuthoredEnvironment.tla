---------------- MODULE CliAuthoredEnvironment ----------------
EXTENDS Naturals
CONSTANT Fault
\* One selected service on a Ready run or a Direct startup reservation.
\* Destinations A and B remap the same managed source K.
\* A detached worker receives a separate private batch of winning
\* shutdown values, identified by ordinal, never by the name K.
VARIABLES op, record, names, eligible, step, choice, change, result,
          readValues, sends, attached, frame, digest, outcome, warning, restored,
          guest, layer
vars == <<op,record,names,eligible,step,choice,change,result,readValues,
          sends,attached,frame,digest,outcome,warning,restored,guest,layer>>
Ops == {"exec","tty","run","directExec","directStart","directTty","directRun","hookWorker","hostProcess"}
Worker == op = "hookWorker"
Host == op = "hostProcess"
Stream == op \in {"directTty","directRun"}
Direct == Host \/ Worker \/ Stream \/ op \in {"directExec","directStart"}
Advisory == Stream \/ op \in {"exec","tty","directExec"}
TerminalOp == op \in {"tty","directTty"}
Peers == {"none","matched","unsupported","wrongBoot","wrongPid"}
PeersForOp == CASE Worker -> {"matched","wrongOwner"}
                   [] Host -> {"matched","wrongController"}
                   [] OTHER -> Peers \ {"none"}
Granted == ~(Stream \/ Worker \/ Host) \/ guest = "matched"
Records == {"absent","foreign","current","uncertain"}
Names == {"empty","layer","inherited","ambiguous","isolated","unverified","nested"}
Changes == {"same","record","receipt","binary","checkout","layer","role","reader","cancel"}
DirectChanges == Changes \cup {"binding","overlay","profile"}
StreamChanges == DirectChanges \cup {"generation"}
HostChanges == DirectChanges \cup {"controller","attempt","listener"}
WorkerChanges == DirectChanges \cup {"hookLease","hookPlan","winner"}
Choices == {"none","defer","unrecorded","plain","managed","closed"}
Outcomes == {"none","unchanged","changed","unknown","cancelled","refused"}
Unknown == record \in {"absent","foreign"}
Missing == Unknown /\ names \in {"layer","inherited"}
Links == IF names = "inherited" THEN {"returnLink"} ELSE {}
Public == names \in {"empty","isolated","nested"} /\ eligible /\ record # "uncertain"
Managed == record = "current" /\ names \in {"layer","inherited"} /\ eligible
Active == result \in {"plain","managed"}
Init ==
    /\ op \in Ops /\ record \in Records /\ names \in Names /\ eligible \in BOOLEAN
    \* Direct uses its checked branch envelope as selector authority.
    \* A fingerprint receipt is advisory and cannot replace the envelope.
    /\ Direct => record = "current"
    /\ names = "isolated" => Direct
    \* A nested pool project has no local layer and no matching startup
    \* selection. Files in the primary checkout belong to another project.
    /\ names = "nested" => ~Direct /\ Unknown
    /\ names = "unverified" => Direct \/ Unknown
    /\ step = "inspect" /\ choice = "none" /\ change = "same"
    /\ result = "none" /\ readValues = FALSE /\ sends = 0 /\ attached = FALSE
    /\ frame = {} /\ digest = {} /\ outcome = "none" /\ warning = FALSE /\ restored = FALSE
    /\ guest = "none" /\ layer = "none"

\* Eligibility includes a verified selector, complete compiler binding plan,
\* a usable reader key when required and the worktree policy.
\* A selected primary can be the only source. An isolated checkout
\* ignores primary files. An unverified Git pair cannot supply any input.
Select ==
    /\ step = "inspect"
    /\ choice' = CASE Missing /\ names = "layer" /\ Fault = record -> "plain"
                   [] Missing /\ names = "inherited" /\ Fault = "primary" -> "plain"
                   [] Missing -> "unrecorded"
                   [] names = "unverified" /\ Fault = "unverified" -> "managed"
                   [] Public /\ names = "nested" /\ Fault = "nested" -> "defer"
                   [] Public -> "plain"
                   [] names = "ambiguous" /\ Fault = "name" -> "plain"
                   [] record = "uncertain" /\ Fault = "uncertain" -> "unrecorded"
                   [] ~eligible /\ names = "empty" /\ Fault = "eligibility" -> "plain"
                   [] record = "current" /\ names = "layer" /\ Fault = "current" -> "unrecorded"
                   [] Managed -> "managed"
                   [] OTHER -> "defer"
    /\ step' = IF (Stream \/ Worker \/ Host) /\ choice' # "defer" THEN "hello" ELSE "pin"
    /\ readValues' = (Managed \/ (Missing /\ names = "layer" /\ Fault = "read")
                     \/ (names = "isolated" /\ Public /\ Fault = "isolated"))
    /\ UNCHANGED <<op,record,names,eligible,change,result,sends,attached,
                   frame,digest,outcome,warning,restored,guest,layer>>

\* Only identifiers travel on the first exchange. No secret or command
\* frame belongs to this negotiation, even for an otherwise valid service.
Hello ==
    /\ step = "hello" /\ step' = "pin"
    /\ guest' \in PeersForOp
    /\ frame' = IF Fault = "early" /\ Managed THEN {"A","B"} ELSE {}
    /\ UNCHANGED <<op,record,names,eligible,change,result,choice,readValues,
                   sends,attached,digest,outcome,warning,restored,layer>>
Race ==
    /\ step = "pin" /\ step' = "check"
    /\ change' \in CASE choice = "defer" \/ ~Granted -> {"same"}
                    [] Host -> HostChanges \cup Links
                    [] Worker -> WorkerChanges \cup Links
                    [] Stream -> StreamChanges \cup Links
                    [] Direct -> DirectChanges \cup Links
                    [] OTHER -> Changes
    /\ UNCHANGED <<op,record,names,eligible,choice,result,readValues,sends,
                   attached,frame,digest,outcome,warning,restored,guest,layer>>

Check ==
    /\ step = "check"
    /\ result' = CASE Direct /\ Fault = "fallback" /\ change = "binding" -> "defer"
                   [] Direct /\ choice = "defer" -> "closed"
                   [] ~Granted /\ Fault # guest -> "closed"
                   [] names = "nested" /\ choice = "plain"
                      /\ ((change = "checkout" /\ Fault = "nestedCheckout")
                           \/ (change = "layer" /\ Fault = "nestedLayer")) -> "plain"
                   [] change = "same" \/ (Fault = change /\ choice = "managed") -> choice
                   [] Direct -> "closed"
                   [] OTHER -> "defer"
    /\ step' = IF result' \in {"plain","managed"} THEN "ready" ELSE "done"
    /\ sends' = IF result' = "unrecorded" /\ Fault = "send" THEN 1 ELSE 0
    /\ attached' = (TerminalOp /\ (step' = "ready" \/ (result' = "unrecorded" /\ Fault = "attach")))
    /\ UNCHANGED <<op,record,names,eligible,choice,change,readValues,frame,
                   digest,outcome,warning,restored,guest,layer>>

\* Interrupt after entering raw mode but before the first write.
Abort ==
    /\ step = "ready" /\ Stream /\ step' = "done"
    /\ outcome' = "cancelled"
    /\ restored' = (attached /\ Fault # "disarm")
    /\ UNCHANGED <<op,record,names,eligible,choice,change,result,readValues,
                   sends,attached,frame,digest,warning,guest,layer>>

\* A partial frame or lost reply is still one attempt. It cannot transfer.
Submit ==
    /\ step = "ready" /\ step' = "sent"
    /\ sends' = 1
    /\ layer' = CASE ~Stream -> "none"
                  [] op = "directRun" /\ Fault # "reuse" -> "fresh"
                  [] OTHER -> "service"
    /\ frame' = CASE result # "managed" -> {}
                  [] Fault = "extra" -> {"A","B","peer"}
                  [] Fault = "credential" -> {"A","B","credential"}
                  [] Fault = "empty" -> {}
                  [] Host /\ Fault = "sessionEnv" -> {"A","B","session"}
                  [] Worker /\ Fault = "namedSlot" -> {"K"}
                  [] Worker /\ Fault = "extraSlot" -> {"slot","peer"}
                  [] Worker -> {"slot"}
                  [] op = "directStart" /\ Fault = "hostInGuest" -> {"K","slot"}
                  [] op = "directStart" /\ Fault # "premap" -> {"K"}
                  [] OTHER -> {"A","B"}
    /\ UNCHANGED <<op,record,names,eligible,choice,change,result,readValues,
                   attached,digest,outcome,warning,restored,guest>>

Finish ==
    /\ step = "sent" /\ step' = "done"
    /\ outcome' \in Outcomes \ {"none"}
    /\ restored' = (attached /\ Fault # "restore")
    /\ sends' = IF outcome' = "unknown" /\ Fault = "replay" THEN 2 ELSE sends
    /\ digest' = IF (Advisory \/ op = "directStart") /\ outcome' \in {"changed","unchanged"} /\ result = "managed"
                    THEN IF Fault = "remap" THEN frame ELSE {"K"} ELSE {}
    /\ warning' = ((Advisory /\ outcome' = "changed") \/ (outcome' = "unknown" /\ Fault = "warn"))
    /\ UNCHANGED <<op,record,names,eligible,choice,change,result,readValues,attached,frame,guest,layer>>

Next == Select \/ Hello \/ Race \/ Check \/ Abort \/ Submit \/ Finish
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ op \in Ops /\ record \in Records /\ names \in Names /\ eligible \in BOOLEAN
    /\ step \in {"inspect","hello","pin","check","ready","sent","done"} /\ choice \in Choices
    /\ change \in (StreamChanges \cup HostChanges \cup WorkerChanges \cup Links) /\ result \in Choices /\ outcome \in Outcomes
    /\ readValues \in BOOLEAN /\ sends \in 0..2 /\ attached \in BOOLEAN
    /\ frame \subseteq {"A","B","K","peer","credential","slot","session"} /\ digest \subseteq {"A","B","K"}
    /\ restored \in BOOLEAN /\ warning \in BOOLEAN
    /\ guest \in (Peers \cup {"wrongOwner","wrongController"}) /\ layer \in {"none","fresh","service"}
ValueFree == readValues => Managed
NoGuess == (choice = "plain" => Public) /\ (choice = "managed" => Managed)
Refusal == choice = "unrecorded" => Missing
Fresh == (Active \/ result = "unrecorded") => change = "same"
NoSend == sends > 0 => Active
Terminal == attached => TerminalOp /\ Active
Explain == step = "done" /\ change = "same" /\ Missing => result = "unrecorded"
Proceed == step = "done" /\ Granted /\ change = "same" /\ (Public \/ Managed) => Active
Bound == Direct => result # "defer"
Private == frame = CASE sends = 0 \/ result # "managed" -> {}
                        [] Worker -> {"slot"}
                        [] op = "directStart" -> {"K"}
                        [] OTHER -> {"A","B"}
SourceKeys == digest # {} => digest = {"K"}
Once == sends <= 1
Restored == step = "done" /\ attached => restored
Advice == warning => outcome = "changed" /\ Advisory
Admitted == Active => Granted
Isolated == (Stream /\ sends > 0) => (layer = "fresh" <=> op = "directRun")
====================================================================
