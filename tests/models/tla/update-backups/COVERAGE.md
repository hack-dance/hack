# Stable updater backup retention

A link in the installed assets can point to the only copy of a custom file
in a backup old enough to expire. The updater must reject the link before
it removes that backup. A real directory can still contain such a link.

| Action | Source and regression |
| --- | --- |
| `Recover` | `recoverDisplacedReleaseAssets` in `src/lib/release-staging.ts` moves one verified displaced tree back if the live directory is missing. The recovery test in `tests/v4-updater-compat.test.ts` also covers multiple candidates. |
| `Root`, `Walk` | `publishRelease` in `src/lib/release-install.ts` validates the root and nested entries before cleanup. The installer tests reject linked roots, nested links and named pipes. The retention test in `tests/v4-updater-compat.test.ts` reads a custom file from the expired backup after each refusal. |
| `Sample`, `Plan` | `reclaimReleaseBackups` samples the live path with `lstat`. Only a directory permits expiry of a backup containing assets. The retention test also calls the helper directly with a link. |
| `Recheck`, `Remove` | The same helper compares the backup directory device and inode again before making it writable and removing it. A changed identity skips removal. |
| `Retry` | An interruption loses the selection. One new caller starts with recovery under the update lock. The hard-kill tests in `tests/upgrade-installer.test.ts` exercise the separate publication checkpoints. |

TLC 1.7.4 (TLC2 2.19) on Temurin 17.0.20.1 with one worker and a 256 MiB
heap generated 184 states from 12 initial states. It exhausted 152 distinct
states at depth 10. Each of the five controls exited 12 at its intended
invariant.

| Configuration | Witness |
| --- | --- |
| `negative` | Early cleanup reaches `Remove` with a nested link and violates `KeepOnlyCopy`. |
| `presence` | Counting a link as a directory after a root change violates `KeepOnlyCopy`. |
| `identity` | Ignoring substitution removes a replacement and violates `KeepReplacement`. |
| `expiry-reachable` | A valid live directory allows expiry, violating `NoExpiry`. |
| `restore-reachable` | Restored assets survive a retry, violating `NoRestoreRetry`. |

The model covers one backup containing assets. Receipt checks, age and
retention rank reduce to expired, protected or uniquely displaced. A missing
root also represents an unreadable sample during cleanup. A root can disappear
or become a link before sampling, and a backup can change before rechecking.
The model assumes serialized updates and stable identities after the last
observations. It treats a verified rename and removal as separate atomic
effects and excludes partial deletion, hostile writers, power loss, the
remaining publication steps and liveness.
