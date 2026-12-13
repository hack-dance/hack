# Qualify the stable v4.3.0 upgrade

> Contributor reference: this page is a contributor upgrade-qualification runbook rather than the end-user upgrade guide.

Use disposable login users on macOS and Linux for the service tests. Preserve a
VM snapshot before installing. Leave `HACK_HOME` unset and use each test user's
normal home so the service manager can exercise its real ownership rules. Use
the published v4.3.0 installation and the v5 build from the exact
source revision being qualified. Record the artifact digests and the reported
versions.

## Direct daemon and login services

Run each case from a separate copy of the clean baseline. Verify the v4.3.0
daemon is serving before replacing its binary. For the direct case on either
host, use `hack daemon start` in a session without an installed Hack service.
For the macOS managed case, run the v4.3.0 `hack daemon install` in a GUI login.
Capture `hack daemon status` and, for launchd, the service PID and program:

```sh
launchctl print "gui/$(id -u)/dance.hack.hackd"
```

Install the v5 build over the same installed path while v4.3.0 is still
running. Exercise its in-place update route as well when its release
artifact is available through the update channel. Use `hack daemon start --json`
and `hack daemon status --json` to confirm the daemon version matches the new CLI
and the stale process is retired. Repeat start and verify that the healthy daemon
keeps its PID. For launchd, repeat the inspection and verify that the manager
owns the live PID at the new executable.
A working direct fallback does not count as a managed-service pass. Restart the
login session and check status again before uninstalling the test service.

### Linux systemd

The published v4.3.0 CLI has no Linux service-install command. Use two separate
Linux snapshots with a working user manager:

1. **v5 service installation.** Install the v5 build in its durable
   location with no running daemon. Run `hack daemon install`, then
   `hack daemon status --json` and the service inspection below. Verify the
   v5 version, an active user unit and matching daemon and manager PIDs.
   Log out and back in, check the service again, then run `hack daemon uninstall`.
2. **Legacy service replacement.** With the published v4.3.0 installed, use
   `systemctl --user edit --force --full hackd.service` to provision a fixture
   unit. Give it a `[Service]` section with
   `ExecStart=/absolute/v4/install/path/hack daemon start --foreground` using the
   actual durable install path, and `Environment=PATH=/usr/bin:/bin`. Use an
   unmarked unit and the normal login home. Run
   `systemctl --user daemon-reload` and `systemctl --user start hackd.service`.
   Record the v4.3.0 version, unit contents and PID. Replace the installed
   binary at the same path with the v5 build and run `hack daemon start --json`.
   Verify the unit now owns the v5 PID, the prior PID is gone, the unit
   file is byte-identical, and a second start keeps the v5 PID. Retire
   the fixture with `systemctl --user stop hackd.service` and restore the VM snapshot.

```sh
systemctl --user show hackd.service -p ActiveState -p MainPID -p ExecStart
```

### Source regression tests

Run the source regressions on both hosts before the real upgrade:

```sh
bun test tests/upgrade-installer.test.ts
bun test tests/v4-updater-compat.test.ts
bun test tests/update-command.test.ts
bun test tests/linux-v4-upgrade-qualification.test.ts
bun test tests/daemon-reconcile.test.ts
bun test tests/daemon-candidate-launch.test.ts
bun test tests/daemon-start-wait.test.ts
```

On macOS also run `bun test tests/launchd.test.ts` and
`bun test tests/launchd-isolation.test.ts`. The tests use private fixtures or
manager stand-ins. Save their results separately from the real launchd and
systemd observations.

## Published v4.3.0 / v4.3.1 updater compatibility, repair, and backups

The published v4.3.0 and v4.3.1 `hack update` implementation copies only `hack`,
`assets/`, and `binaries/` from the release archive (`Bun.write` for assets) and
does not install the adjacent v5 helper executables (`hack-config-compiler` and
`hack-lifecycle-supervisor`) or preserve `0700`/`0500` modes under `assets/native/`.

### Automated fixture coverage (non-host)

`tests/v4-updater-compat.test.ts`, `tests/update-command.test.ts`, and
`tests/upgrade-installer.test.ts` exercise the following in isolated temp roots
with no real network or user install:

- Faithfully reproducing the published v4.3.0/v4.3.1 copy layout in fixtures
  (not executing the published v4.3.0/v4.3.1 binary itself) against a v5
  archive built by `writeReleaseArchive`, proving missing companions are detected
  without searching `PATH` or executing symlinked/writable untrusted files.
- Refusing to report `"Already up to date"` when companions are missing, surfacing
  an `install-companions` blocker in `hack upgrade check`, and repairing the
  installation cleanly via `hack update --repair` against an out-of-archive
  SHA-256 digest, inner `SHA256SUMS`, staged `--version`, staged compiler
  `--protocol`, and staged supervisor handshake (including repeated repair over a
  `0500` `hack-storage-root-witness`).
- Fresh v5 standalone installs (`publishRelease` and bundled `install.sh`).
- Refusal guidance and `hack update --help` contract for Homebrew (`brew reinstall hack-dance/tap/hack`),
  symlinks, dev wrappers, non-writable install directories, candidate launchers
  and missing digests (`tests/update-command.test.ts`), downgrades, missing
  platform assets, backup location/retention count/age, and older-backup safety limits.
- Backup manifest phase completion (`staging` → `assets-displaced` →
  `assets-published` → `complete` / `rollback-uncertain`), best-effort
  age-and-count bounded reclamation (`reclaimReleaseBackups`), and hard-kill
  recovery at `assets-displaced`, `assets-published`, `compiler-published`,
  `supervisor-published`, and `rollback-assets-removed`.

### Hosted Linux x86_64 CI qualification (advisory)

`scripts/linux-v4-upgrade-qualification.ts` (covered by
`tests/linux-v4-upgrade-qualification.test.ts`) exercises both published Linux
x86_64 releases (`v4.3.0` and `v4.3.1`) end-to-end inside the existing advisory
`.github/workflows/linux-first-run.yml` job (`ubuntu-24.04`, `contents: read`,
`persist-credentials: false`, Bun 1.4.4, Rust 1.97.1, Docker Compose, and
preloaded `alpine:3.20`). It adds no new workflow, job, required gate, or
release action:

- **Opt-in scope:** runs only after `Run Linux first-run check` and
  `Retain first-run report` finish (leaving first-run evidence and `dist/hack`
  bytes intact), and only when a `pull_request` diff against the base first
  parent (`fetch-depth: 2`) touches upgrade, updater, installer, or
  qualification files, or when explicitly dispatched via
  `workflow_dispatch` with `v4_upgrade=true`.
- **Pinned official v4 inputs:** downloads and verifies exact published Linux
  x86_64 archives (`hack-4.3.0-linux-x86_64.tar.gz`, `128144768` bytes,
  SHA-256 `a5df15bc84b93810d9de3f3795b5f66d082fb7c4e09bfc34f8e1160e4d743007`;
  `hack-4.3.1-linux-x86_64.tar.gz`, `128144847` bytes, SHA-256
  `30821047f0f91a0480215ffd7c0dcc0b2ff21554f3c5f00028fbae7759442d09`), checks
  tar entry types and root containment, and runs `sha256sum -c SHA256SUMS`.
- **Staged v5 build:** builds the exact staged `5.0.0` release exclusively
  inside `<scratch>/staged-v5` (a subdirectory of the atomically created
  private `0700` `--scratch` leaf; a caller-provided `--staged-dir` is read-only
  and never modified or removed) via
  `bun scripts/build-release.ts --skip-tests --version=5.0.0 --out="<scratch>/staged-v5"`.
  Because `scripts/build-release.ts` compiles into `dist/`, the harness
  snapshots and restores pre-existing
  `dist/{hack,hack-config-compiler,hack-lifecycle-supervisor}` files (and
  removes any newly built ones that were absent before) around the build,
  verifying their SHA-256 digests stay unchanged.
- **Scratch ownership & cleanup:** requires `--scratch` to be a newly created
  leaf path (refusing pre-existing directories, files, or symlinks before any
  `chmod` or write), re-verifies its `(dev, ino, uid, 0700, !symlink)` identity
  before removing children, and fails closed if Docker resource inspection or
  any requested version trial is incomplete.
- **Per-version trial (`4.3.0` and `4.3.1`) in private `0700` homes (no global
  install, keychain disabled via `HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1`):**
  1. Installs the unmodified published v4 archive via its bundled `install.sh`
     (declining `hack global install`) and verifies `hack --version`.
  2. Creates an isolated Compose project (`alpine:3.20`, `pull_policy: never`,
     internal default network, named volume `app-data:/data`), writes a
     v4-encrypted synthetic secret (`encrypted_file` backend, AES-256-GCM,
     never logged) and a retained volume marker (`/data/marker.txt`), checks
     the container secret digest, and runs `hack down` while retaining the
     volume.
  3. Runs the unmodified published v4 binary's `hack update --tag v5.0.0`
     (`--check` and `--yes`) against a fail-closed test-local fetch preload,
     reproducing the missing `hack-config-compiler` and
     `hack-lifecycle-supervisor` companions.
  4. Verifies the installed compiled v5 binary keeps the `bunfig.toml` autoload
     ban intact (`--version` stays clean and leaves `HOME` unchanged) and
     refuses via `hack upgrade check --json` (`install-companions` blocker
     recommending `hack update --repair`).
  5. Runs the **current-source CLI** (`bun --no-env-file --preload ... index.ts`)
     for `update --check` and `update --repair --yes` **twice** against mocked
     release responses carrying the exact staged archive SHA-256 (labeled
     explicitly as source CLI repair because compiled v5 refuses `bunfig.toml`
     preloads), verifying exact installed bytes (`0755`), schemas, `0700`/`0600`
     completed backup manifests, and zero unexpected fetches.
  6. Verifies the repaired installed compiled v5 binary: `hack upgrade check
     --json` reports `install-companions` `ok`, both companion handshakes pass,
     the same v4-encrypted synthetic value matches via in-process
     (`hack env get`, stdout withheld) and child-process (`hack env exec`)
     readback before and after `hack env migrate --apply`, zero plaintext
     secret bytes remain under `.hack/`, and real Compose `up`, `restart`, and
     `down` preserve the v4 application marker and container secret SHA-256.
  7. Cleans up disposable Compose containers, volumes, networks, scratch
     fixtures, and the staged output directory, uploading only the redacted
     `linux-v4-upgrade-qualification-report` artifact.

### Installed host-window qualification (macOS and Linux)

Fixture passes and the hosted Linux CI run do not replace live-channel or
service-manager host checks. Run these on disposable macOS (Apple Silicon) and
Linux login users during a shared host qualification window, with real
published v4.3.0/v4.3.1 and the exact signed v5 release archive on the live
update channel:

1. **Published v4.3.0/v4.3.1 `hack update` → `hack update --repair`:** Install
   published v4.3.0/v4.3.1 into `~/.hack/bin/hack`, run its `hack update` against
   the v5 release, confirm `hack --version` reports v5 while `hack upgrade check`
   and `hack update --check` report missing `hack-config-compiler` and
   `hack-lifecycle-supervisor`, then run `hack update --repair` and confirm:
   - `~/.hack/bin/hack`, `~/.hack/bin/hack-config-compiler`, and
     `~/.hack/bin/hack-lifecycle-supervisor` match the signed release archive
     checksums and pass `codesign --verify --strict` on macOS.
   - `hack config validate`, `hack upgrade check`, and `hack doctor` succeed with
     no PATH fallback.
   - On Apple Silicon macOS with native assets, `~/.hack/assets/native` has mode
     `0700`, `hack-storage-root-witness` has mode `0500`, and repeating
     `hack update --repair` succeeds without `EACCES`.
2. **Fresh v5 installer (`hack-install.sh`) on macOS and Linux:** Verify archive
   checksum verification, complete helper placement, `hack --version`, and clean
   rollback/backup state on a subsequent `hack update`.
3. **Daemon login services (`launchd` on macOS, `systemd --user` on Linux):**
   Verify the direct and managed-service replacement steps above after both
   `hack update` and `hack update --repair`.

## Migration and rollback

Run each of these files independently so the test fixtures and process state
belong to one test invocation:

```sh
bun test tests/v4-upgrade.test.ts
bun test tests/env-migration-journal.test.ts
bun test tests/env-migration-provider.test.ts
bun test tests/upgrade-apply.test.ts
bun test tests/upgrade-snapshot.test.ts
```

The journal and apply tests stop real child processes at published boundaries
and verify resume and rollback. The historical upgrade fixture exercises
compiled current source with synthetic v4 data. Save these results separately
from the macOS live upgrade trial.

For the live upgrade trial, follow the [upgrade guide](../versions/v5/upgrade.md#2-upgrade-the-cli)
on a disposable copy of a v4.3.0 project with a linked worktree, managed env and
data backed by a retained volume. Verify a synthetic application marker and the
expected env keys in the primary and worktree under v4.3.0. Take a private backup of the project
and its application data. Record pre-change file digests and modes privately.
Keep the stable daemon stopped during the trial.

Run `hack upgrade check` and `hack upgrade apply --dry-run` with the v5 build.
For a fixture with recognized standalone assistant artifacts, preview and run
`hack upgrade apply --only agent-integrations`. Confirm the applied action
and retain its snapshot manifest.
Run `hack env migrate --path "$project" --json` and
`hack env migrate --path "$project" --apply`, and retain the manifest path.
Check the same application marker, env availability and worktree selection after
v5 start and restart. Use the normal assistant client to verify that the
current project guidance loads. If qualifying cleanup, preview it separately
and run it only after the documented full-project delivery check.

Stop the v5 build. Reverse the actions using the manifests in reverse order
with `hack env migrate --path "$project" --rollback-manifest "$env_manifest"`
and `hack upgrade rollback --rollback-manifest "$upgrade_manifest"`.
Compare the resulting files and modes with the private pre-change records,
including legacy env inputs and assistant files. Bring v4.3.0 and its original
login service back, then read the same application marker and check the same
env keys and worktree again. Retain value-free outcomes, manifest coverage,
and the exact commands used. Keep raw digests, env values and snapshot blobs
in the private test environment.
