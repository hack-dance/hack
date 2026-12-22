------------------------- MODULE CliDashboard --------------------------
EXTENDS Naturals
CONSTANT Fault

\* One project command, one representative read group and two output pipes.
\* Exiting and releasing a pipe are independent, in either order.
Streams == {"out", "err"}
VARIABLES phase, verified, current, reader, issued, leader, pipes, result,
          restored, sampled, sent, late, target
vars == <<phase, verified, current, reader, issued, leader, pipes, result,
          restored, sampled, sent, late, target>>

Init == /\ target = "project" /\ phase = "view" /\ verified = FALSE /\ current = TRUE /\ reader = FALSE
        /\ issued = 0 /\ leader = "absent" /\ pipes = {} /\ result = "pending"
        /\ restored = FALSE /\ sampled = "none" /\ sent = "none" /\ late = FALSE

\* Compress refreshes before the keypress into the latest status. Hold
\* the observed inputs for the command guard as a record of the decision.
Status(kind) ==
    /\ phase = "view" /\ issued = 0
    /\ target \in {"project", "unscoped", "unstarted", "direct"}
    /\ verified' = (kind # "failed")
    /\ reader' = (kind \in {"classic", "unscoped", "direct"})
    /\ target' = CASE kind = "unstarted" -> "unstarted"
                   [] kind = "unscoped" -> "unscoped"
                   [] kind = "direct" -> "direct"
                   [] OTHER -> "project"
    /\ UNCHANGED <<phase, current, issued, leader, pipes, result,
                   restored, sampled, sent, late>>
\* The directory, registry ID or nearest checkout may change during
\* terminal restoration, even after the operator chose the shell.
Replace ==
    /\ phase \in {"view", "handoff"} /\ issued = 0 /\ current /\ current' = FALSE
    /\ UNCHANGED <<phase, verified, reader, issued, leader, pipes, result,
                   restored, sampled, sent, late, target>>
\* A service keypress captures one exact target. Rechecking confirms
\* both identities or discards that intent, never widening its scope.
RequestService ==
    /\ phase = "view" /\ verified /\ issued = 0 /\ target = "project"
    /\ target' = "checking"
    /\ UNCHANGED <<phase, verified, current, reader, issued, leader,
                   pipes, result, restored, sampled, sent, late>>
Recheck(matches) ==
    /\ phase = "view" /\ target = "checking" /\ issued = 0
    /\ target' = IF matches THEN "matched" ELSE "changed"
    /\ UNCHANGED <<phase, verified, current, reader, issued, leader,
                   pipes, result, restored, sampled, sent, late>>
\* The child pins the same record it will use under the project lock.
\* A changed record includes byte-identical contents at a new inode.
PinDirect(matches) ==
    /\ phase = "view" /\ target = "direct" /\ issued = 0 /\ verified
    /\ target' = IF matches THEN "bound" ELSE "replaced"
    /\ UNCHANGED <<phase, verified, current, reader, issued, leader,
                   pipes, result, restored, sampled, sent, late>>

Launch(start) ==
    /\ phase = "view"
    /\ target \in {"project", "matched", "unscoped", "bound"}
           \/ (Fault = "direct-owner" /\ target = "replaced")
           \/ (Fault = "direct-skip" /\ target = "direct")
           \/ (target = "unstarted" /\ (start \/ Fault = "fresh-scope"))
           \/ (Fault = "service-change" /\ target = "changed")
           \/ (Fault = "service-skip" /\ target = "checking")
    /\ verified \/ Fault = "unverified"
    /\ current \/ Fault = "changed"
    /\ issued = 0 \/ (Fault = "duplicate" /\ issued = 1 /\ leader = "running")
    /\ issued' = issued + 1 /\ leader' = "running" /\ pipes' = Streams
    /\ target' = IF target = "unstarted"
                   THEN IF start THEN "first-up" ELSE "wrong-action"
                   ELSE target
    /\ UNCHANGED <<phase, verified, current, reader, result,
                   restored, sampled, sent, late>>

\* Both EOF orders are possible even after the child exits. A read
\* error and a child failure are represented by an unsuccessful result.
Close(s) ==
    /\ s \in pipes /\ result = "pending" /\ pipes' = pipes \ {s}
    /\ UNCHANGED <<phase, verified, current, reader, issued, leader,
                   result, restored, sampled, sent, late, target>>
Observe(status) ==
    /\ leader = "running" /\ leader' = status
    /\ UNCHANGED <<phase, verified, current, reader, issued, pipes,
                   result, restored, sampled, sent, late, target>>
Reap ==
    /\ leader \in {"ok", "failed"} /\ result = "pending"
    /\ pipes = {} \/ (Fault = "short" /\ pipes # Streams)
    /\ result' = leader
    /\ UNCHANGED <<phase, verified, current, reader, issued, leader,
                   pipes, restored, sampled, sent, late, target>>
\* Five seconds with inherited writers after WNOWAIT observed an exit.
Expire ==
    /\ leader \in {"ok", "failed"} /\ result = "pending" /\ pipes # {}
    /\ result' = IF Fault = "timeout" /\ leader = "ok" THEN "ok" ELSE "incomplete"
    /\ UNCHANGED <<phase, verified, current, reader, issued, leader,
                   pipes, restored, sampled, sent, late, target>>

\* A quit key or an error leaves the event loop. Restore denotes the
\* attempt, including partial failure, before any shutdown wait.
Quit ==
    /\ phase = "view" /\ phase' = "leaving"
    /\ UNCHANGED <<verified, current, reader, issued, leader, pipes,
                   result, restored, sampled, sent, late, target>>
Finish ==
    /\ phase = "leaving" /\ phase' = "drain"
    /\ restored' = (Fault # "raw" \/ issued = 0)
    /\ reader' = (Fault = "reader" /\ reader)
    /\ UNCHANGED <<verified, current, issued, leader, pipes,
                   result, sampled, sent, late, target>>
\* Samples are distinct swaps in the foreground loop. A later TERM
\* may follow a keyboard interrupt even if the child ignored INT.
Forward(sig) ==
    /\ phase = "drain" /\ issued = 1
    /\ result = "pending" \/ Fault = "stale"
    /\ sampled = "none" \/ (sampled = "int" /\ sig = "term")
    /\ sampled' = sig
    /\ sent' = IF Fault = "lost" /\ sent # "none" THEN sent ELSE sig
    /\ late' = (result # "pending")
    /\ UNCHANGED <<phase, verified, current, reader, issued, leader,
                   pipes, result, restored, target>>
Return ==
    /\ phase = "drain"
    /\ issued = 0 \/ result # "pending" \/ Fault = "abandon"
    /\ phase' = "done"
    /\ UNCHANGED <<verified, current, reader, issued, leader, pipes,
                   result, restored, sampled, sent, late, target>>

\* A shell borrows the terminal directly. Drop the reader and restore the
\* screen before handing over input. The guest then confirms the selected
\* service process in the same boot, or receives no command at all.
Handoff ==
    /\ phase = "view" /\ issued = 0 /\ verified /\ target \in {"project", "direct"}
    /\ target' = IF current THEN "prepared" ELSE "changed"
    /\ phase' = "handoff"
    /\ restored' = (Fault # "shell-raw")
    /\ reader' = (Fault = "shell-reader" /\ reader)
    /\ UNCHANGED <<verified, current, issued, leader, pipes, result, sampled, sent, late>>

AdmitShell(matches) ==
    LET valid == current /\ matches
        start == valid \/ Fault = "shell-change"
                       \/ (Fault = "shell-selection" /\ target = "prepared" /\ matches)
    IN /\ phase = "handoff"
       /\ phase' = "attached"
       /\ target' = IF valid THEN "shell" ELSE "refused-shell"
       /\ issued' = IF start THEN 1 ELSE 0
       /\ leader' = IF start THEN "running" ELSE "absent"
       /\ UNCHANGED <<verified, current, reader, pipes, result, restored, sampled, sent, late>>

\* Each later, deliberate request starts a new instance.
ReleaseShell ==
    /\ phase = "attached"
    /\ phase' = "done"
    /\ leader' = IF issued = 1 THEN "ok" ELSE "absent"
    /\ result' = IF issued = 1 THEN "ok" ELSE "failed"
    /\ UNCHANGED <<verified, current, reader, issued, pipes, restored, sampled, sent, late, target>>

Next == \/ Handoff \/ ReleaseShell
        \/ \E matches \in BOOLEAN : AdmitShell(matches)
        \/ \E kind \in {"classic", "unscoped", "unstarted", "failed", "direct"} : Status(kind)
        \/ Replace \/ RequestService
        \/ \E start \in BOOLEAN : Launch(start)
        \/ \E matches \in BOOLEAN : Recheck(matches) \/ PinDirect(matches)
        \/ \E s \in Streams : Close(s)
        \/ \E status \in {"ok", "failed"} : Observe(status)
        \/ Reap \/ Expire \/ Quit \/ Finish
        \/ \E sig \in {"int", "term"} : Forward(sig)
        \/ Return
Spec == Init /\ [][Next]_vars

TypeOK == /\ target \in {"project", "checking", "matched", "changed",
                             "direct", "bound", "replaced",
                             "unscoped", "unstarted", "first-up", "wrong-action", "prepared", "shell", "refused-shell"}
          /\ phase \in {"view", "leaving", "drain", "done", "handoff", "attached"}
          /\ verified \in BOOLEAN /\ current \in BOOLEAN /\ reader \in BOOLEAN
          /\ issued \in 0..2 /\ leader \in {"absent", "running", "ok", "failed"}
          /\ pipes \subseteq Streams
          /\ result \in {"pending", "ok", "failed", "incomplete"}
          /\ restored \in BOOLEAN /\ late \in BOOLEAN
          /\ sampled \in {"none", "int", "term"} /\ sent \in {"none", "int", "term"}
Authorized == issued > 0 => verified /\ current /\
    target \in {"project", "matched", "unscoped", "first-up", "shell", "bound"}
Single == issued <= 1
RestoredFirst == phase \in {"drain", "done", "handoff", "attached"} => restored /\ ~reader
Settled == phase = "done" /\ issued > 0 => result # "pending"
Forwarded == sampled = sent
Owned == ~late
BothStreams == result \in {"ok", "failed"} => pipes = {}
=======================================================================
