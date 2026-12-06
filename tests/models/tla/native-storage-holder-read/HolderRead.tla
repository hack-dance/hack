---- MODULE HolderRead ----
(* One holder read of a selected storage volume while other containers come
   and go on the same engine (HACK-3025). Source:
   observeNativeComposeStorageDockerTarget in
   src/lib/native-compose-storage-witness-docker-inventory.ts.

   "own" is the project's admitted holder and is always present. "x" holds
   nothing of this project. "h" mounts the selected volume and was never
   admitted. An engine ID is never reused, so a container that went away
   does not come back. *)
EXTENDS Naturals
CONSTANTS Attempts, KeepRead
Others == {"x", "h"}
Holders == {"own", "h"}
VARIABLES live, used, pc, attempt, before, seen, stable, result
vars == <<live, used, pc, attempt, before, seen, stable, result>>
Terminal == pc \in {"accepted", "refused"}

Init == /\ live = {} /\ used = {}
        /\ pc = "list" /\ attempt = 1
        /\ before = {} /\ seen = {} /\ stable = {} /\ result = {}

\* The engine: any other container may be created or removed at any step,
\* also before the first list.
Appear(c) == /\ ~Terminal /\ c \notin used
             /\ live' = live \cup {c} /\ used' = used \cup {c}
             /\ UNCHANGED <<pc, attempt, before, seen, stable, result>>
Vanish(c) == /\ ~Terminal /\ c \in live
             /\ live' = live \ {c} /\ stable' = stable \ {c}
             /\ UNCHANGED <<used, pc, attempt, before, seen, result>>

Retry(again) == IF attempt < Attempts
                  THEN /\ attempt' = attempt + 1 /\ pc' = again
                  ELSE /\ pc' = "refused" /\ UNCHANGED attempt

\* First inventory of an attempt. A discarded attempt keeps nothing: the next
\* one starts here and reads every listed container again. "relist" exists
\* only in the negative control.
List == /\ pc \in {"list", "relist"}
        /\ before' = live \cup {"own"} /\ stable' = live \cup {"own"}
        /\ IF pc = "list" THEN seen' = {} /\ pc' = "inspect"
                          ELSE pc' = "close" /\ UNCHANGED seen
        /\ UNCHANGED <<live, used, attempt, result>>

\* Docker fails the whole inspect when a listed container is already gone; the
\* list read after that failure then differs, because the ID cannot return.
Inspect == /\ pc = "inspect"
           /\ IF before \ {"own"} \subseteq live
                THEN /\ seen' = before \cap Holders /\ pc' = "close"
                     /\ UNCHANGED attempt
                ELSE /\ Retry("list") /\ UNCHANGED seen
           /\ UNCHANGED <<live, used, before, stable, result>>

\* Second inventory: only an attempt fenced by two identical lists is returned.
\* KeepRead is the fault of the negative control: after a changed second list
\* the repeat lists again but keeps the holders read in the discarded attempt.
Close == /\ pc = "close"
         /\ IF live \cup {"own"} = before
              THEN /\ result' = seen /\ pc' = "accepted" /\ UNCHANGED attempt
              ELSE /\ Retry(IF KeepRead THEN "relist" ELSE "list")
                   /\ UNCHANGED result
         /\ UNCHANGED <<live, used, before, seen, stable>>

Next == \/ \E c \in Others : Appear(c) \/ Vanish(c)
        \/ List \/ Inspect \/ Close
Spec == Init /\ [][Next]_vars

\* The fence the read had before it could repeat: a returned target comes from
\* one attempt whose containers were all present from its first list to its
\* second, and it names every holder among them.
Safe == pc = "accepted" => /\ stable = before
                           /\ result = stable \cap Holders
Bounded == /\ attempt \in 1..Attempts
           /\ (pc = "refused" => attempt = Attempts)

\* Reachability controls (expected to be violated).
NeverRefused == pc # "refused"
NeverAcceptedAfterRetry == ~(pc = "accepted" /\ attempt > 1)
====
