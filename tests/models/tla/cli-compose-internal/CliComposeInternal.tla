------------------------- MODULE CliComposeInternal -------------------------
EXTENDS Naturals
CONSTANT Fault

\* One foreground run and one representative service. The other services
\* can have a different network but share this copy's host map and mounts.
VARIABLES source, trust, copy, ingress, phase, owner, current, dns, hosts,
          mounts, replaceRoots, file, starts, result
inputs == <<source, trust, copy, ingress>>
plan == <<dns, hosts, mounts, replaceRoots>>
vars == <<inputs, phase, owner, current, plan, file, starts, result>>

Local == source \in {"absent","dns","proxy","both"} /\ trust # "repair"
Server == source \in {"dns","both"}
Proxy == source \in {"proxy","both"}
Need == Server \/ Proxy \/ trust \in {"cert","bundle"}

Init ==
    /\ source \in {"absent","dns","proxy","both","unsupported"}
    /\ trust \in {"absent","cert","bundle","repair"}
    /\ copy \in {"base","branch"} /\ ingress \in BOOLEAN
    /\ phase = "read" /\ owner = FALSE /\ current = TRUE
    /\ dns = FALSE /\ hosts = "none" /\ mounts = "none" /\ replaceRoots = FALSE
    /\ file = "none" /\ starts = 0 /\ result = "none"

\* Selecting an unsupported request cannot emit a warning or write a file.
Select ==
    /\ phase = "read"
    /\ IF ~Local /\ Fault # "admit"
       THEN /\ phase' = "done" /\ result' = "transfer" /\ owner' = FALSE
       ELSE /\ phase' = "render" /\ result' = "none" /\ owner' = TRUE
    /\ UNCHANGED <<inputs, current, plan, file, starts>>

\* Only a combined bundle may replace public roots. A CA on its own
\* supplies append-only trust. The branch map is scoped before storage.
Render ==
    /\ phase = "render" /\ phase' = "publish"
    /\ dns' = (Server /\ (ingress \/ Fault = "network"))
    /\ hosts' = IF ~Proxy THEN "none" ELSE IF Fault = "share" THEN "base" ELSE copy
    /\ mounts' = IF trust = "absent" THEN "none"
                 ELSE IF Fault = "mount" THEN "writable" ELSE trust
    /\ replaceRoots' = (trust = "bundle" \/ (Fault = "roots" /\ trust = "cert"))
    /\ UNCHANGED <<inputs, owner, current, file, starts, result>>

\* A change of parent or old bytes before rename can only end this attempt.
Publish ==
    /\ phase = "publish" /\ current' \in BOOLEAN
    /\ IF ~current' /\ Fault # "overwrite"
       THEN /\ file' = "none" /\ phase' = "done"
            /\ result' = IF Fault = "replay" THEN "transfer" ELSE "error"
       ELSE /\ file' = IF ~Need \/ Fault = "omit" THEN "none"
                       ELSE IF Fault = "wrong" THEN "base" ELSE copy
            /\ phase' = "probe" /\ result' = "none"
    /\ UNCHANGED <<inputs, owner, plan, starts>>

\* The probe can race a change of store or certificate. All later work
\* must still belong to this checkout, instance and trust selection.
Check ==
    /\ phase = "probe" /\ current' \in BOOLEAN
    /\ IF current' \/ Fault = "drift"
       THEN /\ starts' = 1 /\ phase' = "wait" /\ result' = "none"
       ELSE /\ starts' = 0 /\ phase' = "done" /\ result' = "error"
    /\ UNCHANGED <<inputs, owner, plan, file>>

Wait ==
    /\ phase = "wait" /\ phase' = "done" /\ result' \in {"success","failure"}
    /\ starts' = IF Fault = "retry" /\ result' = "failure" THEN 2 ELSE 1
    /\ UNCHANGED <<inputs, owner, plan, current, file>>

Cancel ==
    /\ phase \in {"render","publish","probe"}
    /\ phase' = "done" /\ result' = "signal"
    /\ starts' = IF phase = "probe" /\ Fault = "late" THEN 1 ELSE starts
    /\ UNCHANGED <<inputs, owner, plan, current, file>>

Next == Select \/ Render \/ Publish \/ Check \/ Wait \/ Cancel
Spec == Init /\ [][Next]_vars
TypeOK ==
    /\ phase \in {"read","render","publish","probe","wait","done"}
    /\ owner \in BOOLEAN /\ current \in BOOLEAN /\ dns \in BOOLEAN
    /\ hosts \in {"none","base","branch"} /\ replaceRoots \in BOOLEAN
    /\ mounts \in {"none","cert","bundle","writable"}
    /\ file \in {"none","base","branch"} /\ starts \in 0..2
    /\ result \in {"none","transfer","error","success","failure","signal"}
Supported == owner => Local
Network == phase = "publish" => (dns = (Server /\ ingress))
Scoped == phase = "publish" => (hosts = IF Proxy THEN copy ELSE "none")
ReadOnly == phase = "publish" => (mounts = IF trust = "absent" THEN "none" ELSE trust)
PublicRoots == phase = "publish" => (replaceRoots = (trust = "bundle"))
Held == phase = "probe" => current
Stored == phase = "probe" => (file = IF Need THEN copy ELSE "none")
Exclusive == result = "transfer" => ~owner
Rechecked == starts > 0 => current
Once == starts <= 1
Cancelled == result = "signal" => starts = 0
=============================================================================
