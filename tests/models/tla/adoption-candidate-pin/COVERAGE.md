# Adopted candidate pin model coverage (HACK-2905)

`CandidatePin.tla` checks what an adopted Compose project does with its
published `.hack/hack.project.json` after a user saves it. `hack config adopt`
pins the file's device, inode and content hash in the adoption receipt.

One active file with two contents (the published bytes, an edit) and two
identities (pinned, drifted). `Write` is any save: in place or rename-over,
identical or edited. `Reshape` turns it into a symlink or hard-linked file and
back. `Vanish` deletes it. `Foreign` puts an unrelated file in the edit archive
slot (`native.edited`): one that was already there, or one that replaced the
archived edit. `Up` is any locked non-rollback operation (`hack up`, `down`,
`exec`). Rollback is four steps: the journal (`rolling-back`), the edit record
(`RollbackRecord`, the receipt's `publication.edited`), the archive rename and
the originals' restore. A user may still save between steps; each step
classifies what it finds, as a `--recover --rollback` rerun does. With no
active file, restore needs proof: the record plus an edit slot holding that
edit, or no record plus the held published bytes.

**Invariants:**

- `NoRunOnEditedBytes`: `Up` never runs the adopted runtime on edited bytes.
- `NoLostEdit`: after rolling back an edited file, its bytes are in the archive.
- `ArchiveIsTheEdit`: rollback reports a preserved edit only when the edit
  slot holds that edit, never a foreign file.
- `OriginalsRestored`: a finished rollback restored the originals and left no
  active candidate.

`positive` checks `Safe` (all three plus `TypeOK`).

| Configuration | Constants | Result |
| --- | --- | --- |
| `positive` | `UpGuard = "bytes"`, `KeepEdit = TRUE`, `Archive = "bound"` | no error, 474 distinct states |
| `negative` | `Up` checks the pinned identity only | `NoRunOnEditedBytes` at `Up` after an in-place edit |
| `up-no-check` | `Up` checks nothing | `NoRunOnEditedBytes` at `Up` |
| `discard-edit` | rollback drops an edit and restores without proof (`Archive = "none"`) | `NoLostEdit` at `RollbackRestore` |
| `unbound-archive` | any file in the edit slot counts as archived (`Archive = "unbound"`) | `ArchiveIsTheEdit` at `RollbackRestore` with a foreign file |
| `reachability` | positive constants, invariant `UpNeverRuns` | `UpNeverRuns` at `Up`: a run is reachable, so `NoRunOnEditedBytes` is not vacuous |
| `edit-reported` | positive constants, invariant `NeverReportsEdit` | `NeverReportsEdit` at `RollbackRestore`: a preserved edit is reachable, so `ArchiveIsTheEdit` is not vacuous |

Witnesses are the violating states, listed in `scripts/lib/tla-runtime-models.ts`.

## Source mapping

| Model | Source (`src/lib/native-compose-adoption-generation.ts`) | Regression |
| --- | --- | --- |
| `Up` guard on bytes, re-pin on drift | `classifyActiveCandidate`, `repinActiveCandidate` (locked `withMutation`, `withLease`, `rollback`, `repairPublication`), `requireActiveCandidate` | `tests/native-compose-adoption-edited-candidate.test.ts`: identical rename-over save, edited bytes refuse up |
| `Up` refused on an edit | `E_LEGACY_ADOPTION_EDITED` from `requireActiveCandidate` | same file, closed sentence through `tryLegacyComposeAdoptedCommand` |
| `RollbackRecord` | `journalEditedCandidate` writes `publication.edited` (dev, ino, hash, mode, nlink) with `save()` | rollback journals the exact edit |
| `RollbackArchive` of an edit | `archiveCandidate` / `archiveEditedCandidate` to `originals/native.edited`, matched to the record before and after the rename | rollback in place, rename-over, CLI path output |
| `RollbackRestore` with no active file | `editedAlreadyArchived` / `requireJournaledEdit`; without a record `finishArchivedCandidate` requires `native.rollback` | interrupted resume at both record boundaries; unrelated `native.edited`; archive replaced (bytes, inode) |
| `Reshape` refusals | `readNativeConfigImportSourceFile` (regular, one link, `O_NOFOLLOW`) and `readPrivate` (mode 0600) | symlink and hard-link cases, widened mode on identical bytes |

The state chart is `docs/diagrams/adoption-candidate-pin.mmd`, rendered beside it
as `.svg` with the docs site renderer (`scripts/docs/diagrams.ts`).

## Not covered

- Other pinned files (originals, staged `native.publish`, held
  `native.rollback`, the private snapshot, env inputs) keep their exact pins
  and are not modelled; the regressions check that they still refuse.
- A switch interrupted before `active` (the staged hard-link pair) is not
  modelled; it keeps its exact identity check.
- Concurrent writers during the locked re-pin or edit record are abstracted to
  one atomic step; the implementation repeats the observation before the
  journal commit. A different edit after the record (one edit value here) is
  re-recorded by the implementation while the slot is empty.
- Filesystem durability, crashes inside `rename`, and a same-user adversary
  racing the archive rename are not modelled.
- PR 2's `--finish` is not modelled.
