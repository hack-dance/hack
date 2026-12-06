# Finish copy model coverage (HACK-2905)

`FinishCopy.tla` checks `hack config adopt --finish` by copying: each adopted
volume is copied into a new Hack-owned target, verified, and only then does
the native owner take over. Two originals, two targets.

`phase` is the adoption journal. While it is `copying` or `verified`, the
native owner's receipt holds a pending `seed` that was never current. `Switch`
is the native receipt commit ("current, stopped") and is the point of no
return. Every action is one durable step, so a crash is any prefix of a
behavior and recovery is the next enabled action from the saved state:

- `Enroll` creates and enrolls a target like a fresh native volume. An
  interrupted enrollment leaves an `expected` witness whose outcome is unknown;
  only `AbandonSeed` gets past it.
- `StartCopy` and `FinishCopy` split the tar copy, so a cut-off copy leaves a
  `partial` target. A resumed copy without `Empty` writes over an earlier
  attempt and can leave leftovers (`dirty`).
- `Verify` is the manifest compare (`CompareManifest`); without it, count and
  size checks accept leftovers.
- `AbandonSeed` removes every target this seed created and resets the native
  owner; `Rollback` does the same and returns the project to `active`.
- `NativeUp` mounts the targets; `AdoptedUp` runs the original containers.

**Invariants:**

- `NoHalfCopiedVolumeUsed`: a workload mounts a target only when it is a full,
  verified copy.
- `OriginalsNeverDeletedByFinish`: no original volume is ever deleted.
- `NoRollbackAfterSwitching`: no rollback starts once the native commit has
  happened (covers `NoRollbackAfterFinished`).
- `OneOwner`: the owner running workloads is the one discovery selects; the
  native owner runs only after `finished`.
- `AbandonOnlyUnused`: a removal never takes a target a workload mounted.

`FinishedNeverPinRefused` is left to PR 2b, which adds the `finished` adoption
phase and its discovery; this model has no adoption pin.

`positive` checks `Safe` (all five plus `TypeOK`).

| Configuration | Guard removed | Result |
| --- | --- | --- |
| `positive` | none | no error, 176 distinct states |
| `negative` | `SwitchNeedsVerify = FALSE`: commit before verification | `NoHalfCopiedVolumeUsed`: the native owner mounts unverified targets |
| `recopy-no-compare` | `EmptyBeforeRecopy = FALSE`, `CompareManifest = FALSE` | `NoHalfCopiedVolumeUsed`: a target with leftovers is mounted |
| `recopy-compared` | `EmptyBeforeRecopy = FALSE` only | no error, 288 distinct states: the manifest compare alone catches leftovers |
| `rollback-after-switch` | `RollbackGuard = FALSE` | `NoRollbackAfterSwitching` |
| `finish-deletes-original` | `FinishKeepsOriginals = FALSE` | `OriginalsNeverDeletedByFinish` |
| `abandon-mounted` | `AbandonGuard = FALSE`: abandon after the commit | `AbandonOnlyUnused`: a mounted target is removed |
| `native-before-finished` | `NativeUpGuard = FALSE` | `OneOwner`: the native owner runs while the adoption still owns the project |
| `reachability` | none, invariant `NeverRunsNative` | violated: a finished copy does run, so the invariants are not vacuous |

Witnesses are the violating states, listed in `scripts/lib/tla-runtime-models.ts`.
Each negative control was run three times with the runner's two workers and
failed its named invariant every time.

## Source mapping

| Model | Source | Regression |
| --- | --- | --- |
| `BeginSeed`, `Enroll` | `seedNativeComposeCommandStorage` in `native-compose-command-storage.ts`: cold-absence check, `initial-create` enrollment through the Docker witness carrier; pending operation `seed` in `native-compose-generation.ts` | `native-compose-storage-seed.test.ts`: each fill follows its own enrollment |
| `StartCopy`, `FinishCopy`, `Empty` | `createNativeComposeFinishCopy` in `native-compose-finish-copy.ts`: copy only into an empty target; `empty` keeps the root and its marker | cut-off fill resumes by emptying and refilling; real Docker: copy refuses a non-empty target |
| `Verify` | manifest of type, mode, owner, size, link count, hard-link group, mtime, content sha256, xattrs and ACLs on both sides | real Docker: owner, mode, content, mtime, FIFO, ACL and xattr drift each fail |
| `Switch` | `completedReceipt` for `seed`: current and stopped after the full witness re-proof | committed seed admits an ordinary `up`; real Docker: a stripped marker is caught and the seed stays pending |
| No workload before `Switch` | `seed` has no workload ("effect") authority; `admitSeed` refuses every other operation, `down --recover` included, while a seed is pending | `up`, `run` and `down --recover` refuse a pending seed |
| `AbandonSeed` | `NativeComposeMutation.abandonUnusedSeed` (journal proof) and `removeNativeComposeUnusedSeedVolumes` (provision record, labels, birth, no container references it) | abandon removes only this seed's targets, refuses a committed seed and a referenced target |

The state chart is `docs/diagrams/native-finish-copy.mmd`, rendered beside it
as `.svg` with the docs site renderer (`scripts/docs/diagrams.ts`).

## Not covered

- The adoption journal itself (`finishing`, `finished`, recover and rollback
  commands) lands in PR 2b; here `phase` stands in for it.
- A source that changes during the copy: finish requires the project stopped,
  and the model treats sources as fixed.
- A copy helper still running after its client died. The deterministic helper
  name and Docker's in-use refusal fence it in the source; the model treats a
  copy step as one action.
- Free space, timing and Docker Desktop's disk image; filesystem durability of
  the target after the native commit.
