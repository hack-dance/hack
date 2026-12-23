------------------------- MODULE CliComposeAliases -------------------------
EXTENDS Naturals
CONSTANT Fault

\* One name in one checkout. "empty" is a verified primary directory
\* without the alias. "bad" is a primary directory with an unreadable map.
\* A route with this name exists independently of all the managed values.
VARIABLES op, root, local, configured, phase, consulted, winner, owned,
          event, written, parentWrite, starts, result
vars == <<op, root, local, configured, phase, consulted, winner, owned,
          event, written, parentWrite, starts, result>>
Ops == {"list", "set", "unset", "run"}
Roots == {"single", "disabled", "verified", "empty", "bad"}
Local == {"absent", "local", "hidden", "bad"}
Linked == root \in {"verified","empty","bad"}
NeedsParent == op # "set" /\ Linked
Unsafe == local = "bad" \/ (NeedsParent /\ root = "bad")
Absent == IF op = "run" THEN "route" ELSE "none"

\* Declarative outcome. The management commands never list or unset a
\* static project setting. A tombstone concerns managed values only.
Expected == CASE op = "set" -> "none"
              [] local = "local" -> "local"
              [] local = "hidden" -> Absent
              [] op = "run" /\ configured -> "static"
              [] root = "verified" -> "primary"
              [] OTHER -> Absent
Miss == op = "unset" /\ Expected = "none"

Init ==
    /\ op \in Ops /\ root \in Roots /\ local \in Local
    /\ configured \in BOOLEAN /\ phase = "prepare"
    /\ consulted = FALSE /\ winner = "none" /\ owned = FALSE
    /\ event = "same" /\ written = "none" /\ parentWrite = FALSE
    /\ starts = 0 /\ result = "pending"

Prepare ==
    /\ phase = "prepare"
    /\ consulted' = (NeedsParent
          \/ (Fault = "disabled" /\ op # "set" /\ root = "disabled")
          \/ (Fault = "setread" /\ op = "set" /\ Linked))
    /\ IF (local = "bad" /\ Fault # "local")
          \/ (NeedsParent /\ root = "bad" /\ Fault # "primary")
       THEN /\ phase' = "done" /\ result' = "transfer"
       ELSE /\ phase' = "resolve" /\ result' = result
    /\ UNCHANGED <<op, root, local, configured, winner, owned, event,
                   written, parentWrite, starts>>

\* Lay down the inherited value, then the configured one, then apply
\* the checkout. Caddy supplies only names that have no managed value.
Inherited == IF consulted /\ root = "verified" THEN "primary" ELSE "none"
Base == IF configured /\ (op = "run" \/ Fault = "list")
           /\ ~(Fault = "precedence" /\ Inherited # "none")
        THEN "static" ELSE Inherited
Managed == CASE local = "local" /\ Fault # "override" -> "local"
             [] local = "hidden" /\ Fault # "revive" -> "none"
             [] OTHER -> Base
Resolve ==
    /\ phase = "resolve" /\ phase' = "ready"
    /\ winner' = CASE op = "set" -> "none"
                   [] Managed # "none" -> Managed
                   [] Fault = "route" /\ local = "hidden" -> "none"
                   [] OTHER -> Absent
    /\ UNCHANGED <<op, root, local, configured, consulted, owned, event,
                   written, parentWrite, starts, result>>

Take ==
    /\ phase = "ready"
    /\ IF op = "list" \/ (op = "unset" /\ winner = "none" /\ Fault # "missing")
       THEN /\ phase' = "done" /\ owned' = FALSE
            /\ result' = IF op = "list" THEN "ok" ELSE "missing"
            /\ event' = event
       ELSE /\ phase' = "check" /\ owned' = TRUE /\ result' = result
            /\ event' \in {"same","changed","cancelled"}
    /\ UNCHANGED <<op, root, local, configured, consulted, winner,
                   written, parentWrite, starts>>

Finish ==
    /\ phase = "check" /\ phase' = "done"
    /\ IF event # "same" /\ Fault # event
       THEN /\ result' = IF Fault = "replay" THEN "transfer" ELSE event
            /\ UNCHANGED <<written, parentWrite, starts>>
       ELSE /\ result' = "ok"
            /\ starts' = IF op = "run" THEN 1 ELSE 0
            /\ parentWrite' = (Fault = "parent" /\ Linked /\ op = "unset")
            /\ written' = CASE op = "run" -> "none"
                          [] op = "set" -> "target"
                          [] Linked /\ Fault # "delete" -> "hidden"
                          [] Fault = "hide" -> "hidden"
                          [] OTHER -> "absent"
    /\ UNCHANGED <<op, root, local, configured, consulted, winner, owned, event>>
Next == Prepare \/ Resolve \/ Take \/ Finish
Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ op \in Ops /\ root \in Roots /\ local \in Local /\ configured \in BOOLEAN
    /\ phase \in {"prepare","resolve","ready","check","done"}
    /\ consulted \in BOOLEAN /\ owned \in BOOLEAN /\ parentWrite \in BOOLEAN
    /\ winner \in {"none","route","primary","static","local"}
    /\ event \in {"same","changed","cancelled"}
    /\ written \in {"none","target","hidden","absent"} /\ starts \in 0..1
    /\ result \in {"pending","transfer","missing","ok","changed","cancelled"}
ReadScope == phase # "prepare" => consulted = NeedsParent
Readable == Unsafe /\ phase # "prepare" => result = "transfer"
Resolution == ~Unsafe /\ phase \in {"ready","check","done"} => winner = Expected
NoMissingWrite == ~Unsafe /\ Miss => ~owned /\ written = "none"
LocalOnly == ~parentWrite
Edit == result = "ok" =>
    /\ (op = "unset" => written = IF Linked THEN "hidden" ELSE "absent")
    /\ (op = "set" => written = "target")
    /\ (op \in {"run","list"} => written = "none")
    /\ starts = IF op = "run" THEN 1 ELSE 0
Recheck == event # "same" => written = "none" /\ starts = 0 /\ result # "ok"
NoReplay == owned => result # "transfer"
=============================================================================
