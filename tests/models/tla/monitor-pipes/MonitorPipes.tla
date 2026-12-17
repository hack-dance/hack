-------------------------- MODULE MonitorPipes --------------------------
EXTENDS Naturals

\* One successful startup A and a concurrent start, run or exec B share a
\* CLOEXEC pipe created for A. Each fork copies the calling process's writers.
CONSTANT Bug
VARIABLES monitor, child, needsPid, reported, writers, eof, status, result
vars == <<monitor, child, needsPid, reported, writers, eof, status, result>>
Exited == child = "exited"
OwnWriters == {"agent", "owner"}
Inherit(from, to) == IF from \in writers THEN writers \cup {to} ELSE writers
Init ==
    /\ monitor = "absent" /\ child = "absent"
    /\ needsPid \in BOOLEAN /\ reported = FALSE
    /\ writers = OwnWriters /\ eof = FALSE
    /\ status = "none" /\ result = "none"

CloseOwner(w) ==
    /\ w \in OwnWriters /\ w \in writers
    /\ writers' = writers \ {w}
    /\ UNCHANGED <<monitor, child, needsPid, reported, eof, status, result>>
ForkMonitor ==
    /\ monitor = "absent" /\ monitor' = "setup"
    /\ writers' = Inherit("agent", "monitor")
    /\ UNCHANGED <<child, needsPid, reported, eof, status, result>>
ForkChild ==
    /\ monitor = "setup" /\ child = "absent" /\ child' = "setup"
    /\ writers' = Inherit("monitor", "child")
    /\ UNCHANGED <<monitor, needsPid, reported, eof, status, result>>
Report ==
    /\ needsPid /\ ~reported /\ child # "absent" /\ monitor = "setup"
    /\ reported' = TRUE
    /\ UNCHANGED <<monitor, child, needsPid, writers, eof, status, result>>
Wait ==
    /\ monitor = "setup" /\ child # "absent"
    /\ (~needsPid \/ reported \/ Bug = "report")
    /\ writers' = IF Bug = "retain" THEN writers ELSE writers \ {"monitor"}
    /\ monitor' = "waiting"
    /\ UNCHANGED <<child, needsPid, reported, eof, status, result>>
Exec ==
    /\ child = "setup" /\ child' = "live"
    /\ writers' = writers \ {"child"}
    /\ UNCHANGED <<monitor, needsPid, reported, eof, status, result>>
Exit ==
    /\ child \in {"setup", "live"} /\ child' = "exited"
    /\ status' \in {"success", "failure", "signal"}
    /\ writers' = writers \ {"child"}
    /\ UNCHANGED <<monitor, needsPid, reported, eof, result>>
Reap ==
    /\ monitor = "waiting" /\ Exited
    /\ monitor' = "reaped"
    /\ result' = IF Bug = "status" THEN "success" ELSE status
    /\ writers' = writers \ {"monitor"}
    /\ UNCHANGED <<child, needsPid, reported, eof, status>>
Observe ==
    /\ ~eof /\ (writers = {} \/ (Bug = "early" /\ writers = {"child"}))
    /\ eof' = TRUE
    /\ UNCHANGED <<monitor, child, needsPid, reported, writers, status, result>>

Next == (\E w \in OwnWriters : CloseOwner(w)) \/ ForkMonitor \/ ForkChild
        \/ Report \/ Wait \/ Exec \/ Exit \/ Reap \/ Observe
Spec == Init /\ [][Next]_vars
AvailableWhileLive == monitor = "waiting" /\ child = "live" /\ writers \intersect OwnWriters = {}
                      => writers = {}
NoMonitorWriter == monitor = "waiting" => "monitor" \notin writers
ReportFirst == (needsPid /\ monitor \in {"waiting", "reaped"}) => reported
OnlyEOF == eof => writers = {}
PreserveStatus == result # "none" => Exited /\ result = status
=========================================================================
