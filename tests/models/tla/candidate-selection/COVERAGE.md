# Candidate publication and launcher leases

`CandidateSelection.tla` models one serialized installer, two versions and two
launchers, including a predecessor that already holds the lifetime lease. It
explores install without selection, forward selection, launch validation/spawn,
process exit, interruption before/after bundle publication and stage cleanup
against a reader that enumerated the stage. It has no fairness
assumptions and makes no liveness claim.

TLC 1.7.4 (TLC2 2.19) with Temurin 17.0.20.1, one worker and 256 MiB heap
exhaustively checks 138 distinct states (268 generated, depth 13). The negative
control exits 12 and violates `PinnedRetained` at `Publish`, retaining launcher 1
on version 1 while `bundles = {2}`. It is registered in the maintained model runner.
The `cleanup-negative` control violates `ListedStageRetained` when uncoordinated
cleanup deletes a stage that a pinning reader has listed but not yet inspected.

One interruption after publishing the directory and before recording its
selection can lead to one retry. `Interrupt` releases the snapshot lock.
`Retry` represents a new installer that verified its own archive, then
reacquired the snapshot lock. `Recheck` compares the unregistered directory
against the fresh proof. `VerifiedSelection` forbids `Commit` on a mismatch.
The `retry-negative` control accepts a mismatch and violates that property.
The `retry-reachable` control violates `NoRetryCommit` on a matching retry,
with both versions still present. All four controls exit 12.

`Channel.verifyInterruptedInstall` checks the home owner, receipt, payload
hashes and signatures before the existing directory sync and selection
commit. The first-install, parent-sync and forward-upgrade regressions in
`python-free-installer.test.ts` exercise wrong archives, populated independent
homes, failed signatures, lineage changes and rollback. The model abstracts
these comparisons as one result and represents the abandoned stage and its
replacement as a single listed stage. It does not model repeated retries,
individual file reads or partial writes.

`PinnedRetained` requires every pinning/running launch's bundle to remain present;
`SelectedRetained` requires the selection to name a published bundle;
`PinMatchesSelection` requires validation through spawn to hold its selection.
`ListedStageRetained` requires a listed stage to remain until validation ends.
The negative control replaces the old bundle during publication and must fail
`PinnedRetained` with launcher 1 still running on version 1.

Source mapping: `Channel.lock` holds `.manager.lock` shared for online work and
an exclusive writer mutex on the existing `versions` directory inode. The existing
`bin` directory inode coordinates selection snapshots: `install` creates/reaps
stages before releasing it for download/verification, then reacquires it exclusively
for version rename, atomic selection replacement and cleanup (including failure).
The initial acquisition waits for transient snapshots; the writer mutex remains
non-blocking. Directory inodes avoid adding entries that predecessor managers reject.
`run` holds selection coordination through spawn,
then retains only the lifetime lease. Existing executables and homes are retained.
`select`, rollback, stable and uninstall remain exclusive on the lifetime lock.
Reviewed manager replacement uses the publication mutex and snapshot coordination;
its existing journal recovery and active-predecessor regression are tested separately.
The tests in `prerelease-manager-upgrade.test.ts` exercise real
MCP/host-exec fixture subprocesses and kernel locks, installed-forward upgrade,
predecessor refusal/inspection, transient contention, failed-stage cleanup and
an unchanged selection on install; interruption regressions remain in
`python-free-installer.test.ts`.

Assumptions/uncovered: correct kernel flock and stable lock inodes, atomic rename,
filesystem durability, verified immutable bundle contents, native format/provider
compatibility and a caller that obeys this locking protocol. One writer represents
the publication mutex; no distributed writer, manager-replacement recovery or
malicious external writer is modelled. Process diagnostics are sampled separately
and never grant cleanup authority. This finite model does not qualify a published
manager or native runtime coexistence on macOS.
