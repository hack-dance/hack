------------------------ MODULE CliAuthoredOwner ------------------------
EXTENDS Naturals
CONSTANT Fault

\* One fresh start, or one stopped generation followed by a replacement.
\* The event represents the first failure injected at the named boundary.
VARIABLES mode, event, phase, old, grant, boot, pins, intent, sends,
          ready, endpoint, report, retired, admission, signaled, lease
vars == <<mode,event,phase,old,grant,boot,pins,intent,sends,
          ready,endpoint,report,retired,admission,signaled,lease>>
StopFaults == {"noAck","stillPresent","changedBeforeStart"}
RouteEvents == {"routed","oldLease","changedCaddy","noLeaseRecord","differentOwner",
                "aliasFailed","lostLease","unconfirmedRemoval","lostRelease"}
PoolEvents == {"denied","releaseBlocked","imageReply","missingDenial",
               "invalidFrame","workerFailed","writerOpen","cancelRefusal"}
Events == PoolEvents \cup RouteEvents \cup {"ok","unsupported","lostGrant","busy","unsafeShare","exited",
           "invalidBoot","changedPolicy","failedRecovery","ambiguousPool","unresolved",
           "wrongPlatform","changedPin","changedInput","cancel","lostReply",
           "staleReady","missingGoal","deadChild","changedRecord","lostAck",
           "missingJournal","replaced","ownerLost","stopReplaced",
           "readyBuffered","readyPartial","changedWitness",
           "hangup","staleHangup","detachedExit","invalidKey","changedKey",
           "wrongManifest","unconfirmedChild","channelLost"}
Init ==
    /\ mode \in {"fresh","restart"}
    /\ event \in IF mode = "restart" THEN Events \cup StopFaults ELSE Events
    /\ lease = "none"
    /\ phase = "select" /\ old = "untouched" /\ grant = FALSE
    /\ boot = "none" /\ pins = FALSE /\ intent = FALSE /\ sends = 0
    /\ admission = FALSE /\ signaled = FALSE
    /\ ready = FALSE /\ endpoint = FALSE /\ report = "pending" /\ retired = FALSE

Select ==
    /\ phase = "select"
    /\ phase' = IF event = "unsupported" \/ (event \in {"invalidKey","oldLease","changedCaddy"} /\ Fault # event) THEN "transfer"
                 ELSE IF event = "invalidBoot" /\ (Fault # event \/ mode = "fresh") THEN "fail"
                 ELSE IF mode = "restart" THEN "stop" ELSE "offer"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,ready,endpoint,report,retired,admission,signaled,lease>>
Stop ==
    /\ phase = "stop"
    /\ old' = CASE event = "noAck" -> "unknown"
               [] event = "stillPresent" -> "present"
               [] OTHER -> "gone"
    /\ phase' = IF event \in StopFaults /\ event # Fault THEN "fail" ELSE "offer"
    /\ UNCHANGED <<mode,event,grant,boot,pins,intent,sends,ready,endpoint,report,retired,admission,signaled,lease>>
Offer ==
    /\ phase = "offer"
    /\ grant' = (event # "lostGrant")
    /\ phase' = IF event = "lostGrant" /\ Fault # "grant" THEN "fail" ELSE "acquire"
    /\ UNCHANGED <<mode,event,old,boot,pins,intent,sends,ready,endpoint,report,retired,admission,signaled,lease>>
Acquire ==
    /\ phase = "acquire"
    /\ LET refused == event \in {"busy","failedRecovery","ambiguousPool","changedPolicy"}
                      /\ event # Fault
       IN /\ admission' = (event \in PoolEvents)
          /\ boot' = CASE refused \/ event \in PoolEvents \ {"imageReply"} -> "none"
                       [] event = "unsafeShare" /\ Fault = "share" -> "unapproved"
                       [] event = "exited" -> "recovered"
                       [] OTHER -> "selected"
          /\ phase' = CASE event \in PoolEvents -> "checkRelease"
                        [] refused -> "fail"
                        [] OTHER -> "resolve"
    /\ UNCHANGED <<mode,event,old,grant,pins,intent,sends,ready,endpoint,report,retired,signaled,lease>>

\* Only the pool's explicit pre-boot rejection proves no start. Its
\* reservation must be gone before the worker can send the private frame.
CheckRelease ==
    /\ phase = "checkRelease"
    /\ admission' = (event = "releaseBlocked")
    /\ phase' = IF (admission' \/ boot # "none" \/ event = "missingDenial") /\ Fault # event
                THEN "fail" ELSE "readDenial"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,ready,endpoint,report,retired,signaled,lease>>
ReadDenial ==
    /\ phase = "readDenial"
    /\ phase' = IF event = "invalidFrame" /\ Fault # event THEN "fail" ELSE "reap"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,ready,endpoint,report,retired,admission,signaled,lease>>
Reap ==
    /\ phase = "reap"
    /\ LET complete == event \notin {"workerFailed","writerOpen","cancelRefusal"}
       IN report' = IF complete # (Fault = event) THEN "denied" ELSE "failed"
    /\ phase' = "done"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,ready,endpoint,retired,admission,signaled,lease>>
Resolve ==
    /\ phase = "resolve"
    /\ pins' = (event \notin {"unresolved","wrongPlatform","changedPin"})
    /\ phase' = IF (pins' \/ event = Fault) /\ (event # "wrongManifest" \/ Fault = event)
                     THEN "reserve" ELSE "fail"
    /\ UNCHANGED <<mode,event,old,grant,boot,intent,sends,ready,endpoint,report,retired,admission,signaled,lease>>
Reserve ==
    /\ phase = "reserve"
    /\ admission' = TRUE
    /\ intent' = TRUE /\ phase' = "connect"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,sends,ready,endpoint,report,retired,signaled,lease>>
\* The owner must have a live captured child. The original launcher checks
\* its key and inputs again after receiving this grant on the control socket.
Connect ==
    /\ phase = "connect"
    /\ phase' = IF event \in {"unconfirmedChild","channelLost"} /\ Fault # event THEN "fail" ELSE "deliver"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,ready,endpoint,report,retired,admission,signaled,lease>>
Deliver ==
    /\ phase = "deliver"
    /\ LET blocked == event \in {"changedInput","cancel","changedWitness","changedKey"} /\ event # Fault
       IN /\ sends' = IF blocked THEN 0 ELSE sends + 1
          /\ phase' = IF blocked THEN "fail" ELSE "observe"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,ready,endpoint,report,retired,admission,signaled,lease>>
Observe ==
    /\ phase = "observe"
    /\ ready' = (event \notin {"lostReply","staleReady","missingGoal","deadChild"})
    /\ phase' = CASE event \in {"readyBuffered","readyPartial"} -> "cancelDrain"
                 [] ready' /\ event \in RouteEvents -> "recordLease"
                 [] ready' \/ Fault = event -> "publish"
                 [] event = "lostReply" /\ Fault = "replay" /\ sends = 1 -> "deliver"
                 [] OTHER -> "fail"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,endpoint,report,retired,admission,signaled,lease>>
\* Record the exact identity before any request. An interrupted proof
\* keeps the record and admission for corroborated removal or recovery.
RecordLease ==
    /\ phase = "recordLease"
    /\ lease' = IF event = "noLeaseRecord" THEN "none" ELSE "recorded"
    /\ phase' = IF lease' = "recorded" \/ Fault = event THEN "acquireLease" ELSE "fail"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,ready,endpoint,report,retired,admission,signaled>>
AcquireLease ==
    /\ phase = "acquireLease"
    /\ lease' = IF event = "differentOwner" THEN "recorded" ELSE "acquired"
    /\ phase' = IF lease' = "acquired" \/ Fault = event THEN "probe" ELSE "fail"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,ready,endpoint,report,retired,admission,signaled>>
Probe ==
    /\ phase = "probe"
    /\ lease' = IF event \in {"aliasFailed","lostLease"} THEN "unproven" ELSE "serving"
    /\ phase' = IF lease' = "serving" \/ Fault = event THEN "publish" ELSE "fail"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,ready,endpoint,report,retired,admission,signaled>>
Publish ==
    /\ phase = "publish"
    /\ endpoint' = (event # "changedRecord")
    /\ phase' = IF endpoint' \/ Fault = "record" THEN "confirm" ELSE "fail"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,ready,report,retired,admission,signaled,lease>>
Confirm ==
    /\ phase = "confirm"
    /\ report' = IF event # "lostAck" \/ Fault = "ack" THEN "started" ELSE "failed"
    /\ phase' = IF event \in {"hangup","staleHangup","detachedExit"} THEN "disconnect" ELSE "stopOwner"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,ready,endpoint,retired,admission,signaled,lease>>
Fail ==
    /\ phase = "fail"
    /\ report' = "failed"
    /\ phase' = IF Fault = "transfer" THEN "transfer" ELSE "done"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,ready,endpoint,retired,admission,signaled,lease>>
\* A stopped child can report both documents on one stream. These cases
\* include a complete, corroborated terminal receipt after cancellation.
Drain ==
    /\ phase = "cancelDrain"
    /\ report' = "failed" /\ signaled' = TRUE
    /\ retired' = (Fault # event)
    /\ admission' = ~retired'
    /\ phase' = "done"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,ready,endpoint,lease>>
\* One foreground disconnect requests a retaining stop only while the owner
\* is still current. A detached launcher's exit carries no stop authority.
Disconnect ==
    /\ phase = "disconnect"
    /\ signaled' = ((event = "hangup") # (event = Fault))
    /\ retired' = signaled' /\ admission' = ~retired'
    /\ phase' = "done"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,ready,endpoint,report,lease>>
Retire ==
    /\ phase = "stopOwner"
    /\ signaled' = (event # "ownerLost" /\ (event # "stopReplaced" \/ Fault = "signal"))
    /\ retired' = (event \notin RouteEvents /\ signaled' /\ (event \notin {"missingJournal","replaced"} \/ Fault = event))
    /\ admission' = (~retired' /\ ~(event = "ownerLost" /\ Fault = "admission"))
    /\ phase' = IF event \notin RouteEvents THEN "done"
                 ELSE IF event = "unconfirmedRemoval" /\ Fault # event THEN "done" ELSE "release"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,ready,endpoint,report,lease>>

Release ==
    /\ phase = "release"
    /\ lease' = IF event = "lostRelease" THEN "recorded" ELSE "released"
    /\ retired' = (lease' = "released" \/ Fault = event)
    /\ admission' = ~retired'
    /\ phase' = "done"
    /\ UNCHANGED <<mode,event,old,grant,boot,pins,intent,sends,ready,endpoint,report,signaled>>

Next == Select \/ Stop \/ Offer \/ Acquire \/ CheckRelease \/ ReadDenial \/ Reap \/ Resolve \/ Reserve \/
        Connect \/ Deliver \/ Observe \/ RecordLease \/ AcquireLease \/ Probe \/ Release \/ Publish \/ Confirm \/ Fail \/ Drain \/ Disconnect \/ Retire
Spec == Init /\ [][Next]_vars
NoTransfer == phase = "transfer" => ~grant /\ old = "untouched" /\ sends = 0
Replacement == mode = "restart" /\ phase = "offer" => old = "gone" /\ event \notin StopFaults
Authorized == phase = "acquire" => grant
BootSettings == event = "invalidBoot" =>
                 phase \in {"select","fail","done"} /\ old = "untouched" /\ ~grant
                 /\ boot = "none" /\ sends = 0 /\ (phase = "done" => report = "failed")
Machine == boot # "none" => boot # "unapproved" /\
            event \notin {"busy","ambiguousPool","failedRecovery","changedPolicy"}
RefusalFrame == phase \in {"readDenial","reap"}
                => ~admission /\ boot = "none" /\ event # "missingDenial"
                   /\ (phase = "reap" => event # "invalidFrame")
RefusalOutcome == phase = "done" /\ event \in PoolEvents
                  => grant /\ ~pins /\ ~intent /\ sends = 0 /\ ~ready
                     /\ report = (IF event = "denied" THEN "denied" ELSE "failed")
Immutable == intent => pins /\ grant
Fresh == sends > 0 => intent /\ event \notin {"changedInput","cancel","changedWitness","changedKey"}
KeyReady == event = "invalidKey" => phase # "stop" /\ old = "untouched" /\ ~grant
Manifest == intent => event # "wrongManifest"
Channel == sends > 0 => event \notin {"unconfirmedChild","channelLost"}
Once == sends <= 1
Observed == phase = "publish" => ready /\ sends = 1
Bound == phase = "confirm" => endpoint
Confirmed == report = "started" => endpoint /\ ready /\ event # "lostAck"
Removal == retired => event \notin {"missingJournal","replaced"}
Recovery == intent /\ ~retired => admission
StopAuthority == signaled => event \notin {"ownerLost","stopReplaced"}
Attached == phase = "done" /\ event \in {"hangup","staleHangup","detachedExit"}
            => signaled = (event = "hangup") /\ retired = signaled /\ admission # signaled
Framed == phase = "done" /\ event \in {"readyBuffered","readyPartial"}
          => report = "failed" /\ retired /\ ~admission
RouteSelection == event \in {"oldLease","changedCaddy"} => old = "untouched" /\ ~grant /\ phase # "stop"
Recorded == phase = "acquireLease" => lease = "recorded"
Matched == phase = "probe" => lease = "acquired"
Serving == event \in RouteEvents /\ phase = "publish" => lease = "serving"
Journal == phase = "release" => event # "unconfirmedRemoval" /\ admission /\ signaled
Released == event \in RouteEvents /\ retired => lease = "released"
Success == event \in {"ok","exited","unsafeShare","routed"} /\ phase \in {"done","transfer"}
           => report = "started" /\ retired
=============================================================================
