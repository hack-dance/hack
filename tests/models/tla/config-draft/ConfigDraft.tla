---------------------------- MODULE ConfigDraft ----------------------------
(* The desktop Config edit model for one open file
   (apps/desktop/core/src/config_edit/buffer.rs).

   File contents are abstract version numbers. `disk` is the file, `base` is
   the version the user loaded, `draft` is the user's working copy. DELETED
   stands for a missing file.

   Safety:
   - NoBlindOverwrite: a save only replaces the version the user last saw
     (Base), the version they chose to replace with Keep mine, or, after
     Recreate, a missing file.
   - EditsKept: the user's latest edit is never dropped without their choice
     (Reload, Revert) or a successful save.
   - NoopWritesNothing: a save with nothing to change never writes.

   The model treats the save's compare and rename as one atomic step. The
   real save re-reads and compares, then renames; a writer that lands in that
   window is caught by the read after the rename, not prevented. See
   COVERAGE.md. *)
EXTENDS Naturals

CONSTANTS
    MaxEdits,               \* bound on user edits
    MaxOutside,             \* bound on outside writes and deletes
    RecheckBeforeSave,      \* save re-reads the disk (FALSE: trusts the last check)
    QuietReloadOnlyClean,   \* a quiet reload never replaces a dirty draft
    KeepMineBindsVersion,   \* Keep mine covers the version shown, not any version
    NoopSkips               \* an unchanged draft saves nothing

DELETED == 0
NONE == 0 - 1    \* no outside version pending / nothing armed
ANY == 0 - 2     \* Keep mine without a version (negative control)
NULL == 0 - 3    \* no pending user edit

VARIABLES disk, base, draft, outside, armed, chosen, checked, mine, next,
          edits, outsides, blind, bogus

vars == <<disk, base, draft, outside, armed, chosen, checked, mine, next,
          edits, outsides, blind, bogus>>

Versions == 0..(1 + MaxEdits + MaxOutside + MaxEdits)

TypeOK ==
    /\ disk \in Versions
    /\ base \in Versions
    /\ draft \in Versions
    /\ outside \in Versions \cup {NONE}
    /\ armed \in Versions \cup {NONE, ANY}
    /\ chosen \in Versions \cup {NONE}
    /\ checked \in Versions
    /\ mine \in Versions \cup {NULL}
    /\ blind \in BOOLEAN
    /\ bogus \in BOOLEAN

Dirty == draft # base \/ armed # NONE

Init ==
    /\ disk = 1 /\ base = 1 /\ draft = 1 /\ checked = 1
    /\ outside = NONE /\ armed = NONE /\ chosen = NONE /\ mine = NULL
    /\ next = 2 /\ edits = 0 /\ outsides = 0
    /\ blind = FALSE /\ bogus = FALSE

(* Form patch or Source keystroke. *)
Edit ==
    /\ edits < MaxEdits
    /\ draft' = next /\ mine' = next /\ next' = next + 1
    /\ edits' = edits + 1
    /\ UNCHANGED <<disk, base, outside, armed, chosen, checked, outsides, blind, bogus>>

OutsideWrite ==
    /\ outsides < MaxOutside
    /\ disk' = next /\ next' = next + 1 /\ outsides' = outsides + 1
    /\ UNCHANGED <<base, draft, outside, armed, chosen, checked, mine, edits, blind, bogus>>

OutsideDelete ==
    /\ outsides < MaxOutside /\ disk # DELETED
    /\ disk' = DELETED /\ outsides' = outsides + 1
    /\ UNCHANGED <<base, draft, outside, armed, chosen, checked, mine, next, edits, blind, bogus>>

(* check_disk / observe: file events, window focus, before a save. *)
Observe(d) ==
    IF d = base
    THEN \* Back at Base: nothing is left for Keep mine or Recreate to replace.
         /\ outside' = NONE /\ armed' = NONE /\ chosen' = NONE
         /\ UNCHANGED <<base, draft, mine>>
    ELSE IF d = armed
    THEN /\ outside' = NONE
         /\ UNCHANGED <<base, draft, armed, chosen, mine>>
    ELSE IF d = DELETED
    THEN \* Nothing on disk to conflict with; the draft stays.
         /\ outside' = NONE /\ armed' = NONE /\ chosen' = NONE
         /\ UNCHANGED <<base, draft, mine>>
    ELSE IF ~Dirty \/ ~QuietReloadOnlyClean
    THEN /\ base' = d /\ draft' = d /\ outside' = NONE /\ armed' = NONE
         /\ chosen' = NONE /\ UNCHANGED mine
    ELSE /\ outside' = d /\ armed' = NONE /\ chosen' = NONE
         /\ UNCHANGED <<base, draft, mine>>

Check ==
    /\ checked' = disk
    /\ Observe(disk)
    /\ UNCHANGED <<disk, next, edits, outsides, blind, bogus>>

Reload ==
    /\ outside # NONE
    /\ base' = outside /\ draft' = outside /\ mine' = NULL
    /\ outside' = NONE /\ armed' = NONE /\ chosen' = NONE
    /\ UNCHANGED <<disk, checked, next, edits, outsides, blind, bogus>>

KeepMine ==
    /\ outside # NONE
    /\ armed' = IF KeepMineBindsVersion THEN outside ELSE ANY
    /\ chosen' = outside
    /\ outside' = NONE
    /\ UNCHANGED <<disk, base, draft, checked, mine, next, edits, outsides, blind, bogus>>

(* Merge replays the user's edits onto the outside version: a new draft
   that still holds them. Whether the edits replay is abstracted as a
   choice; when they don't, Merge is off. *)
Merge ==
    /\ outside # NONE
    /\ base' = outside /\ draft' = next /\ next' = next + 1
    /\ mine' = IF mine = NULL THEN NULL ELSE next
    /\ outside' = NONE
    /\ UNCHANGED <<disk, armed, chosen, checked, edits, outsides, blind, bogus>>

Revert ==
    /\ Dirty
    /\ draft' = base /\ mine' = NULL /\ armed' = NONE /\ chosen' = NONE
    /\ UNCHANGED <<disk, base, outside, checked, next, edits, outsides, blind, bogus>>

(* Recreate from my edits: the next save may create the missing file. *)
(* The app offers Recreate once a check has seen the file missing. *)
Recreate ==
    /\ checked = DELETED /\ outside = NONE
    /\ armed' = DELETED /\ chosen' = DELETED
    /\ UNCHANGED <<disk, base, draft, outside, checked, mine, next, edits, outsides, blind, bogus>>

(* What the user saw and chose to replace: Base, or the version shown
   when they picked Keep mine (or the missing file, for Recreate). *)
Seen == {base} \cup (IF chosen = NONE THEN {} ELSE {chosen})

Save ==
    /\ outside = NONE
    /\ LET observed == IF RecheckBeforeSave THEN disk ELSE checked
           expected == IF armed = NONE THEN base ELSE armed
       IN IF observed # expected /\ armed # ANY
          THEN /\ checked' = observed
               /\ Observe(observed)
               /\ UNCHANGED <<disk, next, edits, outsides, blind, bogus>>
          ELSE IF ~Dirty /\ NoopSkips
          THEN UNCHANGED vars
          ELSE /\ blind' = (blind \/ disk \notin Seen)
               /\ bogus' = (bogus \/ ~Dirty)
               /\ disk' = draft /\ base' = draft /\ checked' = draft
               /\ mine' = NULL /\ armed' = NONE /\ chosen' = NONE /\ outside' = NONE
               /\ UNCHANGED <<draft, next, edits, outsides>>

Next ==
    \/ Edit \/ OutsideWrite \/ OutsideDelete \/ Check
    \/ Reload \/ KeepMine \/ Merge \/ Revert \/ Recreate \/ Save

Spec == Init /\ [][Next]_vars

NoBlindOverwrite == ~blind

EditsKept == mine # NULL => draft = mine

NoopWritesNothing == ~bogus
=============================================================================
