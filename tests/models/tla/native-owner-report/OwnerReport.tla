--------------------------- MODULE OwnerReport ---------------------------
(* HACK-3012: what the launcher of a detached native-format `hack up` prints
   for a start that does not become ready. A background owner runs the start
   and the launcher waits on the owner's channel for one message. *)
CONSTANTS SendEveryOutcome, ClaimKept, DrainFirst
VARIABLES owner, outcome, named, kept, sent, channel, launcher, shown, claims

\* What a failed start left behind, as the start error reports it.
Outcomes == {"not-started", "removed", "unreserved", "retained"}
vars == <<owner, outcome, named, kept, sent, channel, launcher, shown, claims>>

Init ==
    /\ owner = "starting"
    /\ outcome = "none"
    /\ named = FALSE
    /\ kept = FALSE
    /\ sent = "nothing"
    /\ channel = "open"
    /\ launcher = "waiting"
    /\ shown = "none"
    /\ claims = FALSE

TypeOK ==
    /\ owner \in {"starting", "pool-ready", "failed", "ready", "exited",
                  "dead"}
    /\ outcome \in Outcomes \cup {"none"}
    /\ named \in BOOLEAN
    /\ kept \in BOOLEAN
    /\ sent \in {"nothing", "ready", "refusal"}
    /\ channel \in {"open", "closed"}
    /\ launcher \in {"waiting", "ready", "refusal", "unconfirmed"}
    /\ shown \in {"none", "outcome", "outcome-and-cause"}
    /\ claims \in BOOLEAN

\* The VM is up: the launcher prints "Pool: ready". Progress only.
PoolReady ==
    /\ owner = "starting"
    /\ owner' = "pool-ready"
    /\ UNCHANGED <<outcome, named, kept, sent, channel, launcher, shown,
                   claims>>

\* The start fails. Before the VM is up nothing was started or reserved;
\* after it the graph owner ends the run with any outcome, and names a cause
\* (a fixed sentence, with a service when it concerns one) or does not.
Fail ==
    /\ owner \in {"starting", "pool-ready"}
    /\ \E o \in Outcomes, n \in BOOLEAN:
        /\ owner = "starting" => (o = "not-started" /\ ~n)
        /\ outcome' = o
        /\ named' = n
        /\ kept' = (o = "retained")
    /\ owner' = "failed"
    /\ UNCHANGED <<sent, channel, launcher, shown, claims>>

\* The command throws its closed error and the owner sends it before it
\* exits. Before HACK-3012 only a start that reserved nothing was sent.
Report ==
    /\ owner = "failed"
    /\ sent' = IF SendEveryOutcome \/ outcome = "not-started"
                 THEN "refusal" ELSE "nothing"
    /\ owner' = "exited"
    /\ channel' = "closed"
    /\ UNCHANGED <<outcome, named, kept, launcher, shown, claims>>

\* The owner is killed, or ends with an error that is not a closed report:
\* nothing is sent, and what the start kept is not known to anyone.
Die ==
    /\ owner \in {"starting", "pool-ready"}
    /\ owner' = "dead"
    /\ channel' = "closed"
    /\ \E k \in BOOLEAN: kept' = k
    /\ UNCHANGED <<outcome, named, sent, launcher, shown, claims>>

Ready ==
    /\ owner = "pool-ready"
    /\ owner' = "ready"
    /\ sent' = "ready"
    /\ UNCHANGED <<outcome, named, kept, channel, launcher, shown, claims>>

\* The launcher prints the message it was sent: the ready summary, or the
\* error's code, outcome and cause line as the foreground prints them.
Receive ==
    /\ launcher = "waiting"
    /\ sent # "nothing"
    /\ launcher' = sent
    /\ shown' = IF sent # "refusal" THEN shown
                ELSE IF named THEN "outcome-and-cause" ELSE "outcome"
    /\ UNCHANGED <<owner, outcome, named, kept, sent, channel, claims>>

\* The channel closed. The launcher reads a pending message first; with
\* none it reports an unconfirmed start.
Closed ==
    /\ launcher = "waiting"
    /\ channel = "closed"
    /\ DrainFirst => sent = "nothing"
    /\ launcher' = "unconfirmed"
    /\ claims' = ClaimKept
    /\ UNCHANGED <<owner, outcome, named, kept, sent, channel, shown>>

Done ==
    /\ launcher # "waiting"
    /\ UNCHANGED vars

Next == PoolReady \/ Fail \/ Report \/ Die \/ Ready \/ Receive \/ Closed
        \/ Done

Spec == Init /\ [][Next]_vars

\* A start that failed in an owner that lived to report it is printed with
\* what it left, and with its cause when the graph owner named one.
FailureIsReported ==
    (owner = "exited" /\ launcher # "waiting") =>
        /\ launcher = "refusal"
        /\ shown = IF named THEN "outcome-and-cause" ELSE "outcome"
\* "Not confirmed" is printed only when no message was sent.
UnconfirmedMeansSilent == launcher = "unconfirmed" => sent = "nothing"
\* The launcher never says that evidence was kept when none was.
ClaimsOnlyWhatWasKept == claims => kept
ReadyMeansReady == launcher = "ready" => owner = "ready"
\* Reachability controls only.
NeverNamedCause == shown # "outcome-and-cause"
NeverUnconfirmed == launcher # "unconfirmed"
=============================================================================
