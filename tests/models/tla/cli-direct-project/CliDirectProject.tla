------------------------- MODULE CliDirectProject -------------------------
EXTENDS Naturals
CONSTANT Fault

\* Two consecutive attempts on a single branch. The operation lock keeps
\* other writers out. A changed pin, owner or boot invalidates authority.
VARIABLES choice, step, attempt, sends, owner, phase, guest, reply,
          observed, stopped, pool, token, data,
          permitted, readyChecks, passed,
          peer, payload, frames, receipt, target, starts, session, retired,
          helper, epoch
vars == <<choice,step,attempt,sends,owner,phase,guest,reply,
          observed,stopped,pool,token,data,permitted,readyChecks,passed,peer,payload,frames,receipt,target,starts,session,retired,helper,epoch>>
Choices == {"eligible","ineligible","unknown","retained"}
Replies == {"ready","lost","cancelled","failed","rollback"}
Checks == {"same","replaced","otherBoot","unknown"}
Init ==
    /\ helper = "none" /\ epoch = "none"
    /\ target = "none" /\ starts = 0 /\ session = "none" /\ retired = FALSE
    /\ peer = "none" /\ payload = "none" /\ frames = 0 /\ receipt = "none"
    /\ choice \in Choices
    /\ step = "select" /\ attempt = 0 /\ sends = 0
    /\ owner = IF choice = "retained" THEN "original" ELSE "none"
    /\ phase = IF choice = "retained" THEN "idle" ELSE "none"
    /\ guest = 0 /\ reply = "none" /\ observed = "none"
    /\ stopped = FALSE /\ pool = FALSE /\ token = "absent" /\ data = TRUE
    /\ permitted = FALSE /\ readyChecks = 0 /\ passed = FALSE

Select ==
    /\ step = "select"
    /\ pool' = (choice = "ineligible" \/ (Fault = "guess" /\ choice = "unknown"))
    /\ step' = CASE choice = "retained" -> "begin"
                  [] choice = "eligible" -> "enroll"
                  [] OTHER -> "end"
    /\ phase' = IF choice = "eligible" THEN "reserving" ELSE phase
    /\ owner' = IF choice = "eligible" THEN "original" ELSE owner
    /\ UNCHANGED <<helper,epoch,target,starts,session,retired,peer,payload,frames,receipt,attempt,sends,guest,reply,observed,stopped,token,data,choice,permitted,readyChecks,passed>>
Enroll ==
    /\ step = "enroll"
    /\ step' \in {"begin","end"}
    /\ phase' = IF step' = "begin" THEN "idle" ELSE phase
    /\ UNCHANGED <<helper,epoch,target,starts,session,retired,peer,payload,frames,receipt,attempt,sends,guest,reply,observed,stopped,pool,token,data,choice,owner,permitted,readyChecks,passed>>
Begin ==
    /\ helper' = "none" /\ epoch' = "none"
    /\ target' \in {"global","override"}
    /\ starts' = 0 /\ session' = "none" /\ retired' = FALSE
    /\ step = "begin" /\ phase = "idle"
    /\ attempt' = attempt + 1
    /\ phase' = "starting" /\ step' = "prepare"
    /\ sends' = 0 /\ reply' = "none" /\ stopped' = FALSE
    /\ observed' = "none" /\ token' = "absent"
    /\ permitted' = FALSE /\ readyChecks' = 0 /\ passed' = FALSE
    /\ owner' = IF Fault = "adopt" /\ attempt = 1 THEN "new" ELSE owner
    /\ peer' = "none" /\ payload' = "none" /\ frames' = 0 /\ receipt' = "none"
    /\ UNCHANGED <<choice,guest,pool,data>>
Prepare ==
    /\ step = "prepare"
    /\ permitted' \in BOOLEAN
    /\ starts' = IF permitted' THEN 1 ELSE 0
    /\ helper' = IF permitted' THEN "held" ELSE "none"
    /\ step' \in IF permitted' \/ Fault = "before" THEN {"offer","withdraw"} ELSE {"end"}
    /\ phase' = IF step' = "end" THEN "idle" ELSE phase
    /\ UNCHANGED <<epoch,target,session,retired,choice,attempt,sends,owner,guest,reply,observed,stopped,pool,data,readyChecks,passed,
                   token,peer,payload,frames,receipt>>

\* The initiating CLI can disappear after acquiring helpers but before
\* publishing a frontend lifetime. Down still inspects the enrolled guest.
Interrupted ==
    /\ step = "offer" /\ helper = "held"
    /\ step' = "inspect" /\ receipt' = "interrupted"
    /\ UNCHANGED <<helper,epoch,target,starts,session,retired,peer,payload,frames,
                   choice,attempt,sends,owner,phase,guest,reply,observed,stopped,
                   pool,token,data,permitted,readyChecks,passed>>

Provisional == receipt = "interrupted"

\* A private channel to the pinned child precedes delivery. Model the
\* strongest case, a detached owner that needs an encrypted host value.
Offer ==
    /\ step = "offer"
    /\ peer' \in {"pinned","substituted"}
    /\ LET allowed == (peer' = "pinned" \/ Fault = "peer") IN
       /\ frames' = IF allowed THEN 1 ELSE 0
       /\ payload' = CASE ~allowed -> "none"
                        [] Fault = "scope" -> "service"
                        [] Fault = "key" -> "key"
                        [] Fault = "collision" -> "override"
                        [] Fault = "omit" -> "global"
                        [] OTHER -> target
       /\ step' = IF allowed THEN "bind" ELSE "withdraw"
       /\ phase' = IF allowed THEN phase ELSE "idle"
    /\ UNCHANGED <<helper,epoch,target,starts,session,retired,choice,attempt,sends,owner,guest,reply,observed,stopped,pool,data,readyChecks,passed,
                   token,permitted,receipt>>
Bind ==
    /\ step = "bind"
    \* Controller launch and receipt publication are separate. Even a
    \* matching external listener cannot authorize a pending attempt.
    /\ receipt' \in {"current","changed","cancelled","lost","swapped","superseded","withdrawn",
                     "uncommitted","priorRun"}
    /\ frames' = IF Fault = "redeliver" /\ receipt' = "lost" THEN frames + 1 ELSE frames
    /\ step' = IF receipt' = "current" \/ Fault = receipt' THEN "send" ELSE "withdraw"
    /\ phase' = IF step' = "withdraw" THEN "idle" ELSE phase
    /\ token' = IF step' = "send" \/ receipt' \in {"withdrawn","superseded"}
                THEN "pending" ELSE "absent"
    /\ UNCHANGED <<helper,epoch,target,starts,session,retired,choice,attempt,sends,owner,guest,reply,observed,stopped,pool,data,readyChecks,passed,
                   peer,payload,permitted>>

\* Withdrawal never submits a guest operation. A worker that already
\* registered must still observe the idle mapping and acknowledge it.
Withdraw ==
    /\ step = "withdraw"
    /\ step' = "release"
    /\ phase' = "idle"
    /\ session' \in {"same","replaced"}
    /\ retired' = (session' = "same" /\ receipt # "superseded")
    /\ token' = IF token = "pending" /\ Fault # "abandon" THEN "complete" ELSE token
    /\ UNCHANGED <<helper,epoch,target,starts,peer,payload,frames,receipt,choice,attempt,
                   sends,owner,guest,reply,observed,stopped,pool,data,permitted,readyChecks,passed>>

Launch ==
    /\ step = "send"
    /\ sends' = sends+1 /\ step' = "answer" /\ reply' \in Replies
    /\ guest' \in CASE reply' = "ready" -> {attempt}
                     [] reply' = "failed" -> {0}
                     [] OTHER -> {0,attempt}
    /\ UNCHANGED <<helper,epoch,target,starts,session,retired,peer,payload,frames,receipt,choice,attempt,owner,phase,observed,stopped,pool,token,data,permitted,readyChecks,passed>>
Answer ==
    /\ step = "answer"
    /\ step' = CASE reply = "lost" /\ Fault = "replay" -> "send"
                  [] reply = "ready" -> "verify"
                  [] reply = "rollback" /\ Fault # "race" -> "settle"
                  [] OTHER -> "inspect"
    /\ pool' = (Fault = "fallback" /\ reply # "ready")
    /\ phase' = IF reply = "ready" THEN "running" ELSE phase
    /\ token' = IF reply = "ready" THEN "serving" ELSE token
    /\ UNCHANGED <<helper,epoch,target,starts,session,retired,peer,payload,frames,receipt,choice,attempt,sends,owner,guest,reply,observed,stopped,data,permitted,readyChecks,passed>>
\* An attached owner's VM and HTTPS lease can be live before the
\* readiness hooks finish. A failed hook goes through the same stop proof.
Verify ==
    /\ step = "verify"
    /\ readyChecks' = readyChecks + 1 /\ passed' \in BOOLEAN
    /\ step' = IF passed' \/ Fault = "after" THEN "running" ELSE "inspect"
    /\ UNCHANGED <<helper,epoch,target,starts,session,retired,peer,payload,frames,receipt,choice,attempt,sends,owner,phase,guest,reply,observed,stopped,
                   pool,token,data,permitted>>
Settle ==
    /\ step = "settle"
    /\ step' \in {"inspect","end"}
    /\ guest' \in {0,guest}
    /\ reply' = "cancelled"
    /\ UNCHANGED <<helper,epoch,target,starts,session,retired,peer,payload,frames,receipt,choice,attempt,sends,owner,phase,observed,stopped,pool,token,data,permitted,readyChecks,passed>>
Run ==
    /\ step = "running"
    /\ session' \in {"same","replaced","missing"}
    /\ step' \in IF session' = "same" \/ (Fault = "resumeStale" /\ session' = "replaced") THEN {"inspect","end","restart"}
                 ELSE {"inspect","end"}
    /\ UNCHANGED <<helper,epoch,target,starts,retired,peer,payload,frames,receipt,choice,attempt,sends,owner,phase,guest,reply,observed,stopped,pool,token,data,permitted,readyChecks,passed>>
Restart ==
    /\ starts' = IF Fault = "duplicate" THEN starts + 1 ELSE starts
    /\ step = "restart"
    /\ step' = IF Fault = "repeatHooks" THEN "verify" ELSE "inspect"
    /\ guest' = IF Fault = "restart" THEN 3 ELSE guest
    /\ UNCHANGED <<helper,epoch,target,session,retired,peer,payload,frames,receipt,choice,attempt,sends,owner,phase,reply,observed,stopped,pool,token,data,permitted,readyChecks,passed>>
Inspect ==
    /\ step = "inspect"
    /\ observed' \in Checks
    /\ step' = IF observed' = "same" \/ Fault = observed' THEN "stop" ELSE "end"
    /\ UNCHANGED <<helper,epoch,target,starts,session,retired,peer,payload,frames,receipt,choice,attempt,sends,owner,phase,guest,reply,stopped,pool,token,data,permitted,readyChecks,passed>>
Stop ==
    /\ session' \in {"same","replaced"}
    /\ step = "stop"
    /\ stopped' \in BOOLEAN
    /\ retired' = ((stopped' \/ Fault = "premature")
                    /\ (session' = "same" \/ Fault = "foreign"))
    /\ guest' = IF stopped' THEN 0 ELSE guest
    /\ phase' = IF (stopped' /\ (~Provisional \/ Fault = "earlyIdle")) \/ Fault = "forget"
                THEN "idle" ELSE phase
    /\ data' = ~(Fault = "delete")
    /\ token' \in IF Provisional THEN {token}
                  ELSE IF stopped' THEN {"pending","complete"}
                  ELSE IF Fault = "ack" THEN {"complete"} ELSE {token}
    /\ step' = "release"
    /\ UNCHANGED <<helper,epoch,target,starts,peer,payload,frames,receipt,choice,attempt,sends,owner,reply,observed,pool,permitted,readyChecks,passed>>
\* Consolidate the shutdown generation, operation, claims and session
\* epoch into one comparison. Another owner may now hold the instance.
Release ==
    /\ step = "release"
    /\ epoch' \in IF receipt = "superseded" THEN {"replaced"} ELSE {"same","replaced"}
    /\ helper' \in
        IF helper = "held" /\ (retired \/ Fault = "dependent")
           /\ (epoch' = "same" \/ Fault = "stale")
        THEN IF ~stopped THEN {"released"}
             ELSE IF ~Provisional /\ token # "complete" THEN {"pending"}
             ELSE IF Fault = "erase" THEN {"lost"} ELSE {"released","pending"}
        ELSE {helper}
    /\ phase' = IF Provisional /\ helper' = "released" THEN "idle" ELSE phase
    /\ step' = IF helper' \in {"pending","lost"} THEN "retry"
               ELSE IF stopped /\ retired /\ helper' = "released" /\ attempt = 1
                    THEN "begin" ELSE "end"
    /\ UNCHANGED <<target,starts,session,retired,peer,payload,frames,receipt,choice,attempt,
                   sends,owner,guest,reply,observed,stopped,pool,token,data,permitted,readyChecks,passed>>

\* A down after partial cleanup cannot start another attempt or reuse the
\* old hooks. A matching stamp binds run, owner and ordered ledger. A
\* validated journal must still show no process for this instance.
Retry ==
    /\ step = "retry"
    /\ step' = "retried"
    /\ epoch' \in {"same","replaced","foreign","busy"}
    /\ token' \in IF token = "pending" THEN {"pending","complete"} ELSE {token}
    /\ helper' = IF (epoch' = "same" \/ Fault = "unbound")
                    /\ (token' = "complete" \/ Fault = "unconfirmed"
                        \/ (Provisional /\ phase = "starting" /\ Fault # "needOwner"))
                 THEN "released" ELSE helper
    /\ phase' = IF Provisional /\ helper' = "released" THEN "idle" ELSE phase
    /\ readyChecks' = IF Fault = "reissue" THEN 2 ELSE readyChecks
    /\ UNCHANGED <<target,starts,session,retired,peer,payload,frames,receipt,choice,attempt,
                   sends,owner,guest,reply,observed,stopped,pool,data,permitted,passed>>

Next == Interrupted \/ Retry \/ Select \/ Enroll \/ Begin \/ Prepare \/ Offer \/ Bind \/ Launch \/ Answer
        \/ Run \/ Restart \/ Settle \/ Inspect \/ Stop \/ Verify \/ Withdraw \/ Release
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ step \in {"select","enroll","begin","prepare","offer","bind","verify","send","answer","running",
                 "restart","settle","inspect","stop","withdraw","release","retry","retried","end"}
    /\ choice \in Choices /\ attempt \in 0..2 /\ guest \in 0..3
    /\ owner \in {"original","none","new"}
    /\ phase \in {"none","reserving","idle","starting","running"}
    /\ token \in {"absent","pending","serving","complete"}
    /\ reply \in Replies \cup {"none"} /\ observed \in Checks \cup {"none"}
    /\ stopped \in BOOLEAN /\ pool \in BOOLEAN /\ data \in BOOLEAN /\ sends \in Nat
    /\ permitted \in BOOLEAN /\ passed \in BOOLEAN /\ readyChecks \in Nat
    /\ target \in {"none","global","override"} /\ starts \in Nat
    /\ session \in {"none","same","replaced","missing"} /\ retired \in BOOLEAN
    /\ helper \in {"none","held","released","pending","lost"}
    /\ epoch \in {"none","same","replaced","foreign","busy"}
SamePeer == frames > 0 => peer = "pinned"
HostValues == payload \in {"none",target}
SingleProcess == starts <= 1
OwnedProcess == retired => session = "same"
StopFirst == retired /\ sends > 0 => stopped
SameClaim == helper = "released" => epoch = "same"
RetainedLedger == step = "retry" => helper = "pending"
VerifiedOwner == step = "retried" /\ helper = "released" =>
                 token = "complete" \/ (Provisional /\ token = "absent")
HoldAttempt == Provisional /\ phase = "idle" => stopped /\ retired /\ helper = "released"
FinishAttempt == Provisional /\ step = "retried" /\ epoch = "same" =>
                 helper = "released" /\ phase = "idle"
NoDependents == helper = "released" => retired
Withdrawal == step = "release" /\ sends = 0 => token # "pending"
OneFrame == frames <= 1
ResumeLive == step = "restart" => session = "same"
CurrentInputs == sends > 0 => receipt = "current"
PoolBeforeOwnership == pool => choice = "ineligible" /\ owner = "none" /\ sends = 0
Once == sends <= 1
ValidBefore == sends > 0 => permitted
ReadyAfter == step = "running" => passed
NoHookReplay == readyChecks <= 1
AfterRollback == step \in {"inspect","stop"} => reply # "rollback"
SameAttempt == step = "stop" => observed = "same"
SameBoot == phase = "running" => guest = attempt
NoFalseIdle == phase = "idle" /\ sends > 0 => stopped
Acknowledged == token = "complete" => stopped \/ (sends = 0 /\ phase = "idle")
Retained == data /\ owner # "new"
=============================================================================
