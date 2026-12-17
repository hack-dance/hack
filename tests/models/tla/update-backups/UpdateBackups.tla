-------------------------- MODULE UpdateBackups --------------------------
(* One previous backup holds assets. "expired" means that its receipt, age
   and retention rank would otherwise allow deletion. Root and nested links
   can both refer to the only copy of a custom file in that backup. *)
CONSTANT Fault
VARIABLES live, receipt, copy, step, retried
vars == <<live, receipt, copy, step, retried>>
Paths == {"missing", "link", "nested", "valid"}
Init == /\ live \in Paths
        /\ receipt \in {"expired", "protected", "displaced"}
        /\ copy = "saved" /\ step = "recover" /\ retried = FALSE

(* The sole verified displaced tree can move back under the update lock. *)
Recover == /\ step = "recover"
           /\ IF live = "missing" /\ receipt = "displaced" /\ copy = "saved"
                 THEN /\ live' = "valid" /\ copy' = "restored"
                 ELSE UNCHANGED <<live, copy>>
           /\ step' = IF Fault = "early" THEN "sample" ELSE "root"
           /\ UNCHANGED <<receipt, retried>>
Root == /\ step = "root"
        /\ step' = IF live = "link" THEN "refused" ELSE "walk"
        /\ UNCHANGED <<live, receipt, copy, retried>>
Walk == /\ step = "walk"
        /\ step' = IF live = "nested" THEN "refused" ELSE "sample"
        /\ UNCHANGED <<live, receipt, copy, retried>>

(* The root can disappear or become a link before the cleanup lstat.
   No further live tree substitution after this sample is assumed. *)
Sample == /\ step = "sample"
          /\ live' \in IF live = "valid" THEN {"valid", "missing", "link"} ELSE {live}
          /\ step' = "plan"
          /\ UNCHANGED <<receipt, copy, retried>>
Plan == /\ step = "plan"
        /\ step' = IF /\ copy = "saved" /\ receipt = "expired"
                      /\ (live \in {"valid", "nested"} \/ (Fault = "presence" /\ live = "link"))
                   THEN "selected" ELSE "kept"
        /\ UNCHANGED <<live, receipt, copy, retried>>

(* The backup directory can be replaced between selection and final lstat. *)
Recheck == /\ step = "selected"
           /\ copy' \in {"saved", "foreign"}
           /\ step' = IF copy' = "saved" \/ Fault = "identity" THEN "remove" ELSE "kept"
           /\ UNCHANGED <<live, receipt, retried>>
Remove == /\ step = "remove"
          /\ copy' = IF copy = "foreign" THEN "foreignRemoved" ELSE "removed"
          /\ step' = "done"
          /\ UNCHANGED <<live, receipt, retried>>
Retry == /\ ~retried /\ step \in {"root", "walk", "sample", "plan", "selected", "remove"}
         /\ step' = "recover" /\ retried' = TRUE
         /\ UNCHANGED <<live, receipt, copy>>
Next == Recover \/ Root \/ Walk \/ Sample \/ Plan \/ Recheck \/ Remove \/ Retry
Spec == Init /\ [][Next]_vars

TypeOK == /\ live \in Paths /\ receipt \in {"expired", "protected", "displaced"}
          /\ copy \in {"saved", "foreign", "restored", "removed", "foreignRemoved"}
          /\ step \in {"recover", "root", "walk", "sample", "plan", "selected",
                        "remove", "kept", "refused", "done"} /\ retried \in BOOLEAN
KeepOnlyCopy == copy = "removed" => live = "valid" /\ receipt = "expired"
KeepReplacement == copy # "foreignRemoved"
NoExpiry == copy # "removed"
NoRestoreRetry == ~(copy = "restored" /\ retried /\ step = "kept" /\ live = "valid")
=============================================================================
