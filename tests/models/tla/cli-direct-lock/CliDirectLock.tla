------------------------- MODULE CliDirectLock -------------------------
EXTENDS Naturals, FiniteSets
\* Nested adds the VMM command below a request, and lifecycle commands.
CONSTANTS Fault, Count, Kinds, Nested
\* The operation lock of one Compose-format project. Count frontends compete.
\* An "old" one is TypeScript or an earlier Rust build. It leaves no mark.
\* A directory keeps the number of the frontend that created it, so each number is
\* one generation of the lock.
Clients == 1..Count
VARIABLES kind, pc, path, mark, lock, seen, req, cmd, hook, bare, stolen
vars == <<kind, pc, path, mark, lock, seen, req, cmd, hook, bare, stolen>>

\* lock[i] holds the processes that share the kernel lock on directory i.
Cli(c) == <<"cli", c>>
Req(c) == <<"req", c>>
Cmd(c) == <<"cmd", c>>
Vm(c) == <<"vm", c>>
Holders == {"cli", "req", "cmd", "vm"} \X Clients
Steps == {"start", "made", "held", "open", "looked", "heir", "dead", "done"}

Init ==
    /\ kind \in [Clients -> Kinds]
    /\ pc = [c \in Clients |-> "start"]
    /\ path = 0 /\ mark = {} /\ bare = {} /\ stolen = FALSE
    /\ lock = [c \in Clients |-> {}]
    /\ seen = [c \in Clients |-> 0]
    /\ req = [c \in Clients |-> "none"]
    /\ cmd = [c \in Clients |-> "none"]
    /\ hook = [c \in Clients |-> "none"]

Go(c, step) == pc' = [pc EXCEPT ![c] = step]

\* An old frontend takes the name with mkdir. It fails while any directory has it.
Create(c) ==
    /\ pc[c] = "start" /\ kind[c] = "old" /\ path = 0
    /\ path' = c /\ Go(c, "open")
    /\ UNCHANGED <<kind, mark, lock, seen, req, cmd, hook, bare, stolen>>

\* A new one prepares its directory under a private name: kernel lock, then mark.
\* The faults expose a directory that lacks one of them.
Prepare(c) ==
    /\ pc[c] = "start" /\ kind[c] = "new"
    /\ lock' = [lock EXCEPT ![c] = IF Fault = "late" THEN @ ELSE @ \cup {Cli(c)}]
    /\ mark' = IF Fault = "bare" THEN mark ELSE mark \cup {c}
    /\ Go(c, "made")
    /\ UNCHANGED <<kind, path, seen, req, cmd, hook, bare, stolen>>
\* One exclusive rename gives it the lock's name.
Publish(c) ==
    /\ pc[c] = "made" /\ path = 0
    /\ path' = c /\ Go(c, "held")
    /\ UNCHANGED <<kind, mark, lock, seen, req, cmd, hook, bare, stolen>>
Lose(c) ==
    /\ pc[c] = "made" /\ path # 0
    /\ mark' = mark \ {c}
    /\ lock' = [lock EXCEPT ![c] = @ \ {Cli(c)}]
    /\ Go(c, "start")
    /\ UNCHANGED <<kind, path, seen, req, cmd, hook, bare, stolen>>
\* Only a fault leaves something to add after the name is visible.
Complete(c) ==
    /\ pc[c] = "held" /\ Fault \in {"late", "bare"}
    /\ c \notin bare /\ (Cli(c) \notin lock[c] \/ c \notin mark)
    /\ lock' = [lock EXCEPT ![c] = @ \cup {Cli(c)}]
    /\ mark' = mark \cup {c}
    /\ UNCHANGED <<kind, pc, path, seen, req, cmd, hook, bare, stolen>>

\* A runtime request can outlive its frontend, so it shares the kernel lock.
Request(c) ==
    /\ pc[c] \in {"held", "open"} /\ req[c] = "none"
    /\ req' = [req EXCEPT ![c] = "run"]
    /\ lock' = [lock EXCEPT ![c] = IF Cli(c) \in @ /\ Fault # "unshared"
                                    THEN @ \cup {Req(c)} ELSE @]
    /\ UNCHANGED <<kind, pc, path, mark, seen, cmd, hook, bare, stolen>>
\* The request starts a VMM command, which can outlive both of its ancestors.
Launch(c) ==
    /\ Nested /\ req[c] = "run" /\ cmd[c] = "none"
    /\ cmd' = [cmd EXCEPT ![c] = "run"]
    /\ lock' = [lock EXCEPT ![c] = IF Req(c) \in @ /\ Fault # "shallow"
                                    THEN @ \cup {Cmd(c)} ELSE @]
    /\ UNCHANGED <<kind, pc, path, mark, seen, req, hook, bare, stolen>>
\* It leaves a VM behind. The VM must not keep the lock.
Boot(c) ==
    /\ cmd[c] = "run"
    /\ cmd' = [cmd EXCEPT ![c] = "end"]
    /\ lock' = [lock EXCEPT ![c] = (@ \ {Cmd(c)}) \cup
                    (IF Fault = "leak" /\ Cmd(c) \in @ THEN {Vm(c)} ELSE {})]
    /\ UNCHANGED <<kind, pc, path, mark, seen, req, hook, bare, stolen>>
\* The request waits for its command. Once its frontend is dead, it can also be
\* killed. A frontend that is still alive then cleans up by other means.
Answer(c) ==
    /\ req[c] = "run" /\ (cmd[c] # "run" \/ pc[c] = "dead")
    /\ req' = [req EXCEPT ![c] = "end"]
    /\ lock' = [lock EXCEPT ![c] = @ \ {Req(c)}]
    /\ UNCHANGED <<kind, pc, path, mark, seen, cmd, hook, bare, stolen>>

\* A lifecycle command cannot share the lock, so the claim gives up its proof first.
Uncover(c) ==
    /\ Nested /\ pc[c] = "held"
    /\ mark' = mark \ {c} /\ bare' = bare \cup {c} /\ Go(c, "open")
    /\ UNCHANGED <<kind, path, lock, seen, req, cmd, hook, stolen>>
Hook(c) ==
    /\ hook[c] = "none"
    /\ pc[c] = "open" \/ (Fault = "covered" /\ pc[c] = "held")
    /\ hook' = [hook EXCEPT ![c] = "run"]
    /\ UNCHANGED <<kind, pc, path, mark, lock, seen, req, cmd, bare, stolen>>
HookEnd(c) ==
    /\ hook[c] = "run"
    /\ hook' = [hook EXCEPT ![c] = "end"]
    /\ UNCHANGED <<kind, pc, path, mark, lock, seen, req, cmd, bare, stolen>>

\* The owner waits for its own children, then frees the name in one step.
Release(c) ==
    /\ pc[c] \in {"held", "open"} /\ req[c] # "run" /\ hook[c] # "run"
    /\ path' = IF path = c THEN 0 ELSE path
    /\ mark' = mark \ {c}
    /\ lock' = [lock EXCEPT ![c] = @ \ {Cli(c)}]
    /\ Go(c, "done")
    /\ UNCHANGED <<kind, seen, req, cmd, hook, bare, stolen>>

\* SIGKILL can land between any two steps. The kernel closes every descriptor.
Kill(c) ==
    /\ pc[c] \notin {"start", "dead", "done"}
    /\ lock' = [i \in Clients |-> lock[i] \ {Cli(c)}]
    /\ Go(c, "dead")
    /\ UNCHANGED <<kind, path, mark, seen, req, cmd, hook, bare, stolen>>

\* A new frontend reads the mark, tries the kernel lock and then checks that the
\* name still leads to the directory that it locked.
Look(c) ==
    /\ pc[c] = "start" /\ kind[c] = "new" /\ path # 0
    /\ path \in mark \/ Fault = "ownerless"
    /\ seen' = [seen EXCEPT ![c] = path] /\ Go(c, "looked")
    /\ UNCHANGED <<kind, path, mark, lock, req, cmd, hook, bare, stolen>>
Take(c) ==
    LET i == seen[c]
        won == /\ lock[i] = {} \/ Fault = "unlocked"
               /\ \/ path = i /\ (i \in mark \/ Fault = "ownerless")
                  \/ Fault = "swapped"
    IN /\ pc[c] = "looked"
       /\ lock' = IF won THEN [lock EXCEPT ![i] = @ \cup {Cli(c)}] ELSE lock
       /\ Go(c, IF won THEN "heir" ELSE "start")
       /\ UNCHANGED <<kind, path, mark, seen, req, cmd, hook, bare, stolen>>
Working(i) == pc[i] \notin {"dead", "done"} \/ req[i] = "run" \/ cmd[i] = "run"
              \/ hook[i] = "run"
Clear(c) ==
    /\ pc[c] = "heir"
    /\ stolen' = (stolen \/ (path # 0 /\ Working(path)))
    /\ path' = 0 /\ mark' = mark \ {seen[c]}
    /\ lock' = [lock EXCEPT ![seen[c]] = @ \ {Cli(c)}]
    /\ Go(c, "start")
    /\ UNCHANGED <<kind, seen, req, cmd, hook, bare>>

Next == \E c \in Clients:
    \/ Create(c) \/ Prepare(c) \/ Publish(c) \/ Lose(c) \/ Complete(c)
    \/ Request(c) \/ Launch(c) \/ Boot(c) \/ Answer(c)
    \/ Uncover(c) \/ Hook(c) \/ HookEnd(c) \/ Release(c)
    \/ Kill(c) \/ Look(c) \/ Take(c) \/ Clear(c)
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ kind \in [Clients -> {"new", "old"}] /\ pc \in [Clients -> Steps]
    /\ path \in 0..Count /\ mark \subseteq Clients /\ bare \subseteq Clients
    /\ stolen \in BOOLEAN
    /\ lock \in [Clients -> SUBSET Holders] /\ seen \in [Clients -> 0..Count]
    /\ req \in [Clients -> {"none", "run", "end"}]
    /\ cmd \in [Clients -> {"none", "run", "end"}]
    /\ hook \in [Clients -> {"none", "run", "end"}]

\* A project change by one frontend, including one that its owner did not survive.
Changing(c) == \/ pc[c] \in {"held", "open"} \/ req[c] = "run"
               \/ cmd[c] = "run" \/ hook[c] = "run"
NoOverlap == \A a, b \in Clients: a # b => ~(Changing(a) /\ Changing(b))
\* Another frontend removes a directory only after all of its work has ended.
NothingStolen == ~stolen
\* Without its mark, a dead owner's directory stays.
UnprovenStays ==
    \A c \in Clients:
        (pc[c] = "heir" /\ path = seen[c]) => seen[c] \in mark
\* A frontend that read an earlier generation never acts once a later one exists.
LaterStays ==
    \A c \in Clients: pc[c] = "heir" => path \in {0, seen[c]}
\* Two frontends that take over different generations never act at the same time, and
\* the name always leads to the generation that the only heir locked.
OneHeir ==
    \A c \in Clients: pc[c] = "heir" =>
        path = seen[c] /\ \A d \in Clients \ {c}: pc[d] # "heir"
\* However a covered frontend dies, its lock keeps the proof.
NeverStranded ==
    (path # 0 /\ kind[path] = "new" /\ pc[path] = "dead" /\ path \notin bare)
        => path \in mark
\* A marked directory can always be settled once its covered work has ended.
CanSettle ==
    \A i \in Clients:
        (/\ path = i /\ i \in mark /\ pc[i] = "dead" /\ req[i] # "run" /\ cmd[i] # "run"
         /\ \A c \in Clients: ~(pc[c] = "heir" /\ seen[c] = i))
        => lock[i] = {}
========================================================================
