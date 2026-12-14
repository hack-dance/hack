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
\* The original frontend keeps watching service exits throughout.
\*
\* Constants (negative controls):
\*   LateRefusal: the owner may report a failure after effects as the refusal.
\*   JournalFirst: the journal is written before the stop. FALSE stops first.
\*   SettledCheck: the exit monitor ignores an observation that is not settled
\*                (a journal is open or the receipt changed during its reads).
\*                FALSE lets it act on the restart's own stopped window.
\*   EarlyReplacement: the fallback starts its replacement owner before the
\*                old one retired.
\*   SettleFirst: after a settled rollback the CLI stops the run the ordinary
\*                way before it reports and names `hack up`. FALSE reports at
\*                once, while the original frontend may still be stopping it.
EXTENDS Naturals, TLC
CONSTANTS LateRefusal, JournalFirst, SettledCheck, EarlyReplacement, SettleFirst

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
    downQueued, \* a concurrent `hack down` request waits on the owner loop
    verdict     \* the original frontend exit monitor's all-stopped verdict

vars == <<cli, owner, containers, journal, inputs, validated, reply, effects,
          owners, fullStarted, downQueued, verdict>>

TypeOK ==
    /\ cli \in {"idle", "dispatched", "fallback", "done", "settling", "failed"}
    /\ owner \in {"serving", "stopping", "resuming", "rollingback", "gone"}
    /\ containers \in {"running", "stopped", "removed"}
    /\ journal \in {"clear", "extending"}
    /\ inputs \in {"same", "changed"}
    /\ validated \in {"none", "same", "changed"}
    /\ reply \in {"none", "refused", "ok", "rolledback", "failed", "lost"}
    /\ effects \in BOOLEAN
    /\ owners \in 0..2
    /\ fullStarted \in BOOLEAN
    /\ downQueued \in {"no", "queued", "handled"}
    /\ verdict \in {"none", "genuine", "midrequest"}

Init ==
    /\ cli = "idle" /\ owner = "serving" /\ containers = "running"
    /\ journal = "clear" /\ inputs = "same" /\ validated = "none"
    /\ reply = "none" /\ effects = FALSE /\ owners = 1
    /\ fullStarted = FALSE /\ downQueued = "no" /\ verdict = "none"

\* A person edits config, env or secrets at any time.
ChangeInputs ==
    /\ inputs = "same" /\ inputs' = "changed"
    /\ UNCHANGED <<cli, owner, containers, journal, validated, reply, effects,
                   owners, fullStarted, downQueued, verdict>>

\* Selection failed before anything was sent: nothing changed.
SelectFails ==
    /\ cli = "idle" /\ cli' = "fallback"
    /\ UNCHANGED <<owner, containers, journal, inputs, validated, reply,
                   effects, owners, fullStarted, downQueued, verdict>>

Dispatch ==
    /\ cli = "idle" /\ owner = "serving" /\ cli' = "dispatched"
    /\ UNCHANGED <<owner, containers, journal, inputs, validated, reply,
                   effects, owners, fullStarted, downQueued, verdict>>

\* The owner takes the request only between requests (serialized loop).
Pending == cli = "dispatched" /\ reply = "none" /\ validated = "none"

Refuse ==
    /\ Pending /\ owner = "serving" /\ inputs = "changed"
    /\ validated' = "changed" /\ reply' = "refused"
    /\ UNCHANGED <<cli, owner, containers, journal, inputs, effects, owners,
                   fullStarted, downQueued, verdict>>

Accept ==
    /\ Pending /\ owner = "serving" /\ inputs = "same"
    /\ validated' = "same" /\ effects' = TRUE /\ owner' = "stopping"
    /\ journal' = IF JournalFirst THEN "extending" ELSE "clear"
    /\ UNCHANGED <<cli, containers, inputs, reply, owners, fullStarted,
                   downQueued, verdict>>

StopDone ==
    /\ owner = "stopping" /\ containers' = "stopped" /\ owner' = "resuming"
    /\ UNCHANGED <<cli, journal, inputs, validated, reply, effects, owners,
                   fullStarted, downQueued, verdict>>

\* Only without JournalFirst: the journal is written after the stop.
LateJournal ==
    /\ ~JournalFirst /\ owner = "resuming" /\ journal = "clear"
    /\ journal' = "extending"
    /\ UNCHANGED <<cli, owner, containers, inputs, validated, reply, effects,
                   owners, fullStarted, downQueued, verdict>>

StopFails ==
    /\ owner = "stopping" /\ owner' = "rollingback"
    /\ UNCHANGED <<cli, containers, journal, inputs, validated, reply, effects,
                   owners, fullStarted, downQueued, verdict>>

ResumeDone ==
    /\ owner = "resuming" /\ journal = "extending" /\ containers' = "running"
    /\ journal' = "clear" /\ owner' = "serving"
    /\ reply' = IF reply = "lost" THEN "lost" ELSE "ok"
    /\ UNCHANGED <<cli, inputs, validated, effects, owners, fullStarted,
                   downQueued, verdict>>

ResumeFails ==
    /\ owner = "resuming" /\ owner' = "rollingback"
    /\ UNCHANGED <<cli, containers, journal, inputs, validated, reply, effects,
                   owners, fullStarted, downQueued, verdict>>

\* A settled rollback stops what it resumed and clears the journal; an
\* uncertain one keeps the journal for `hack down`. Either way: failed.
RollbackSettled ==
    /\ owner = "rollingback" /\ containers' = "stopped" /\ journal' = "clear"
    /\ owner' = "serving"
    /\ reply' = CASE reply = "lost" -> "lost"
                 [] LateRefusal -> "refused"
                 [] OTHER -> "rolledback"
    /\ UNCHANGED <<cli, inputs, validated, effects, owners, fullStarted,
                   downQueued, verdict>>

RollbackUncertain ==
    /\ owner = "rollingback" /\ owner' = "serving"
    /\ reply' = CASE reply = "lost" -> "lost"
                 [] LateRefusal -> "refused"
                 [] OTHER -> "failed"
    /\ UNCHANGED <<cli, containers, journal, inputs, validated, effects, owners,
                   fullStarted, downQueued, verdict>>

\* The reply may be lost after the owner acted (the CLI was killed, a
\* transport error). The owner's effects stand; a later owner outcome never
\* reaches this CLI, which reports an unconfirmed outcome.
LoseReply ==
    /\ cli = "dispatched" /\ reply \in {"none", "ok", "rolledback", "failed"}
    /\ reply' = "lost"
    /\ UNCHANGED <<cli, owner, containers, journal, inputs, validated, effects,
                   owners, fullStarted, downQueued, verdict>>

Receive ==
    /\ cli = "dispatched" /\ reply # "none"
    /\ cli' = CASE reply = "refused" -> "fallback"
                [] reply = "ok" -> "done"
                [] reply = "rolledback" /\ SettleFirst -> "settling"
                [] OTHER -> "failed"
    /\ UNCHANGED <<owner, containers, journal, inputs, validated, reply,
                   effects, owners, fullStarted, downQueued, verdict>>

\* After a settled rollback the CLI stops the run the ordinary way (its down
\* is one more request the owner loop serializes), waits for its frontend,
\* and only then reports and names `hack up`.
Settle ==
    /\ cli = "settling" /\ owner = "serving"
    /\ cli' = "failed" /\ owner' = "gone" /\ owners' = owners - 1
    /\ containers' = "removed" /\ journal' = "clear"
    /\ UNCHANGED <<inputs, validated, reply, effects, fullStarted, downQueued,
                   verdict>>

\* The fallback is today's restart: its down stops the old owner, which
\* retires (a request the owner loop takes only between requests), and only
\* then does it start a replacement.
FullStop ==
    /\ cli = "fallback" /\ ~fullStarted /\ owner = "serving"
    /\ owner' = "gone" /\ owners' = owners - 1 /\ containers' = "removed"
    /\ journal' = "clear"
    /\ UNCHANGED <<cli, inputs, validated, reply, effects, fullStarted,
                   downQueued, verdict>>

FullStart ==
    /\ cli = "fallback" /\ ~fullStarted
    /\ (owner = "gone" \/ EarlyReplacement)
    /\ fullStarted' = TRUE /\ owners' = owners + 1
    /\ owner' = "serving" /\ containers' = "running" /\ journal' = "clear"
    /\ UNCHANGED <<cli, inputs, validated, reply, effects, downQueued, verdict>>

\* The original frontend's exit monitor ends the run when every service is
\* observed stopped. A settled observation sees only a serving owner with no
\* open journal, so its verdict means a genuine stop.
MonitorVerdict ==
    /\ verdict = "none" /\ containers = "stopped"
    /\ (~SettledCheck \/ (owner = "serving" /\ journal = "clear"))
    /\ verdict' = IF owner = "serving" /\ journal = "clear"
                  THEN "genuine" ELSE "midrequest"
    /\ UNCHANGED <<cli, owner, containers, journal, inputs, validated, reply,
                   effects, owners, fullStarted, downQueued>>

\* A concurrent `hack down` request: handled by the owner loop only between
\* requests, then the owner retires.
QueueDown ==
    /\ downQueued = "no" /\ downQueued' = "queued"
    /\ UNCHANGED <<cli, owner, containers, journal, inputs, validated, reply,
                   effects, owners, fullStarted, verdict>>

HandleDown ==
    /\ downQueued = "queued" /\ owner = "serving"
    /\ downQueued' = "handled" /\ owner' = "gone" /\ owners' = 0
    /\ containers' = "removed" /\ journal' = "clear"
    /\ UNCHANGED <<cli, inputs, validated, reply, effects, fullStarted, verdict>>

Next ==
    \/ ChangeInputs \/ SelectFails \/ Dispatch \/ Refuse \/ Accept
    \/ StopDone \/ LateJournal \/ StopFails \/ ResumeDone \/ ResumeFails
    \/ RollbackSettled \/ RollbackUncertain \/ LoseReply \/ Receive \/ Settle
    \/ FullStop \/ FullStart \/ MonitorVerdict \/ QueueDown \/ HandleDown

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

\* No second owner: in-place never starts one, and the fallback starts its
\* replacement only after the old owner retired.
SingleOwner == owners <= 1

\* `hack up` is named after a rolled-back restart only once the run stopped.
AdvertiseAfterStop == (cli = "failed" /\ reply = "rolledback") => owner = "gone"

\* The exit monitor never ends the run because of the restart's own stop.
NoVerdictMidRequest == verdict # "midrequest"

\* A concurrent down is handled only between requests.
DownSerialized == downQueued = "handled" => owner # "stopping"

\* The full restart never starts while the owner is inside this request.
NoFullRestartMidRequest ==
    fullStarted => owner \notin {"stopping", "resuming", "rollingback"}
=============================================================================
