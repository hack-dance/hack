---- MODULE EngineReads ----
(* Which transport a planned Docker read of one native Compose command uses:
   the Docker CLI, or one request on the engine socket that the CLI's selection
   names. Source: createNativeComposeEngineAdmissions in
   src/lib/native-compose-engine-identity.ts, createNativeComposeEngineReads in
   src/lib/native-compose-engine-reads.ts and the probe in
   src/lib/native-compose-ownership.ts.

   A binding is everything that selects the engine: the selection variables,
   the `docker` executable, the client configuration, the context store entry
   and the socket path identities. `cli` is the engine the Docker CLI dials
   under the current binding and `socket` is the engine behind the socket this
   transport resolved for it. For an explicit Unix DOCKER_HOST the two are the
   same socket path. For a Docker context the resolution is this program's own
   reading of the CLI's rules, so the model lets it be wrong.

   A fence is an engine-ID read. The first fence under a binding is the CLI's
   read compared with one read on the socket; engines have distinct IDs, so the
   comparison is equal exactly when both name one engine.

   The model leaves out the requests themselves, the deadline and the output
   budget. The binding check and the request it guards are one step. *)
EXTENDS Naturals
CONSTANTS Trust, Table, Failure, MaxBinding, MaxReads

Engines == {"e1", "e2"}
VARIABLES binding, explicit, cli, socket, admitted, version, read, sentOn, done,
          wrong, stale, fellBack, directContext, keptCli
vars == <<binding, explicit, cli, socket, admitted, version, read, sentOn, done,
          wrong, stale, fellBack, directContext, keptCli>>

Keys == 1..MaxBinding
\* The admission and version tables are keyed by the binding. "one-flag" is the
\* fault of a negative control: one entry for every binding.
Key == IF Table = "by-binding" THEN binding ELSE 1

\* createNativeComposeEngineAdmissions.reader. "context-unchecked" is the fault
\* of a negative control: a context selection trusted without a comparison.
Trusted ==
  IF Trust = "compared"
    THEN admitted[Key] = "yes" \/ (explicit /\ admitted[Key] = "none")
    ELSE admitted[Key] # "no"

Init == /\ binding = 1
        /\ explicit \in BOOLEAN /\ cli \in Engines /\ socket \in Engines
        /\ (explicit => socket = cli)
        /\ admitted = [k \in Keys |-> "none"]
        /\ version = [k \in Keys |-> "none"]
        /\ read = "idle" /\ sentOn = 0 /\ done = 0
        /\ wrong = FALSE /\ stale = FALSE /\ fellBack = FALSE
        /\ directContext = FALSE /\ keptCli = FALSE

\* The selection, the configuration, the executable or the socket changes.
Change == /\ binding < MaxBinding
          /\ binding' = binding + 1
          /\ explicit' \in BOOLEAN /\ cli' \in Engines /\ socket' \in Engines
          /\ (explicit' => socket' = cli')
          /\ UNCHANGED <<admitted, version, read, sentOn, done, wrong, stale,
                         fellBack, directContext, keptCli>>

\* The first engine-ID fence under a binding compares the CLI's read with the
\* socket's. Later fences change nothing here.
Fence == /\ read = "idle"
         /\ admitted[Key] = "none"
         /\ admitted' = [admitted EXCEPT ![Key] =
                           IF socket = cli THEN "yes" ELSE "no"]
         /\ UNCHANGED <<binding, explicit, cli, socket, version, read, sentOn,
                        done, wrong, stale, fellBack, directContext, keptCli>>

Plan == /\ read = "idle" /\ done < MaxReads
        /\ read' = "planned"
        /\ UNCHANGED <<binding, explicit, cli, socket, admitted, version, sentOn,
                       done, wrong, stale, fellBack, directContext, keptCli>>

\* The API version is read once per binding through the CLI, so it is the one
\* the CLI negotiated with the engine the CLI dials. The read may fail.
AskVersion == /\ read = "planned" /\ Trusted /\ version[Key] = "none"
              /\ \E v \in {cli, "failed"} :
                   version' = [version EXCEPT ![Key] = v]
              /\ UNCHANGED <<binding, explicit, cli, socket, admitted, read,
                             sentOn, done, wrong, stale, fellBack,
                             directContext, keptCli>>

Send == /\ read = "planned" /\ Trusted /\ version[Key] \in Engines
        /\ read' = "sent" /\ sentOn' = binding
        /\ wrong' = (wrong \/ socket # cli)
        /\ stale' = (stale \/ version[Key] # socket)
        /\ directContext' = (directContext \/ ~explicit)
        /\ UNCHANGED <<binding, explicit, cli, socket, admitted, version, done,
                       fellBack, keptCli>>

\* No trusted socket, or no version: the read is the CLI's, as before.
UseCli == /\ read = "planned" /\ (~Trusted \/ version[Key] = "failed")
          /\ read' = "idle" /\ done' = done + 1 /\ keptCli' = TRUE
          /\ UNCHANGED <<binding, explicit, cli, socket, admitted, version,
                         sentOn, wrong, stale, fellBack, directContext>>

\* A sent request ends in its rows or in a refusal (a failed request, a row the
\* template would fail on, or a binding that changed under it). "fallback" is
\* the fault of a negative control: a failed request is run again on the CLI.
Finish == /\ read = "sent"
          /\ read' = "idle" /\ done' = done + 1
          /\ fellBack' \in (IF Failure = "fallback" THEN BOOLEAN ELSE {fellBack})
          /\ UNCHANGED <<binding, explicit, cli, socket, admitted, version,
                         sentOn, wrong, stale, directContext, keptCli>>

Next == Change \/ Fence \/ Plan \/ AskVersion \/ Send \/ UseCli \/ Finish
Spec == Init /\ [][Next]_vars

\* A direct request reaches the engine the Docker CLI would have reached.
SameEngine == ~wrong
\* It carries the API version the CLI negotiated with that engine.
VersionCurrent == ~stale
\* A read that sent a direct request is never completed by the CLI.
NoFallback == ~fellBack
Safe == SameEngine /\ VersionCurrent /\ NoFallback

\* Reachability controls: these are expected to be violated.
NeverDirectContext == ~directContext
NeverKeepsCli == ~keptCli
====
