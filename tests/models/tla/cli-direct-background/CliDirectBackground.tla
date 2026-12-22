---------------------- MODULE CliDirectBackground ----------------------
EXTENDS Naturals
CONSTANT Fault
\* One accepted journal entry and at most one retry of its request key.
\* "changed" includes an identical replacement of the saved run record.
VARIABLES phase, pin, frame, cancel, sends, guest, ack, outcome, held, retried
VARIABLES publication, reused
command == <<phase, pin, frame, cancel, sends, guest, ack, outcome, held, retried>>
vars == <<command, publication, reused>>
Frames == {"exact", "short", "extra"}
Exits == {"zero", "nonzero"}
Outcomes == {"pending", "cancelled", "unknown", "succeeded", "failed"}

Init ==
    /\ publication = "staged" /\ reused = FALSE
    /\ phase = "accepted" /\ pin = "original" /\ frame \in Frames
    /\ cancel = FALSE /\ sends = 0 /\ guest = "none" /\ ack = FALSE
    /\ outcome = "pending" /\ held = TRUE /\ retried = FALSE

\* The supervisor can observe cancellation before handing off. Later
\* cancellation can race execution, including the exit acknowledgement.
Stop ==
    /\ phase \in {"accepted", "running", "reply"} /\ ~cancel
    /\ cancel' = TRUE
    /\ UNCHANGED <<phase, pin, frame, sends, guest, ack, outcome, held, retried>>

Change ==
    /\ phase \in {"accepted", "child"} /\ pin = "original"
    /\ pin' = "changed"
    /\ UNCHANGED <<phase, frame, cancel, sends, guest, ack, outcome, held, retried>>

Spawn ==
    /\ publication \in {"ready", "alias"}
    /\ phase = "accepted"
    /\ phase' = IF cancel THEN "ended" ELSE "child"
    /\ outcome' = IF cancel THEN "cancelled" ELSE "pending"
    /\ held' = ~cancel
    /\ UNCHANGED <<pin, frame, cancel, sends, guest, ack, retried>>

Submit ==
    /\ phase = "child"
    /\ LET allow == /\ (pin = "original" \/ Fault = "retarget")
                     /\ (frame = "exact" \/ Fault = "forward")
                     /\ Fault # "omit"
       IN /\ phase' = IF allow THEN "running" ELSE "reply"
          /\ sends' = IF allow THEN 1 ELSE 0
    /\ UNCHANGED <<pin, frame, cancel, guest, ack, outcome, held, retried>>

GuestResult ==
    /\ phase = "running"
    /\ phase' = "reply"
    /\ guest' \in Exits \cup {"lost"}
    /\ ack' \in (IF guest' \in Exits THEN BOOLEAN ELSE {FALSE})
    /\ UNCHANGED <<pin, frame, cancel, sends, outcome, held, retried>>

Finish ==
    /\ phase = "reply"
    /\ phase' = "ended"
    /\ outcome' = CASE cancel -> "cancelled"
                       [] ack /\ guest = "zero" -> "succeeded"
                       [] ack -> "failed"
                       [] guest = "zero" /\ Fault = "assume" -> "succeeded"
                       [] OTHER -> "unknown"
    /\ held' = CASE cancel -> Fault # "cancel"
                   [] ack -> Fault = "keep"
                   [] OTHER -> Fault # "forget"
    /\ UNCHANGED <<pin, frame, cancel, sends, guest, ack, retried>>

\* The claim is staged under the store lock. A concurrent lookup cannot
\* consume a staging file. A hard link followed by unlink exposes both names.
Publish ==
    /\ publication \in {"staged", "both"}
    /\ publication' = IF Fault = "link" /\ publication = "staged"
                         THEN "both" ELSE "ready"
    /\ UNCHANGED <<command, reused>>

\* An unrelated second name can appear before the retry reads the claim.
Alias ==
    /\ ~retried /\ publication = "ready"
    /\ publication' = "alias"
    /\ UNCHANGED <<command, reused>>

Retry ==
    /\ publication # "staged"
    /\ reused' = (publication = "ready" \/ Fault = "trust")
    /\ UNCHANGED publication
    /\ ~retried /\ retried' = TRUE
    /\ sends' = IF Fault = "retry" /\ sends = 1 THEN 2 ELSE sends
    /\ UNCHANGED <<phase, pin, frame, cancel, guest, ack, outcome, held>>

Next ==
    \/ /\ (Stop \/ Change \/ Spawn \/ Submit \/ GuestResult \/ Finish)
       /\ UNCHANGED <<publication, reused>>
    \/ Publish \/ Alias \/ Retry
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ publication \in {"staged", "both", "ready", "alias"} /\ reused \in BOOLEAN
    /\ phase \in {"accepted", "child", "running", "reply", "ended"}
    /\ pin \in {"original", "changed"} /\ frame \in Frames
    /\ sends \in 0..2 /\ guest \in Exits \cup {"none", "lost"} /\ outcome \in Outcomes
    /\ cancel \in BOOLEAN /\ ack \in BOOLEAN /\ held \in BOOLEAN /\ retried \in BOOLEAN
OriginalRun == sends > 0 => pin = "original"
PrivateInput == sends > 0 => frame = "exact"
VisibleClaim == retried /\ publication # "alias" => reused
RejectAlias == publication = "alias" => ~reused
NoReplay == sends <= 1
CanRun == phase = "reply" /\ pin = "original" /\ frame = "exact" => sends > 0
SuccessNeedsAck == outcome = "succeeded" => ack /\ guest = "zero" /\ ~cancel
RetainUncertain == phase = "ended" /\ sends > 0 /\ (~ack \/ cancel) => held
ReleaseKnown == phase = "ended" /\ ack /\ ~cancel => ~held
NoDeadEnd == phase = "ended" \/ ENABLED (Publish \/ Spawn \/ Submit \/ GuestResult \/ Finish)
==========================================================================
