-------------------------- MODULE RestartInPlace --------------------------
\* HACK-3478: experimental in-place `hack restart` through the live graph
\* owner (`graph extend --restart-in-place`).
\*
\* The CLI selects the live run and sends one request. The owner loop handles
\* one request at a time (down, jobs, appends, refresh are serialized with it).
\* It validates (inputs, private-value digest, images, service set, states)
\* and either refuses with no effect, or journals `extending`, stops every
\* container without removing it, and resumes them in graph order. A failure
\* after the journal rolls back (services stopped, journal cleared) or, when
\* rollback is uncertain, keeps the journal for `hack down`.
\*
\* The CLI falls back to the full restart only before dispatch or on the
\* explicit refusal. A lost reply, a failure or a cancel never falls back.
\*
\* Constants (negative controls):
\*   LateRefusal: the owner may report any failure, even after effects, as the
\*                refusal (the error mapping is not bound to the effect point).
\*   JournalFirst: the journal is written before the stop. FALSE stops first.
EXTENDS Naturals, TLC
CONSTANTS LateRefusal, JournalFirst

VARIABLES
    cli,        \* restart frontend
    owner,      \* live owner loop
    containers, \* abstract state of every owned container
    journal,    \* receipt.extending for this request
    inputs,     \* current project inputs vs. those the owner runs
    validated,  \* inputs observed by the owner's validation
    reply,      \* reply on the request stream
    effects,    \* any durable write or engine mutation by this request
    owners,     \* live graph owners of this run
    fullStarted,\* the fallback full restart started a replacement
    downQueued  \* a concurrent `hack down` request waits on the owner loop

vars == <<cli, owner, containers, journal, inputs, validated, reply, effects,
          owners, fullStarted, downQueued>>

TypeOK ==
    /\ cli \in {"idle", "dispatched", "fallback", "done", "failed"}
    /\ owner \in {"serving", "stopping", "resuming", "rollingback", "down", "gone"}
    /\ containers \in {"running", "stopped", "removed"}
    /\ journal \in {"clear", "extending"}
    /\ inputs \in {"same", "changed"}
    /\ validated \in {"none", "same", "changed"}
    /\ reply \in {"none", "refused", "ok", "failed", "lost"}
    /\ effects \in BOOLEAN
    /\ owners \in 0..2
    /\ fullStarted \in BOOLEAN
    /\ downQueued \in {"no", "queued", "handled"}

Init ==
    /\ cli = "idle" /\ owner = "serving" /\ containers = "running"
    /\ journal = "clear" /\ inputs = "same" /\ validated = "none"
    /\ reply = "none" /\ effects = FALSE /\ owners = 1
    /\ fullStarted = FALSE /\ downQueued = "no"

\* A person edits config, env or secrets at any time.
ChangeInputs ==
    /\ inputs = "same" /\ inputs' = "changed"
    /\ UNCHANGED <<cli, owner, containers, journal, validated, reply, effects,
                   owners, fullStarted, downQueued>>

\* Selection failed before anything was sent: nothing changed.
SelectFails ==
    /\ cli = "idle" /\ cli' = "fallback"
    /\ UNCHANGED <<owner, containers, journal, inputs, validated, reply,
                   effects, owners, fullStarted, downQueued>>

Dispatch ==
    /\ cli = "idle" /\ owner = "serving" /\ cli' = "dispatched"
    /\ UNCHANGED <<owner, containers, journal, inputs, validated, reply,
                   effects, owners, fullStarted, downQueued>>

\* The owner takes the request only between requests (serialized loop).
Pending == cli = "dispatched" /\ reply = "none" /\ validated = "none"

Refuse ==
    /\ Pending /\ owner = "serving" /\ inputs = "changed"
    /\ validated' = "changed" /\ reply' = "refused"
    /\ UNCHANGED <<cli, owner, containers, journal, inputs, effects, owners,
                   fullStarted, downQueued>>

Accept ==
    /\ Pending /\ owner = "serving" /\ inputs = "same"
    /\ validated' = "same" /\ effects' = TRUE /\ owner' = "stopping"
    /\ journal' = IF JournalFirst THEN "extending" ELSE "clear"
    /\ UNCHANGED <<cli, containers, inputs, reply, owners, fullStarted,
                   downQueued>>

StopDone ==
    /\ owner = "stopping" /\ containers' = "stopped" /\ owner' = "resuming"
    /\ UNCHANGED <<cli, journal, inputs, validated, reply, effects, owners,
                   fullStarted, downQueued>>

\* Only without JournalFirst: the journal is written after the stop.
LateJournal ==
    /\ ~JournalFirst /\ owner = "resuming" /\ journal = "clear"
    /\ journal' = "extending"
    /\ UNCHANGED <<cli, owner, containers, inputs, validated, reply, effects,
                   owners, fullStarted, downQueued>>

StopFails ==
    /\ owner = "stopping" /\ owner' = "rollingback"
    /\ UNCHANGED <<cli, containers, journal, inputs, validated, reply, effects,
                   owners, fullStarted, downQueued>>

ResumeDone ==
    /\ owner = "resuming" /\ journal = "extending" /\ containers' = "running" /\ journal' = "clear"
    /\ owner' = "serving" /\ reply' = "ok"
    /\ UNCHANGED <<cli, inputs, validated, effects, owners, fullStarted,
                   downQueued>>

ResumeFails ==
    /\ owner = "resuming" /\ owner' = "rollingback"
    /\ UNCHANGED <<cli, containers, journal, inputs, validated, reply, effects,
                   owners, fullStarted, downQueued>>

\* A settled rollback stops what it resumed and clears the journal; an
\* uncertain one keeps the journal for `hack down`. Either way: failed.
RollbackSettled ==
    /\ owner = "rollingback" /\ containers' = "stopped" /\ journal' = "clear"
    /\ owner' = "serving"
    /\ reply' = IF LateRefusal THEN "refused" ELSE "failed"
    /\ UNCHANGED <<cli, inputs, validated, effects, owners, fullStarted,
                   downQueued>>

RollbackUncertain ==
    /\ owner = "rollingback" /\ owner' = "serving"
    /\ reply' = IF LateRefusal THEN "refused" ELSE "failed"
    /\ UNCHANGED <<cli, containers, journal, inputs, validated, effects, owners,
                   fullStarted, downQueued>>

\* The reply may be lost after the owner acted (the CLI was killed, a
\* transport error). The owner's effects stand.
LoseReply ==
    /\ cli = "dispatched" /\ reply \in {"none", "ok", "failed"}
    /\ reply' = "lost"
    /\ UNCHANGED <<cli, owner, containers, journal, inputs, validated, effects,
                   owners, fullStarted, downQueued>>

Receive ==
    /\ cli = "dispatched" /\ reply # "none"
    /\ cli' = CASE reply = "refused" -> "fallback"
                [] reply = "ok" -> "done"
                [] OTHER -> "failed"
    /\ UNCHANGED <<owner, containers, journal, inputs, validated, reply,
                   effects, owners, fullStarted, downQueued>>

\* The fallback is today's restart: it stops the old owner (which retires)
\* before it starts a replacement. Modeled as one step that requires a
\* serving owner; it never runs beside an owner that is mid-request.
FullRestart ==
    /\ cli = "fallback" /\ ~fullStarted /\ owner = "serving"
    /\ fullStarted' = TRUE /\ containers' = "running" /\ journal' = "clear"
    /\ owners' = owners
    /\ UNCHANGED <<cli, owner, inputs, validated, reply, effects, downQueued>>

\* A concurrent `hack down` request: handled by the owner loop only between
\* requests, then the owner retires.
QueueDown ==
    /\ downQueued = "no" /\ downQueued' = "queued"
    /\ UNCHANGED <<cli, owner, containers, journal, inputs, validated, reply,
                   effects, owners, fullStarted>>

HandleDown ==
    /\ downQueued = "queued" /\ owner = "serving"
    /\ downQueued' = "handled" /\ owner' = "gone" /\ owners' = 0
    /\ containers' = "removed" /\ journal' = "clear"
    /\ UNCHANGED <<cli, inputs, validated, reply, effects, fullStarted>>

Next ==
    \/ ChangeInputs \/ SelectFails \/ Dispatch \/ Refuse \/ Accept
    \/ StopDone \/ LateJournal \/ StopFails \/ ResumeDone \/ ResumeFails
    \/ RollbackSettled \/ RollbackUncertain \/ LoseReply \/ Receive
    \/ FullRestart \/ QueueDown \/ HandleDown

Spec == Init /\ [][Next]_vars

\* The fallback runs only when this request changed nothing.
FallbackOnlyWithoutEffects == cli = "fallback" => ~effects

\* A restart applied in place validated unchanged inputs.
AppliedOnlyUnchanged == reply = "ok" => validated = "same"

\* Containers are never down under the owner without the journal that lets
\* `hack down` and status see an incomplete request.
StoppedWindowJournaled ==
    (owner \in {"stopping", "resuming", "rollingback"} /\ containers = "stopped")
        => journal = "extending"

\* No second owner: in-place never starts one, and the fallback replaces the
\* old owner only through the full restart's own stop.
SingleOwner == owners <= 1

\* A concurrent down is handled only between requests.
DownSerialized == downQueued = "handled" => owner = "gone"

\* The full restart never starts while the owner is inside this request.
NoFullRestartMidRequest ==
    fullStarted => owner \notin {"stopping", "resuming", "rollingback"}
=============================================================================
