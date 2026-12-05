--------------------------- MODULE CandidatePin ---------------------------
(* The published candidate of an adopted Compose project (HACK-2905).
   `hack config adopt` publishes .hack/hack.project.json and pins its
   identity (dev, ino) and content hash in the adoption receipt.

   - bytes: the active file's content, the published bytes or an edit, or
     absent once rollback archived it.
   - ident: whether its dev/ino still equal the pin ("drifted" after an
     editor's rename-over save).
   - shape: "regular" (one link, not a symlink, private) or "linked" (a
     symlink or an extra hard link). A linked file is never accepted.

   Write models any user save: in place (identity kept) or rename-over
   (identity drifts), with the published bytes or an edit. Up is any locked
   non-rollback operation (up, down, exec): it runs only on the published
   bytes, re-pinning drift. Rollback is journaled, then the active file is
   archived (published bytes as native.rollback, an edit as native.edited),
   then the originals are restored. The user may still write between the
   journal and the archive step; the archive step classifies what it finds,
   as a `--recover --rollback` rerun does.

   Negative controls: UpGuard = "identity" (accept a file whose dev/ino still
   match, as the pre-HACK-2905 check did for ident but ignoring bytes) or
   "none"; KeepEdit = FALSE (rollback discards an edited file). *)
EXTENDS Naturals, FiniteSets

CONSTANTS UpGuard, KeepEdit

VARIABLES bytes, ident, shape, phase, archive, originals, ranBytes,
          rolledFrom, lastUp

vars == <<bytes, ident, shape, phase, archive, originals, ranBytes,
          rolledFrom, lastUp>>

Init ==
  /\ bytes = "published"
  /\ ident = "pinned"
  /\ shape = "regular"
  /\ phase = "active"
  /\ archive = {}
  /\ originals = "held"
  /\ ranBytes = "none"
  /\ rolledFrom = "none"
  /\ lastUp = "none"

Present == bytes # "absent"

\* A user save: published bytes (identical save) or an edit, in place or
\* rename-over. Possible until rollback archives the file.
Write ==
  /\ Present
  /\ phase \in {"active", "rollingBack"}
  /\ \E b \in {"published", "edited"}, i \in {"pinned", "drifted"} :
       /\ bytes' = b
       /\ ident' = i
  /\ UNCHANGED <<shape, phase, archive, originals, ranBytes, rolledFrom, lastUp>>

\* Replace it with a symlink or give it an extra link, or undo that.
Reshape ==
  /\ Present
  /\ phase \in {"active", "rollingBack"}
  /\ shape' = IF shape = "regular" THEN "linked" ELSE "regular"
  /\ UNCHANGED <<bytes, ident, phase, archive, originals, ranBytes, rolledFrom, lastUp>>

UpAdmits ==
  /\ shape = "regular"
  /\ CASE UpGuard = "bytes" -> bytes = "published"
       [] UpGuard = "identity" -> ident = "pinned"
       [] OTHER -> TRUE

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
  /\ UNCHANGED <<bytes, shape, phase, archive, originals, rolledFrom>>

\* Rollback's journal: a linked file refuses before the journal.
RollbackJournal ==
  /\ phase = "active"
  /\ shape = "regular"
  /\ phase' = "rollingBack"
  /\ UNCHANGED <<bytes, ident, shape, archive, originals, ranBytes, rolledFrom, lastUp>>

\* Archive the active file by one rename (identical bytes re-pinned first).
RollbackArchive ==
  /\ phase = "rollingBack"
  /\ Present
  /\ shape = "regular"
  /\ archive' = IF bytes = "published" THEN archive \cup {"published"}
                ELSE IF KeepEdit THEN archive \cup {"edited"} ELSE archive
  /\ rolledFrom' = bytes
  /\ bytes' = "absent"
  /\ ident' = "pinned"
  /\ UNCHANGED <<shape, phase, originals, ranBytes, lastUp>>

RollbackRestore ==
  /\ phase = "rollingBack"
  /\ ~Present
  /\ originals' = "restored"
  /\ phase' = "rolledBack"
  /\ UNCHANGED <<bytes, ident, shape, archive, ranBytes, rolledFrom, lastUp>>

Next == Write \/ Reshape \/ Up \/ RollbackJournal \/ RollbackArchive \/ RollbackRestore

Spec == Init /\ [][Next]_vars

TypeOK ==
  /\ bytes \in {"published", "edited", "absent"}
  /\ ident \in {"pinned", "drifted"}
  /\ shape \in {"regular", "linked"}
  /\ phase \in {"active", "rollingBack", "rolledBack"}
  /\ archive \subseteq {"published", "edited"}
  /\ Cardinality(archive) <= 1
  /\ originals \in {"held", "restored"}
  /\ ranBytes \in {"none", "published", "edited"}
  /\ rolledFrom \in {"none", "published", "edited"}
  /\ lastUp \in {"none", "ran", "refused", "refusedEdited"}

\* Up never runs the adopted runtime on edited bytes.
NoRunOnEditedBytes == ranBytes # "edited"

\* After rollback of an edited file, its bytes are in the archive.
NoLostEdit == (phase = "rolledBack" /\ rolledFrom = "edited") => "edited" \in archive

\* A finished rollback restored the originals and left no active candidate.
OriginalsRestored == phase = "rolledBack" => (originals = "restored" /\ bytes = "absent")

Safe == TypeOK /\ NoRunOnEditedBytes /\ NoLostEdit /\ OriginalsRestored

\* Reachability: Up does run (NoRunOnEditedBytes is not vacuous).
UpNeverRuns == ranBytes = "none"
=============================================================================
