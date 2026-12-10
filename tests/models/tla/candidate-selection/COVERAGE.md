# Candidate publication and launcher leases

`CandidateSelection.tla` models one serialized installer, two versions and two
launchers, including a predecessor that already holds the lifetime lease. It
explores install without selection, forward selection, launch validation/spawn,
process exit and interruption before/after bundle publication. It has no fairness
assumptions and makes no liveness claim.

TLC 1.7.4 (TLC2 2.19) with Temurin 17.0.20.1, one worker and 256 MiB heap
exhaustively checks 58 distinct states (120 generated, depth 9). The negative
control exits 12 and violates `PinnedRetained` at `Publish`, retaining launcher 1
on version 1 while `bundles = {2}`. It is registered in the maintained model runner.

`PinnedRetained` requires every pinning/running launch's bundle to remain present;
`SelectedRetained` requires the selection to name a published bundle;
`PinMatchesSelection` requires validation through spawn to hold its selection.
The negative control replaces the old bundle during publication and must fail
`PinnedRetained` with launcher 1 still running on version 1.

Source mapping: `Channel.lock` holds `.manager.lock` shared for online work and
`.publication.lock` exclusive for installers; `install` releases `.selection.lock`
while downloading/verifying, then holds it exclusively from version rename through
atomic selection replacement. `run` holds selection coordination through spawn,
then retains only the lifetime lease. Existing executables and homes are retained.
`select`, rollback, stable and uninstall remain exclusive on the lifetime lock.
Reviewed manager replacement uses the publication mutex and snapshot coordination;
its existing journal recovery and active-predecessor regression are tested separately.
The tests in `prerelease-manager-upgrade.test.ts` exercise real
MCP/host-exec fixture subprocesses and kernel locks, installed-forward upgrade and
an unchanged selection on install; interruption regressions remain in
`python-free-installer.test.ts`.

Assumptions/uncovered: correct kernel flock and stable lock inodes, atomic rename,
filesystem durability, verified immutable bundle contents, native format/provider
compatibility and a caller that obeys this locking protocol. One writer represents
the publication mutex; no distributed writer, manager-replacement recovery or
malicious external writer is modelled. Process diagnostics are sampled separately
and never grant cleanup authority. This finite model does not qualify a published
manager or native runtime coexistence on macOS.
