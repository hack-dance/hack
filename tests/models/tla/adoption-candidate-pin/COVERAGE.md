# Adopted candidate pin model coverage (HACK-2905)

`CandidatePin.tla` checks what an adopted Compose project does with its
published `.hack/hack.project.json` after a user saves it. `hack config adopt`
pins the file's device, inode and content hash in the adoption receipt.

One active file with two contents (the published bytes, an edit) and two
identities (pinned, drifted). `Write` is any save: in place or rename-over,
identical or edited. `Reshape` turns it into a symlink or hard-linked file and
back. `Up` is any locked non-rollback operation (`hack up`, `down`, `exec`).
Rollback is three steps: the journal (`rolling-back`), the archive rename and
the originals' restore. A user may still save between the journal and the
archive; the archive step classifies what it finds, as a `--recover
--rollback` rerun does.

**Invariants:**

- `NoRunOnEditedBytes`: `Up` never runs the adopted runtime on edited bytes.
- `NoLostEdit`: after rolling back an edited file, its bytes are in the archive.
- `OriginalsRestored`: a finished rollback restored the originals and left no
  active candidate.

`positive` checks `Safe` (all three plus `TypeOK`).

| Configuration | Constants | Result |
| --- | --- | --- |
| `positive` | `UpGuard = "bytes"`, `KeepEdit = TRUE` | no error, 120 distinct states |
| `negative` | `Up` checks the pinned identity only | `NoRunOnEditedBytes` at `Up` after an in-place edit |
| `up-no-check` | `Up` checks nothing | `NoRunOnEditedBytes` at `Up` |
| `discard-edit` | rollback drops an edited file | `NoLostEdit` at `RollbackRestore` |
| `reachability` | positive constants, invariant `UpNeverRuns` | `UpNeverRuns` at `Up`: a run is reachable, so `NoRunOnEditedBytes` is not vacuous |

Witnesses are the violating states, listed in `scripts/lib/tla-runtime-models.ts`.

## Source mapping

| Model | Source (`src/lib/native-compose-adoption-generation.ts`) | Regression |
| --- | --- | --- |
| `Up` guard on bytes, re-pin on drift | `classifyActiveCandidate`, `repinActiveCandidate` (locked `withMutation`, `withLease`, `rollback`, `repairPublication`), `requireActiveCandidate` | `tests/native-compose-adoption-edited-candidate.test.ts`: identical rename-over save, edited bytes refuse up |
| `Up` refused on an edit | `E_LEGACY_ADOPTION_EDITED` from `requireActiveCandidate` | same file, closed sentence through `tryLegacyComposeAdoptedCommand` |
| `RollbackArchive` of an edit | `archiveCandidate` / `archiveEditedCandidate` to `originals/native.edited` | rollback in place, rename-over, CLI path output, interrupted rollback resume |
| `Reshape` refusals | `readNativeConfigImportSourceFile` (regular, one link, `O_NOFOLLOW`) and `readPrivate` (mode 0600) | symlink and hard-link cases, widened mode on identical bytes |

The state chart is `docs/diagrams/adoption-candidate-pin.mmd`, rendered beside it
as `.svg` with the docs site renderer (`scripts/docs/diagrams.ts`).

## Not covered

- Other pinned files (originals, staged `native.publish`, held
  `native.rollback`, the private snapshot, env inputs) keep their exact pins
  and are not modelled; the regressions check that they still refuse.
- A switch interrupted before `active` (the staged hard-link pair) is not
  modelled; it keeps its exact identity check.
- Concurrent writers during the locked re-pin are abstracted to one atomic
  step; the implementation repeats the observation before the journal commit.
- Filesystem durability, crashes inside `rename`, and a same-user adversary
  racing the archive rename are not modelled.
- PR 2's `--finish` is not modelled.
