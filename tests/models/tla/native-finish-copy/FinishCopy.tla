---------------------------- MODULE FinishCopy ----------------------------
(***************************************************************************)
(* HACK-2905: `hack config adopt --finish` copies each adopted volume into *)
(* a new Hack-owned target, verifies it and then switches owners.          *)
(*                                                                         *)
(* `phase` is the adoption journal. `copying` and `verified` are the       *)
(* native owner's pending `seed`: never current, so no workload can mount  *)
(* a target (`seedNativeComposeCommandStorage`). `Switch` is the native    *)
(* receipt commit (current, stopped); it is the point of no return.       *)
(* `AbandonSeed` is `abandonNativeComposeUnusedSeed`. Every action is one  *)
(* durable step, so a crash is any prefix of a behavior: recovery is       *)
(* simply the next enabled action from the persisted state.               *)
(*                                                                         *)
(* Each constant is one guard of the implementation; a FALSE removes it   *)
(* for a negative control.                                                 *)
(***************************************************************************)
CONSTANTS
  SwitchNeedsVerify,     \* the native commit requires every target verified
  CompareManifest,       \* verification compares full manifests
  EmptyBeforeRecopy,     \* a resumed copy first empties the target
  RollbackGuard,         \* rollback only before the native commit
  FinishKeepsOriginals,  \* finish never deletes an original
  AbandonGuard,          \* abandon only an uncommitted, never-mounted seed
  NativeUpGuard          \* the native owner runs only once finish is written

Vols == {"v1", "v2"}

VARIABLES
  phase,          \* adoption journal phase
  tgt,            \* target volume content per original
  stale,          \* a target holds leftovers of an earlier attempt
  verified,       \* the target's manifest compare passed and was journaled
  orig,           \* original volumes; finish never touches them
  mounted,        \* a workload has mounted this target
  nativeCurrent,  \* the native receipt names the seed generation current
  runner,         \* which owner runs workloads now
  rollbackFrom,   \* history: phase a rollback started from
  removedMounted  \* history: a removal took a target a workload had mounted

vars == <<phase, tgt, stale, verified, orig, mounted, nativeCurrent, runner,
          rollbackFrom, removedMounted>>

\* Discovery selects the native owner only once the adoption says finished.
Owner == IF phase = "finished" THEN "native" ELSE "adopted"
Seeding == phase \in {"copying", "verified"}

TypeOK ==
  /\ phase \in {"active", "prepared", "copying", "verified", "switching",
                "finished"}
  /\ tgt \in [Vols -> {"absent", "expected", "empty", "partial", "full",
                       "dirty"}]
  /\ stale \in [Vols -> BOOLEAN]
  /\ verified \in [Vols -> BOOLEAN]
  /\ orig \in [Vols -> {"present", "deleted"}]
  /\ mounted \in [Vols -> BOOLEAN]
  /\ nativeCurrent \in BOOLEAN
  /\ runner \in {"none", "adopted", "native"}
  /\ rollbackFrom \in {"none", "prepared", "copying", "verified", "switching",
                       "finished"}
  /\ removedMounted \in BOOLEAN

Init ==
  /\ phase = "active"
  /\ tgt = [v \in Vols |-> "absent"]
  /\ stale = [v \in Vols |-> FALSE]
  /\ verified = [v \in Vols |-> FALSE]
  /\ orig = [v \in Vols |-> "present"]
  /\ mounted = [v \in Vols |-> FALSE]
  /\ nativeCurrent = FALSE
  /\ runner = "none"
  /\ rollbackFrom = "none"
  /\ removedMounted = FALSE

----------------------------------------------------------------------------
\* Workloads.
AdoptedUp ==
  /\ phase = "active" /\ runner = "none"
  /\ runner' = "adopted"
  /\ UNCHANGED <<phase, tgt, stale, verified, orig, mounted, nativeCurrent,
                 rollbackFrom, removedMounted>>

NativeUp ==
  /\ runner = "none" /\ nativeCurrent
  /\ (NativeUpGuard => phase = "finished")
  /\ runner' = "native"
  /\ mounted' = [v \in Vols |-> TRUE]
  /\ UNCHANGED <<phase, tgt, stale, verified, orig, nativeCurrent,
                 rollbackFrom, removedMounted>>

Down ==
  /\ runner # "none"
  /\ runner' = "none"
  /\ UNCHANGED <<phase, tgt, stale, verified, orig, mounted, nativeCurrent,
                 rollbackFrom, removedMounted>>

----------------------------------------------------------------------------
\* Finish: stopped check, then the native seed.
Prepare ==
  /\ phase = "active" /\ runner = "none"
  /\ phase' = "prepared"
  /\ UNCHANGED <<tgt, stale, verified, orig, mounted, nativeCurrent, runner,
                 rollbackFrom, removedMounted>>

BeginSeed ==
  /\ phase = "prepared"
  /\ phase' = "copying"
  /\ UNCHANGED <<tgt, stale, verified, orig, mounted, nativeCurrent, runner,
                 rollbackFrom, removedMounted>>

\* Create and enroll like a fresh native volume. An interrupted enrollment
\* leaves an Expected witness whose outcome is unknown.
Enroll(v) ==
  /\ phase = "copying" /\ tgt[v] = "absent"
  /\ \E outcome \in {"empty", "expected"} : tgt' = [tgt EXCEPT ![v] = outcome]
  /\ UNCHANGED <<phase, stale, verified, orig, mounted, nativeCurrent, runner,
                 rollbackFrom, removedMounted>>

\* Start the tar copy. Without emptying, a resumed copy writes over a
\* partial or finished earlier attempt.
StartCopy(v) ==
  /\ phase = "copying"
  /\ \/ tgt[v] = "empty"
     \/ ~EmptyBeforeRecopy /\ tgt[v] \in {"partial", "full", "dirty"}
  /\ tgt' = [tgt EXCEPT ![v] = "partial"]
  /\ stale' = [stale EXCEPT ![v] = stale[v] \/ tgt[v] # "empty"]
  /\ verified' = [verified EXCEPT ![v] = FALSE]
  /\ UNCHANGED <<phase, orig, mounted, nativeCurrent, runner, rollbackFrom,
                 removedMounted>>

FinishCopy(v) ==
  /\ phase = "copying" /\ tgt[v] = "partial"
  /\ tgt' = [tgt EXCEPT ![v] = IF stale[v] THEN "dirty" ELSE "full"]
  /\ UNCHANGED <<phase, stale, verified, orig, mounted, nativeCurrent, runner,
                 rollbackFrom, removedMounted>>

\* Resume: empty an enrolled target (its root and marker stay).
Empty(v) ==
  /\ phase = "copying" /\ tgt[v] \in {"partial", "full", "dirty"}
  /\ tgt' = [tgt EXCEPT ![v] = "empty"]
  /\ stale' = [stale EXCEPT ![v] = FALSE]
  /\ verified' = [verified EXCEPT ![v] = FALSE]
  /\ UNCHANGED <<phase, orig, mounted, nativeCurrent, runner, rollbackFrom,
                 removedMounted>>

\* Count and size alone accept leftovers; the manifest compare does not.
Verify(v) ==
  /\ phase = "copying" /\ ~verified[v]
  /\ tgt[v] \in (IF CompareManifest THEN {"full"} ELSE {"full", "dirty"})
  /\ verified' = [verified EXCEPT ![v] = TRUE]
  /\ UNCHANGED <<phase, tgt, stale, orig, mounted, nativeCurrent, runner,
                 rollbackFrom, removedMounted>>

AllVerified ==
  /\ phase = "copying" /\ \A v \in Vols : verified[v]
  /\ phase' = "verified"
  /\ UNCHANGED <<tgt, stale, verified, orig, mounted, nativeCurrent, runner,
                 rollbackFrom, removedMounted>>

\* The native receipt commits the seed current and stopped.
Switch ==
  /\ IF SwitchNeedsVerify THEN phase = "verified" ELSE Seeding
  /\ phase' = "switching"
  /\ nativeCurrent' = TRUE
  /\ UNCHANGED <<tgt, stale, verified, orig, mounted, runner, rollbackFrom,
                 removedMounted>>

WriteFinished ==
  /\ phase = "switching"
  /\ phase' = "finished"
  /\ orig' = IF FinishKeepsOriginals THEN orig ELSE [v \in Vols |-> "deleted"]
  /\ UNCHANGED <<tgt, stale, verified, mounted, nativeCurrent, runner,
                 rollbackFrom, removedMounted>>

----------------------------------------------------------------------------
\* Remove every target this seed created and return the native owner to a
\* fresh instance. Shared by abandon-for-retry and rollback.
RemoveTargets ==
  /\ tgt' = [v \in Vols |-> "absent"]
  /\ stale' = [v \in Vols |-> FALSE]
  /\ verified' = [v \in Vols |-> FALSE]
  /\ mounted' = [v \in Vols |-> FALSE]
  /\ removedMounted' =
       (removedMounted \/ \E v \in Vols : mounted[v] /\ tgt[v] # "absent")
  /\ nativeCurrent' = FALSE

\* Needed after an Expected enrollment: the fixed target names cannot be
\* re-chosen, so the unused targets go and the seed starts again.
AbandonSeed ==
  /\ runner = "none"
  /\ IF AbandonGuard THEN Seeding /\ ~nativeCurrent ELSE phase # "active"
  /\ RemoveTargets
  /\ phase' = "copying"
  /\ UNCHANGED <<orig, runner, rollbackFrom>>

\* `--recover --rollback`: abandon the seed and stay adopted.
Rollback ==
  /\ runner = "none"
  /\ IF RollbackGuard
       THEN phase \in {"prepared", "copying", "verified"}
       ELSE phase # "active"
  /\ RemoveTargets
  /\ phase' = "active"
  /\ rollbackFrom' = phase
  /\ UNCHANGED <<orig, runner>>

Next ==
  \/ AdoptedUp \/ NativeUp \/ Down
  \/ Prepare \/ BeginSeed \/ AllVerified \/ Switch \/ WriteFinished
  \/ AbandonSeed \/ Rollback
  \/ \E v \in Vols :
       Enroll(v) \/ StartCopy(v) \/ FinishCopy(v) \/ Empty(v) \/ Verify(v)

Spec == Init /\ [][Next]_vars

----------------------------------------------------------------------------
NoHalfCopiedVolumeUsed ==
  \A v \in Vols : mounted[v] => tgt[v] = "full" /\ verified[v]

OriginalsNeverDeletedByFinish == \A v \in Vols : orig[v] = "present"

\* Covers NoRollbackAfterFinished.
NoRollbackAfterSwitching == rollbackFrom \notin {"switching", "finished"}

OneOwner == runner \in {"none", Owner}

AbandonOnlyUnused == ~removedMounted

Safe ==
  /\ TypeOK
  /\ NoHalfCopiedVolumeUsed
  /\ OriginalsNeverDeletedByFinish
  /\ NoRollbackAfterSwitching
  /\ OneOwner
  /\ AbandonOnlyUnused

\* Reachability control: a finished copy runs under the native owner.
NeverRunsNative == runner # "native"
=============================================================================
