--------------------------- MODULE CandidatePin ---------------------------
(* The published candidate of an adopted Compose project (HACK-2905).
   `hack config adopt` publishes .hack/hack.project.json and pins its
   identity (dev, ino) and content hash in the adoption receipt.

   - bytes: the active file's content, the published bytes or an edit, or
     absent once rollback archived it (or the file vanished).
   - ident: whether its dev/ino still equal the pin ("drifted" after an
     editor's rename-over save).
   - shape: "regular" (one link, not a symlink, private) or "linked" (a
     symlink or an extra hard link). A linked file is never accepted.
   - held: the published-bytes archive (native.rollback).
   - editSlot: the edit archive (native.edited): empty, the journaled edit,
     or a foreign file (one that was already there or replaced the edit).
   - record: the receipt journals the exact edit before it is archived.

   Write models any user save: in place (identity kept) or rename-over
   (identity drifts), with the published bytes or an edit. Vanish deletes the
   active file. Foreign puts an unrelated file in the edit slot. Up is any
   locked non-rollback operation (up, down, exec): it runs only on the
   published bytes, re-pinning drift. Rollback journals rolling-back,
   journals the edit record, archives the active file, then restores the
   originals; each step can be retried after a crash, and the user may still
   write between steps.

   Negative controls: UpGuard = "identity" (accept a file whose dev/ino still
   match, ignoring bytes) or "none"; KeepEdit = FALSE with Archive = "none"
   (rollback discards an edit and restores without proof); Archive =
   "unbound" (any file in the edit slot counts as the archived edit). *)
EXTENDS Naturals

CONSTANTS UpGuard, KeepEdit, Archive

VARIABLES bytes, ident, shape, phase, held, editSlot, record, originals,
          ranBytes, rolledFrom, reported, lastUp

vars == <<bytes, ident, shape, phase, held, editSlot, record, originals,
          ranBytes, rolledFrom, reported, lastUp>>

Init ==
  /\ bytes = "published"
  /\ ident = "pinned"
  /\ shape = "regular"
  /\ phase = "active"
  /\ held = "empty"
  /\ editSlot = "empty"
  /\ record = FALSE
  /\ originals = "held"
  /\ ranBytes = "none"
  /\ rolledFrom = "none"
  /\ reported = FALSE
  /\ lastUp = "none"

Present == bytes # "absent"
Open == phase \in {"active", "rollingBack"}

\* A user save: published bytes (identical save) or an edit, in place or
\* rename-over. Possible until rollback archives the file.
Write ==
  /\ Present
  /\ Open
  /\ \E b \in {"published", "edited"}, i \in {"pinned", "drifted"} :
       /\ bytes' = b
       /\ ident' = i
  /\ UNCHANGED <<shape, phase, held, editSlot, record, originals, ranBytes,
                 rolledFrom, reported, lastUp>>

\* Replace it with a symlink or give it an extra link, or undo that.
Reshape ==
  /\ Present
  /\ Open
  /\ shape' = IF shape = "regular" THEN "linked" ELSE "regular"
  /\ UNCHANGED <<bytes, ident, phase, held, editSlot, record, originals,
                 ranBytes, rolledFrom, reported, lastUp>>

\* The active file disappears for a reason unrelated to rollback.
Vanish ==
  /\ Present
  /\ Open
  /\ bytes' = "absent"
  /\ UNCHANGED <<ident, shape, phase, held, editSlot, record, originals,
                 ranBytes, rolledFrom, reported, lastUp>>

\* An unrelated file is in the edit slot: already there, or it replaced the
\* archived edit after an interrupted archival.
Foreign ==
  /\ Open
  /\ editSlot # "foreign"
  /\ editSlot' = "foreign"
  /\ UNCHANGED <<bytes, ident, shape, phase, held, record, originals,
                 ranBytes, rolledFrom, reported, lastUp>>

UpAdmits ==
  /\ shape = "regular"
  /\ CASE UpGuard = "bytes" -> bytes = "published"
       [] UpGuard = "identity" -> ident = "pinned" /\ Present
       [] OTHER -> Present

\* Up: identical bytes run, drift is re-pinned under the lock; anything else
\* refuses (an edit with the way-out sentence) and changes nothing else.
Up ==
  /\ phase = "active"
  /\ IF UpAdmits
       THEN /\ ranBytes' = bytes
            /\ ident' = "pinned"
            /\ lastUp' = "ran"
       ELSE /\ lastUp' = IF bytes = "edited" THEN "refusedEdited" ELSE "refused"
            /\ UNCHANGED <<ranBytes, ident>>
  /\ UNCHANGED <<bytes, shape, phase, held, editSlot, record, originals,
                 rolledFrom, reported>>

\* Rollback's journal: a linked file refuses before the journal.
RollbackJournal ==
  /\ phase = "active"
  /\ Present
  /\ shape = "regular"
  /\ phase' = "rollingBack"
  /\ UNCHANGED <<bytes, ident, shape, held, editSlot, record, originals,
                 ranBytes, rolledFrom, reported, lastUp>>

\* Journal (or clear) the exact edit before archiving; never while the edit
\* slot is occupied.
RollbackRecord ==
  /\ Archive = "bound"
  /\ phase = "rollingBack"
  /\ Present
  /\ shape = "regular"
  /\ editSlot = "empty"
  /\ record # (bytes = "edited")
  /\ record' = (bytes = "edited")
  /\ UNCHANGED <<bytes, ident, shape, phase, held, editSlot, originals,
                 ranBytes, rolledFrom, reported, lastUp>>

\* Archive the active file by one rename (identical bytes re-pinned first).
RollbackArchive ==
  /\ phase = "rollingBack"
  /\ Present
  /\ shape = "regular"
  /\ editSlot = "empty"
  /\ held = "empty"
  /\ Archive = "bound" => record = (bytes = "edited")
  /\ IF bytes = "published"
       THEN /\ held' = "published"
            /\ UNCHANGED editSlot
       ELSE /\ editSlot' = IF KeepEdit THEN "edited" ELSE "empty"
            /\ UNCHANGED held
  /\ rolledFrom' = bytes
  /\ bytes' = "absent"
  /\ ident' = "pinned"
  /\ UNCHANGED <<shape, phase, record, originals, ranBytes, reported, lastUp>>

\* Restore with no active file: only proof of archival admits it.
RestoreAdmits ==
  CASE Archive = "bound" ->
         \/ record /\ editSlot = "edited" /\ held = "empty"
         \/ ~record /\ held = "published"
    [] Archive = "unbound" -> editSlot # "empty" \/ held = "published"
    [] OTHER -> TRUE

RollbackRestore ==
  /\ phase = "rollingBack"
  /\ ~Present
  /\ RestoreAdmits
  /\ originals' = "restored"
  /\ phase' = "rolledBack"
  /\ reported' = CASE Archive = "bound" -> record
                   [] Archive = "unbound" -> editSlot # "empty"
                   [] OTHER -> rolledFrom = "edited"
  /\ UNCHANGED <<bytes, ident, shape, held, editSlot, record, ranBytes,
                 rolledFrom, lastUp>>

Next == Write \/ Reshape \/ Vanish \/ Foreign \/ Up \/ RollbackJournal
          \/ RollbackRecord \/ RollbackArchive \/ RollbackRestore

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ bytes \in {"published", "edited", "absent"}
  /\ ident \in {"pinned", "drifted"}
  /\ shape \in {"regular", "linked"}
  /\ phase \in {"active", "rollingBack", "rolledBack"}
  /\ held \in {"empty", "published"}
  /\ editSlot \in {"empty", "edited", "foreign"}
  /\ record \in BOOLEAN
  /\ originals \in {"held", "restored"}
  /\ ranBytes \in {"none", "published", "edited"}
  /\ rolledFrom \in {"none", "published", "edited"}
  /\ reported \in BOOLEAN
  /\ lastUp \in {"none", "ran", "refused", "refusedEdited"}

\* Up never runs the adopted runtime on edited bytes.
NoRunOnEditedBytes == ranBytes # "edited"

\* After rollback of an edited file, its bytes are in the archive.
NoLostEdit == (phase = "rolledBack" /\ rolledFrom = "edited") => editSlot = "edited"

\* Rollback reports a preserved edit only when the archive is that edit.
ArchiveIsTheEdit == (phase = "rolledBack" /\ reported) => editSlot = "edited"

\* A finished rollback restored the originals and left no active candidate.
OriginalsRestored == phase = "rolledBack" => (originals = "restored" /\ bytes = "absent")

Safe == TypeOK /\ NoRunOnEditedBytes /\ NoLostEdit /\ ArchiveIsTheEdit /\ OriginalsRestored

\* Reachability: Up does run (NoRunOnEditedBytes is not vacuous).
UpNeverRuns == ranBytes = "none"

\* Reachability: a rollback does report a preserved edit.
NeverReportsEdit == ~(phase = "rolledBack" /\ reported)
=============================================================================
