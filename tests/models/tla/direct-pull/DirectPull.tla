---------------------------- MODULE DirectPull ----------------------------
CONSTANT Fault
VARIABLES pc, original, attempt, owner, verified, pending, published,
          at, chosen, valid, answer, crossed

writer == <<pc, original, attempt, owner, verified, pending, published>>
reader == <<at, chosen, valid, answer, crossed>>
vars == <<writer, reader>>

Before == {"check", "write", "pending", "failed"}
After == {"visible", "success", "unknown"}
Pins == {"none", "old", "first", "retry"}

\* One admitted tag and platform. A forced host refresh holds the tag
\* lock. The reader is independent and begins at any point in the pull.
Init ==
    /\ original \in {"none", "old"} /\ published = original
    /\ pc = "check" /\ attempt = "first" /\ owner = TRUE
    /\ verified = FALSE /\ pending = "none"
    /\ at = "unread" /\ chosen = "none" /\ valid = FALSE
    /\ answer = "waiting" /\ crossed = FALSE

\* A verified archive alone cannot make a host-only pull successful.
Check ==
    /\ pc = "check"
    /\ verified' = (Fault # "unverified")
    /\ pc' = IF Fault = "omit" THEN "success" ELSE "write"
    /\ UNCHANGED <<original, attempt, owner, pending, published, reader>>

\* Discard a prior private pending file under the new writer's lock.
Write ==
    /\ pc = "write" /\ owner
    /\ pending' = IF Fault = "stale" /\ pending # "none" THEN pending ELSE attempt
    /\ pc' = "pending"
    /\ UNCHANGED <<original, attempt, owner, verified, published, reader>>

ReplaceLock ==
    /\ pc = "pending" /\ owner /\ owner' = FALSE
    /\ UNCHANGED <<pc, original, attempt, verified, pending, published, reader>>

\* Collapse the final lock check and atomic rename into a single step.
Publish ==
    /\ pc = "pending" /\ (owner \/ Fault = "lock")
    /\ published' = pending /\ pending' = "none" /\ pc' = "visible"
    /\ UNCHANGED <<original, attempt, owner, verified, reader>>

\* A sync error or a lost response can follow a visible rename.
Finish ==
    /\ pc = "visible" /\ pc' \in {"success", "unknown"}
    /\ published' = IF Fault = "rollback" /\ pc' = "unknown" THEN original ELSE published
    /\ UNCHANGED <<original, attempt, owner, verified, pending, reader>>

Fail ==
    /\ pc \in {"check", "write", "pending"} /\ pc' = "failed"
    /\ published' = IF Fault = "erase" THEN "none" ELSE published
    /\ UNCHANGED <<original, attempt, owner, verified, pending, reader>>

\* Retry one interrupted write with a different registry answer.
Retry ==
    /\ pc = "failed" /\ owner /\ attempt = "first" /\ pending = "first"
    /\ pc' = "check" /\ attempt' = "retry" /\ verified' = FALSE
    /\ UNCHANGED <<original, owner, pending, published, reader>>

\* The selection is a snapshot. Reading the archive can take place
\* later, after another process has finished downloading a new image.
Select ==
    /\ at = "unread" /\ at' = pc
    /\ chosen' = IF Fault = "pending" /\ pending # "none" THEN pending ELSE published
    /\ UNCHANGED <<writer, valid, answer, crossed>>

Replay ==
    /\ at # "unread" /\ answer = "waiting"
    /\ valid' \in IF chosen = "none" THEN {FALSE} ELSE BOOLEAN
    /\ crossed' = (chosen # published)
    /\ answer' = IF valid' \/ (Fault = "archive" /\ chosen # "none")
                 THEN (IF Fault = "rebind" THEN published ELSE chosen) ELSE "miss"
    /\ UNCHANGED <<writer, at, chosen>>

Next == Check \/ Write \/ ReplaceLock \/ Publish \/ Finish \/ Fail \/ Retry
        \/ Select \/ Replay
        \/ (pc \in {"success", "unknown", "failed"} /\ answer # "waiting" /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars

Preserve ==
    /\ pc \in Before \cup After /\ at \in Before \cup After \cup {"unread"}
    /\ original \in {"none", "old"} /\ attempt \in {"first", "retry"}
    /\ owner \in BOOLEAN /\ verified \in BOOLEAN /\ valid \in BOOLEAN /\ crossed \in BOOLEAN
    /\ pending \in Pins /\ published \in Pins /\ chosen \in Pins
    /\ answer \in Pins \cup {"miss", "waiting"}
    /\ (pc \in Before => published = original)
    /\ (pc \in After => owner /\ verified /\ published = attempt /\ pending = "none")
    /\ (at \in Before => chosen = original)
    /\ (at \in After => chosen = published)
    /\ (answer # "waiting" => answer = IF valid THEN chosen ELSE "miss")

Cold == ~(original = "none" /\ at = "success" /\ answer = "first")
Interrupted == ~(at = "failed" /\ pc = "failed" /\ pending = "first" /\ answer = "old")
Retried == ~(at = "success" /\ answer = "retry")
Lost == ~(at = "unknown" /\ answer = "first")
Earlier == ~(pc = "success" /\ crossed /\ answer = "old")
=============================================================================
