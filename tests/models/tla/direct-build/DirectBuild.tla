--------------------------- MODULE DirectBuild ---------------------------
EXTENDS Naturals
CONSTANT Fault
VARIABLES pc, owner, verdict, cache, worker, result, imported, published,
          retry, changed, checks
vars == <<pc, owner, verdict, cache, worker, result, imported, published,
          retry, changed, checks>>

\* One project and one distinct build. An idle or live checkout already
\* owns its engine. "unknown" includes a stale Compose inventory.
Init == /\ pc = "check"
        /\ owner \in {"fresh", "idle", "live"}
        /\ verdict \in {"yes", "no", "unknown"}
        /\ cache = "unknown" /\ worker = "none" /\ result = "none"
        /\ imported = FALSE /\ published = FALSE /\ retry = FALSE
        /\ changed = "none" /\ checks = 0

Select ==
    /\ pc = "check"
    /\ pc' = CASE verdict = "yes" -> "lookup"
               [] (owner = "fresh" \/ Fault = "retained")
                  /\ (verdict = "no" \/ Fault = "unknown") -> "pool"
               [] OTHER -> "refused"
    /\ UNCHANGED <<owner, verdict, cache, worker, result, imported, published,
                   retry, changed, checks>>

\* "stale" includes a changed source key or explicit rebuild. A changed
\* base is only observed on a cold lookup. "missing" means that a valid
\* build receipt has lost its projection, index record or disk.
Lookup ==
    /\ pc = "lookup"
    /\ cache' \in (IF owner = "live" THEN {"hit", "missing", "invalid", "stale"}
                   ELSE {"hit", "missing", "invalid", "stale", "base", "empty"})
    /\ pc' = "choose"
    /\ UNCHANGED <<owner, verdict, worker, result, imported, published,
                   retry, changed, checks>>

Choose ==
    /\ pc = "choose"
    /\ pc' = CASE cache = "hit" \/ (cache = "base" /\ Fault = "base")
                             \/ (cache = "missing" /\ Fault = "missing") -> "verify"
               [] (owner = "live" /\ Fault # "live")
                  \/ (cache = "invalid" /\ Fault # "invalid") -> "refused"
               [] OTHER -> "boot"
    /\ UNCHANGED <<owner, verdict, cache, worker, result, imported, published,
                   retry, changed, checks>>

Boot == /\ pc = "boot" /\ pc' = "solve" /\ worker' = "running"
        /\ UNCHANGED <<owner, verdict, cache, result, imported, published,
                       retry, changed, checks>>

\* The two observations are independent. A guest exit alone does not
\* establish completion, nor does finding a file establish guest exit.
Solve == /\ pc = "solve" /\ pc' = "inspect"
         /\ worker' \in {"stopped", "unconfirmed"}
         /\ result' \in {"ok", "incomplete", "config", "manifest", "projection"}
         /\ UNCHANGED <<owner, verdict, cache, imported, published, retry,
                        changed, checks>>

Inspect ==
    LET accept == (worker = "stopped" \/ Fault = "exit")
                  /\ (result = "ok" \/ result = Fault)
    IN /\ pc = "inspect"
       /\ pc' = IF accept THEN "import" ELSE "refused"
       /\ imported' = accept
       /\ UNCHANGED <<owner, verdict, cache, worker, result, published,
                      retry, changed, checks>>

\* If the new import still lacks a matching build receipt, the retry
\* must solve again. Repairing the very same disk can instead restore
\* a hit for an existing receipt, covered by Restore below.
Interrupt == /\ pc = "import" /\ ~retry
             /\ pc' = IF Fault = "orphan" THEN "verify" ELSE "boot"
             /\ retry' = TRUE /\ worker' = "none" /\ result' = "none"
             /\ imported' = FALSE
             /\ UNCHANGED <<owner, verdict, cache, published, changed, checks>>
Restore == /\ pc = "import" /\ ~retry /\ cache = "missing"
           /\ worker = "stopped" /\ result = "ok"
           /\ retry' = TRUE /\ cache' = "hit" /\ pc' = "choose"
           /\ worker' = "none" /\ result' = "none" /\ imported' = FALSE
           /\ UNCHANGED <<owner, verdict, published, changed, checks>>
Publish == /\ pc = "import" /\ pc' = "verify" /\ published' = TRUE
           /\ UNCHANGED <<owner, verdict, cache, worker, result, imported,
                          retry, changed, checks>>

\* An otherwise good selection can change before the stack action.
\* Disk verification precedes the final source and launch checks.
Verify == /\ pc = "verify" /\ pc' = "disk"
          /\ changed' \in (IF owner = "live" THEN {"none", "disk", "source", "execution"}
                            ELSE {"none", "disk", "source"})
          /\ UNCHANGED <<owner, verdict, cache, worker, result, imported,
                         published, retry, checks>>
Disk == /\ pc = "disk"
        /\ pc' = IF changed \in {"disk", "execution"} /\ Fault # changed
                 THEN "refused" ELSE "source"
        /\ checks' = 1
        /\ UNCHANGED <<owner, verdict, cache, worker, result, imported,
                       published, retry, changed>>
Source == /\ pc = "source"
          /\ pc' = IF changed = "source" /\ Fault # "source" THEN "refused" ELSE "launch"
          /\ checks' = 2
          /\ UNCHANGED <<owner, verdict, cache, worker, result, imported,
                         published, retry, changed>>

Next == Select \/ Lookup \/ Choose \/ Boot \/ Solve \/ Inspect \/ Interrupt
        \/ Restore \/ Publish \/ Verify \/ Disk \/ Source
        \/ (pc \in {"pool", "refused", "launch"} /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars

Preserve ==
    /\ (pc = "pool" => owner = "fresh" /\ verdict = "no")
    /\ (worker # "none" => owner # "live" /\ cache # "invalid")
    /\ (imported => worker = "stopped" /\ result = "ok")
    /\ (published => imported)
    /\ (pc = "verify" => cache = "hit" \/ published)
    /\ (pc = "launch" => checks = 2 /\ changed = "none"
                          /\ (cache = "hit" \/ published))
Repair == ~(pc = "launch" /\ owner = "idle" /\ cache = "missing" /\ retry /\ published)
Restored == ~(pc = "launch" /\ cache = "hit" /\ retry /\ ~published)
Restart == ~(pc = "launch" /\ owner = "live" /\ cache = "hit" /\ worker = "none")
Fallback == ~(pc = "pool" /\ owner = "fresh" /\ verdict = "no")
===============================================================================
