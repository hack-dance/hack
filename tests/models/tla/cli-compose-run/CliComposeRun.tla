--------------------------- MODULE CliComposeRun ---------------------------
EXTENDS Naturals
CONSTANT Fault

\* One foreground run. A single changed bit abstracts an observed change to
\* the selection, saved launch, overlay, or published files before dispatch.
VARIABLES copy, usage, notice, routes, request, managed, lock, foreign, refs, phase, effect, file, probe, current, cancelled, starts, skip, result
localState == <<copy, usage, notice, routes>>
vars == <<localState, request, managed, lock, foreign, refs, phase, effect, file, probe, current, cancelled, starts, skip, result>>
Rows == {"running", "other", "stopped", "array", "empty", "failed"}
Init ==
    /\ copy \in {"base","explicit","linked"} /\ usage = "none" /\ notice = "none" /\ routes = "none"
    /\ request \in {"ordinary", "mismatch", "unsupported"}
    /\ managed \in BOOLEAN /\ lock = "none" /\ foreign = FALSE /\ refs = "none"
    /\ phase = "select" /\ effect = FALSE /\ file = "none"
    /\ probe = "none" /\ current = TRUE /\ cancelled = "none"
    /\ starts = 0 /\ skip = FALSE /\ result = "none"

Select ==
    /\ phase = "select"
    /\ IF request = "unsupported" /\ Fault # "early"
       THEN /\ phase' = "done" /\ result' = "transfer" /\ effect' = FALSE
       ELSE /\ phase' = IF managed /\ Fault = "before" THEN "acquire"
                         ELSE IF copy = "base" THEN "publish" ELSE "usage"
            /\ result' = "none" /\ effect' = TRUE
    /\ UNCHANGED <<localState, request, managed, lock, foreign, refs, file, probe, current, cancelled, starts, skip>>

\* The linked worktree notice goes to stderr. A best-effort local usage
\* update can warn, but neither result authorizes replay or a registry edit.
Record ==
    /\ phase = "usage"
    /\ notice' = IF copy = "linked" THEN (IF Fault = "channel" THEN "stdout" ELSE "stderr") ELSE "none"
    /\ IF Fault = "tracked" THEN usage' = "registry" ELSE usage' \in {"local","warning"}
    /\ current' \in BOOLEAN
    /\ IF Fault = "usageReplay" /\ usage' = "warning"
       THEN /\ phase' = "done" /\ result' = "transfer"
       ELSE IF current' \/ Fault = "retarget"
            THEN /\ phase' = "routes" /\ result' = "none"
            ELSE /\ phase' = "done" /\ result' = "error"
    /\ UNCHANGED <<copy, routes, request, managed, lock, foreign, refs, effect, file, probe, cancelled, starts, skip>>

\* A branch with sites must get only its own labels. An unrouted branch
\* has no label file. A failed installation cannot reach metadata or Docker.
Routes ==
    /\ phase = "routes"
    /\ IF Fault = "shared" THEN routes' = "base" ELSE routes' \in {"qualified","unrouted","failed"}
    /\ IF routes' = "failed" /\ Fault # "labels"
       THEN /\ phase' = "done" /\ result' = "error"
       ELSE /\ phase' = "publish" /\ result' = "none"
    /\ UNCHANGED <<copy, usage, notice, request, managed, lock, foreign, refs, effect, file, probe, current, cancelled, starts, skip>>

\* Even an unsuccessful, best-effort Git update is an effect. A metadata
\* failure before docker terminates the command without a second owner.
Publish ==
    /\ phase = "publish" /\ file' \in {"failed", "ready"}
    /\ IF file' = "failed" /\ Fault # "partial"
       THEN /\ phase' = "done" /\ result' = IF Fault = "fallback" THEN "transfer" ELSE "error"
       ELSE /\ phase' = IF managed /\ Fault # "bypass" THEN "acquire" ELSE "probe"
            /\ result' = "none"
    /\ UNCHANGED <<localState, request, managed, lock, foreign, refs, effect, probe, current, cancelled, starts, skip>>

\* A pre-existing claim is unsupported at selection. One can still arrive
\* after we have committed to the request. Never transfer after that point.
Acquire ==
    /\ phase = "acquire" /\ foreign' \in BOOLEAN
    /\ IF foreign'
       THEN /\ lock' = "other" /\ phase' = "done"
            /\ result' = IF Fault = "busyReplay" THEN "transfer" ELSE "error"
       ELSE /\ lock' = "held" /\ phase' = "write" /\ result' = "none"
    /\ UNCHANGED <<localState, request, managed, refs, effect, file, probe, current, cancelled, starts, skip>>

\* The held receipt can be replaced. Only its owner may publish a reference
\* file or remove that receipt. Release precedes either Compose invocation.
Install ==
    /\ phase = "write" /\ lock = "held" /\ foreign' \in BOOLEAN
    /\ IF foreign'
       THEN /\ lock' = IF Fault = "unlink" THEN "released" ELSE "other"
            /\ refs' = IF Fault = "staleWrite" THEN "ready" ELSE "none"
            /\ phase' = "done" /\ result' = "error"
       ELSE /\ IF Fault = "literal" THEN refs' = "literal" ELSE refs' \in {"ready", "failed"}
            /\ lock' = IF Fault = "retain" /\ refs' = "ready" THEN "held" ELSE "released"
            /\ IF refs' = "failed" /\ Fault # "ignore"
               THEN /\ phase' = "done" /\ result' = "error"
               ELSE /\ phase' = "probe" /\ result' = "none"
    /\ UNCHANGED <<localState, request, managed, effect, file, probe, current, cancelled, starts, skip>>

Check ==
    /\ phase = "probe"
    /\ IF request = "mismatch" /\ Fault # "mismatch"
       THEN probe' = "none"
       ELSE IF Fault = "omit" THEN probe' = "none" ELSE probe' \in Rows
    /\ phase' = "dispatch"
    /\ UNCHANGED <<localState, request, managed, lock, foreign, refs, effect, file, current, cancelled, starts, skip, result>>

\* Only a successful object row for the selected service in running state
\* justifies --no-deps. Failed or inconclusive probes still run normally.
Dispatch ==
    /\ phase = "dispatch" /\ current' \in BOOLEAN
    /\ IF (current' \/ Fault = "drift") /\ ~(Fault = "abortOnProbeFailure" /\ probe = "failed")
       THEN /\ starts' = 1 /\ phase' = "wait" /\ result' = "none"
            /\ skip' = ((probe = "running" /\ Fault # "force")
                      \/ (Fault = probe /\ probe \in Rows))
       ELSE /\ starts' = 0 /\ phase' = "done" /\ skip' = FALSE
            /\ result' = IF Fault = "driftReplay" THEN "transfer" ELSE "error"
    /\ UNCHANGED <<localState, request, managed, lock, foreign, refs, effect, file, probe, cancelled>>

Wait ==
    /\ phase = "wait" /\ phase' = "done"
    /\ result' \in {"success", "failure"}
    /\ starts' = IF Fault = "retry" /\ result' = "failure" THEN 2 ELSE starts
    /\ UNCHANGED <<localState, request, managed, lock, foreign, refs, effect, file, probe, current, cancelled, skip>>

Interrupt ==
    /\ phase \in {"usage", "routes", "publish", "acquire", "probe", "dispatch", "wait"}
    /\ cancelled' = phase /\ phase' = "done"
    /\ result' = IF Fault = "interrupt" THEN "transfer" ELSE "signal"
    /\ starts' = IF Fault = "late" /\ phase = "dispatch" /\ probe = "failed"
                 THEN 1 ELSE starts
    /\ UNCHANGED <<localState, request, managed, lock, foreign, refs, effect, file, probe, current, skip>>

Next == Select \/ Record \/ Routes \/ Publish \/ Acquire \/ Install \/ Check \/ Dispatch \/ Wait \/ Interrupt
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ copy \in {"base","explicit","linked"}
    /\ usage \in {"none","local","warning","registry"}
    /\ notice \in {"none","stdout","stderr"}
    /\ routes \in {"none","qualified","unrouted","failed","base"}
    /\ phase \in {"select","usage","routes","publish","acquire","write","probe","dispatch","wait","done"}
    /\ managed \in BOOLEAN /\ foreign \in BOOLEAN
    /\ lock \in {"none","held","released","other"}
    /\ refs \in {"none","ready","failed","literal"}
    /\ file \in {"none","failed","ready"} /\ effect \in BOOLEAN
    /\ probe \in Rows \cup {"none"} /\ starts \in 0..2
    /\ current \in BOOLEAN /\ cancelled \in {"none","usage","routes","publish","acquire","probe","dispatch","wait"} /\ skip \in BOOLEAN
    /\ result \in {"none","transfer","error","success","failure","signal"}
Admitted == effect => request # "unsupported"
LocalOnly == usage # "registry" /\ (copy = "base" => usage = "none")
Channel == notice # "stdout" /\ (usage # "none" => ((copy = "linked") = (notice = "stderr")))
Revalidated == phase \in {"routes", "publish"} => current
Qualified == copy # "base" /\ phase = "publish" =>
                usage \in {"local","warning"} /\ routes \in {"qualified","unrouted"}
Complete == phase \in {"probe","dispatch","wait"} => file = "ready"
Ordered == phase \in {"acquire","write"} => managed /\ file = "ready"
Preserve == foreign => lock = "other" /\ refs = "none"
ValueFree == refs # "literal"
Released == lock = "held" => phase = "write"
Delivery == managed /\ phase \in {"probe","dispatch","wait"} => refs = "ready" /\ lock = "released"
Ownership == result = "transfer" => ~effect
ProbeScope == phase = "dispatch" => ((request = "mismatch") = (probe = "none"))
Fresh == starts > 0 => current
Dependencies == starts > 0 => (skip = (probe = "running"))
Progress == result = "error" /\ current =>
              file = "failed" \/ routes = "failed" \/ (managed /\ (foreign \/ refs = "failed"))
Once == starts <= 1
Cancellation == cancelled \in {"usage","routes","publish","acquire","probe","dispatch"} => starts = 0
=============================================================================
