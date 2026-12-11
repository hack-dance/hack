# Interrupted first pool create

`InterruptedCreate.tla` checks the missing-`machine.json` pre-create recovery
boundary. `positive.cfg` explores 8,164 states, 1,924 initial states, depth 10.
The maintained registry verifies completion, the state count and five negative
controls with named invariants and same-state witnesses.

| Property | Source transition | Regression / control |
| --- | --- | --- |
| `NoRecoverUnderProcess` | `interrupted::provider_idle` scans both active and legacy executables even when absent on disk; Linux retains unknown/deleted executable outcomes | `identity::linux::tests::missing_provider_still_scans_for_unlinked_executables`; `negative` removes the missing-active-binary census; `legacy-census-gated` skips the missing legacy binary |
| `NoAutoRecoverNonLegacy` | `is_legacy_interrupted_create` requires creating, uncreated, no recorded process, no machine.json, exact own legacy row; recovery also requires no disks | Portable `next36_interrupted_create_with_smolvm_db_recovers_on_down_and_up` and `runtime_up_recovers_next36_creating_home_and_reaches_hack_vmm_create`; `auto-recover-non-legacy` admits an empty DB/non-legacy home |
| `NoForeignDelete`, `NoForeignCleanup`, `NoDataLoss` | `recover_create` refuses disks and validates foreign rows before any cleanup; `remove_incomplete_machine_directory` removes only an empty owned directory, refuses partial/symlink paths; `delete_forced` shares that helper | Portable `incomplete_create_directory_recovery_removes_only_empty_owned_directory`; `hack_vmm_cli::tests::delete_forced_handles_missing_machine_json_with_empty_nonempty_and_symlink_dirs`; `delete-forced-nonempty` removes unverified content; `cleanup-before-foreign-check` removes an empty directory before refusing foreign state |
| `NoDeadEnd` | Empty directory cleanup precedes row deletion and `owner.save(initializing)` so a subsequent create is not blocked by `machine_exists` | Portable incomplete-directory regression; `recover-ignores-machine-dir` commits initializing with the empty directory left |
| `NoStoppedProcess`; recovered down reachable | `down_observed` accepts initializing, uncreated, no recorded process, without provider verification | Portable `non_legacy_recovered_initializing_pool_down_succeeds_without_provider_verify` and compiled CLI `runtime_cli_handles_next36_creating_and_recovered_initializing_homes` |

Portable tests live in `provider/lifecycle/interrupted/portable_tests.rs` and
compile on Linux and macOS. The `provider::up` regression supplies thread-local
admission and network-tool samples, uses a shell provider stub, and requires an
actual `machine create` invocation. It starts no VM. The compiled CLI regression
checks legacy `down`, explicit non-legacy recovery and subsequent `down`; its
unprepared legacy `up` case proves preflight refusal preserves the creating
owner and legacy row, not that recovery ran. Linux admission is unsupported in
production; unit admission samples do not qualify Linux runtime operation.

`recovered-down-reachable` and `fresh-up-reachable` intentionally fail their
forbidden-state predicates to establish positive-path reachability; they are not
additional safety invariants. `FinishRecovery` returns an explicit recover or
automatic down request to idle, so `DownStopped` and `FreshUp` can follow it.

## Bounds and assumptions

One pool and one operation lease; `creating` or fresh `initializing`; booleans
for created, recorded process, disks and machine.json; one row category (none,
exact own, foreign); one machine directory (absent, empty, partial, symlink);
one process outcome (absent, active, legacy, unknown); independent executable
presence bits; at most one crash. Each operation selects up, down or explicit
recover. Admission and prepared-tree checks on up have already passed.

`Begin` combines checks made under the lease. `CleanDirectory`, `DeleteRow` and
`Commit` are separate durable effects. A crash between cleanup/row deletion and
the owner save returns to idle with creating retained; when the row is gone,
automatic retry refuses but explicit recover can finish. `Create` is the next
machine-create attempt, not a running VM. `NoDeadEnd` is a structural safety
property (a committed recovery has no blocking directory), not eventual progress.
Completed/refused requests stutter explicitly, so the maintained runner can keep
deadlock checking enabled. This is compatibility evidence, not extra progress
evidence. There is no fairness or liveness claim.

The model refuses JSON-present/created/recorded-process cases because their
other recovery branches are outside this pre-create model. It abstracts file
ownership, alias validation and SQLite row validation as trusted guards; ordinary
regressions supply their implementation evidence. Process outcomes are stable
under the lease; initializing is either genuinely never-created or committed by
recovery, not a forged receipt beside an unrecorded live provider. Writers ignoring
the lease, metadata races, partial writes, fsync and
power-loss durability, actual process census completeness and actual provider
creation/boot remain unproved. A finite model is not native runtime qualification.

Checked with checksum-pinned TLC 1.7.4 (TLC2 2.19), Temurin 17.0.20.1+1,
two workers for positive, one per control, and 128 MiB heap, with deadlock checking
enabled. Positive completed; all six safety controls and two reachability probes
exited 12 with their named invariant and expected witness. Apalache was not run.
