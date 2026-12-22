---------------- MODULE CliComposeHooks ----------------
EXTENDS Naturals
CONSTANT Fault
\* One phase, its enclosing operation and the next command. "advance"
\* means admit the next effect, or publish completion for a final phase.
VARIABLES phase, selection, step, marker, pending, calls, terminal,
          result, advance, changed, retreat, evidence
vars == <<phase, selection, step, marker, pending, calls, terminal,
          result, advance, changed, retreat, evidence>>
Phases == {"before", "after", "down.before", "down.after"}
Selections == {"exact", "unbound", "edited", "recovery", "stopped", "previous"}
Outcomes == {"ok", "failed", "cancelled", "lost", "descendant", "timeout"}
Changes == {"same", "generated", "contract", "identity", "lostOwner", "readiness"}
Down == phase \in {"down.before", "down.after"}
Bound == phase # "before"
Eligible == selection = "exact"
Unclear == result \in {"lost", "cancelled", "descendant"}
Fresh == changed = "same" \/ (phase = "before" /\ changed = "generated")

Init ==
    /\ phase \in Phases
    /\ selection \in IF Down THEN Selections ELSE {"exact", "previous"}
    /\ step = "choose" /\ pending = FALSE /\ calls = 0 /\ terminal = FALSE
    /\ marker = IF selection = "previous" THEN "unknown" ELSE "none"
    /\ result = "waiting" /\ advance = FALSE /\ changed = "same"
    /\ retreat = FALSE /\ evidence = "none"

Choose ==
    /\ step = "choose"
    /\ LET allow == Eligible \/ (Fault = "binding" /\ selection = "edited")
                            \/ (Fault = "recovery" /\ selection = "recovery")
                            \/ (Fault = "unbound" /\ selection = "unbound")
                            \/ (Fault = "repeat" /\ selection = "stopped")
                            \/ (Fault = "retry" /\ selection = "previous")
       IN /\ step' = IF allow THEN "journal" ELSE "done"
          /\ pending' = (allow /\ Bound)
    /\ UNCHANGED <<phase, selection, marker, calls, terminal, result,
                    advance, changed, retreat, evidence>>

Record ==
    /\ step = "journal"
    /\ step' = "invoke"
    /\ marker' = CASE Fault = "record" -> "none"
                   [] Fault = "anchor" /\ Bound -> "foreign"
                   [] OTHER -> "ours"
    /\ UNCHANGED <<phase, selection, pending, calls, terminal, result,
                    advance, changed, retreat, evidence>>

Invoke ==
    /\ step = "invoke"
    /\ calls' = 1 /\ terminal' = TRUE /\ step' = "child"
    /\ evidence' = marker
    /\ UNCHANGED <<phase, selection, marker, pending, result,
                    advance, changed, retreat>>

Finish ==
    /\ step = "child"
    /\ result' \in Outcomes /\ step' = "observe"
    /\ terminal' = (Fault = "terminal" /\ result' = "cancelled")
    /\ UNCHANGED <<phase, selection, marker, pending, calls,
                    advance, changed, retreat, evidence>>

Observe ==
    /\ step = "observe" /\ step' = "decide"
    /\ marker' = CASE result = "lost" -> IF Fault = "erase" THEN "none" ELSE "foreign"
                      [] Unclear /\ Fault # "forget" -> marker
                      [] OTHER -> "none"
    /\ changed' \in IF result = "ok" THEN Changes ELSE {"same"}
    /\ UNCHANGED <<phase, selection, pending, calls, terminal, result,
                    advance, retreat, evidence>>

Decide ==
    /\ step = "decide" /\ step' = "next"
    /\ advance' = ((result = "ok" /\ ((Fresh /\ ~(Fault = "generated" /\ changed = "generated"))
                \/ (Fault = "stale" /\ changed = "identity")
                \/ (Fault = "ready" /\ phase = "after" /\ changed = "readiness")))
                \/ (Fault = "exit" /\ result = "failed"))
    /\ pending' = (pending /\ ~advance' /\ ~(Fault = "pending" /\ result = "failed"))
    /\ retreat' = (Fault = "fallback" /\ result = "timeout")
    /\ UNCHANGED <<phase, selection, marker, calls, terminal, result,
                    changed, evidence>>

NextCommand ==
    /\ step = "next" /\ step' = "done"
    /\ calls' = IF Unclear /\ Fault = "replay" THEN calls + 1 ELSE calls
    /\ UNCHANGED <<phase, selection, marker, pending, terminal, result,
                    advance, changed, retreat, evidence>>

Next == Choose \/ Record \/ Invoke \/ Finish \/ Observe \/ Decide \/ NextCommand
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ phase \in Phases /\ selection \in Selections
    /\ step \in {"choose","journal","invoke","child","observe","decide","next","done"}
    /\ marker \in {"none","ours","foreign","unknown"} /\ pending \in BOOLEAN
    /\ calls \in 0..2 /\ terminal \in BOOLEAN /\ advance \in BOOLEAN
    /\ changed \in Changes /\ result \in Outcomes \cup {"waiting"}
    /\ retreat \in BOOLEAN /\ evidence \in {"none","ours","foreign","unknown"}
Admitted == calls > 0 => Eligible
Journaled == calls > 0 => evidence = "ours"
Restored == step # "child" => ~terminal
Uncertain == Unclear /\ result # "lost" => marker = "ours"
Replaced == result = "lost" /\ step \in {"decide", "next", "done"} => marker = "foreign"
Retained == Bound /\ calls > 0 /\ ~advance => pending
NoReplay == calls <= 1 /\ ~retreat
Verified == advance => result = "ok" /\ Fresh
Progress == step = "done" /\ Eligible =>
            (calls = 1 /\ (advance = (result = "ok" /\ Fresh)))
==========================================================
