# Upgrade from v4

This guide covers upgrading a machine and its projects from Hack v4 once
stable v5 is available. Your projects keep their `.hack/` folder and Docker
volumes. Upgrading the CLI does not move data between engines. Read
[Breaking changes from v4](guides/breaking-changes.md) first if you have
scripts that call `hack`.

> **Before stable v5 is published:** `hack update` targets stable releases only
> and stays on v4.3.x until stable v5 ships. To test v5 today, use the separate
> opt-in `hack-next` channel. If you use .38, [replace the manager](native/install.md#rollback-recovery-and-replacing-the-manager)
> before upgrading to .39. `hack update --repair` is for a standalone v5
> installation. Use the channel manager for prereleases.

Still need v4? The [v4 docs](/docs/v4) stay available.

```mermaid
---
title: Upgrade a v4 machine
---
flowchart TD
  Prep[Prepare on v4] --> Install[Upgrade the CLI]
  Install --> Check[hack upgrade check]
  Check --> Snap[Snapshot and apply]
  Snap --> Env[Migrate env per project]
  Env --> Run{App checks pass?}
  Run -->|Yes| Clean[Clean up later]
  Run -->|No| Back[Roll back]
  class Install live
  class Clean ok
  class Back wait
```

## What changes

- **Projects with Compose data stay on Compose by default.** In standard v5 builds with
  [automatic selection](install.md#check-the-selected-engine), a new project
  can default to native on an eligible Apple Silicon Mac. Check the choice
  with `hack config get runtime.engine --json` after upgrading. If Hack cannot
  check the legacy project’s Docker state, restore Docker access first.
- **Sessions need tmux.** zellij is no longer supported.
- **Env files move to a YAML layout.** Migration is a separate, reversible step,
  and it keeps your old files until you ask it to remove them.
- **Hack no longer writes agent files.** Agent support comes from an optional
  plugin. See [Agent integrations](integrations.md).
- **Retired:** account and team sign-in, the web dashboard, Hack Tickets, and
  the built-in GitHub and Linear integrations.

The [breaking changes table](guides/breaking-changes.md) lists every change with
the reason and what to do.

## 1. Prepare while still on v4

Do these with your v4 `hack`, before you upgrade.

**Stop zellij workspaces.** If a project ran lifecycle processes under zellij,
run `hack down` for that project now, with v4 and zellij still installed. v5
can't stop zellij state, so it refuses to start, restart or stop a project that
still has it. Install tmux, and remove `sessions.mux=zellij` or
`HACK_SESSIONS_MUX=zellij` from your config and shell.

**Back up what Hack can't.** `hack upgrade snapshot` (step 3) copies Hack's own
files, but not your application data. Back up databases with their own tools.
Keep a private copy of each project key, `.hack.secret.key`, outside the
checkout.

**Stop the daemon** if you use it:

```sh
hack daemon stop
```

## 2. Upgrade the CLI

Once stable v5 is available, use the same install method you used for v4.
A stable update leaves the .39 candidate separate. See [Install](install.md)
to try that prerelease separately.

```sh
# Homebrew
brew upgrade hack-dance/tap/hack

# Standalone release install
hack update
```

Run the installed command you want to update. The standard installer updates
that `hack` executable. The slim installer keeps its launcher and updates
`hack-real` beside it. Both use the same update and repair commands, even
when you set `HACK_RUNTIME_BACKEND=native`. A renamed copy refuses to update
or repair another installation on your path. Use the channel manager to
update `hack-next` separately.

Verify the new CLI version before running any v5-only flag or restarting services:

```sh
hack --version
```

Confirm `hack --version` reports `v5.x`.

### Repair missing helpers after a v4.3.0 / v4.3.1 `hack update` (only if needed)

The published v4.3.0 and v4.3.1 updaters copy `hack`, `assets/`, and `binaries/`
only; they do not install v5's companion binaries (`hack-config-compiler` and
`hack-lifecycle-supervisor`) beside `hack` or set `0700` on `assets/native/`.

Check `hack --version` and the install method first. Only use the following
command on a standalone stable v5 installation when `hack update --check`
or `hack upgrade check` reports missing helpers.

```sh
hack update --repair
```

Or recover/upgrade directly using the verified v5 release installer (`hack-install.sh`):

```sh
curl -fsSL https://github.com/hack-dance/hack/releases/latest/download/hack-install.sh \
  --output hack-install.sh
less hack-install.sh
bash hack-install.sh
```

Homebrew installs use `brew update && brew reinstall hack-dance/tap/hack` if
repair is needed.

### What `hack update` refuses and how update backups work

The v5 updater checks your existing assets before replacing them. If it stops
at an assets path, keep a copy of your custom files and check the path it names.

- If your dotfile manager links the assets directory, move the link aside and
  create a real directory at that path. Leave the link target intact. Copy
  back the custom files you need as regular files in real directories.
- If a symlink or special file such as a named pipe is inside the directory,
  move that entry outside it. The updater rejects these entries before it
  cleans up old backups. If the link points into a backup, copy the files you
  need to a separate location before retrying. That backup may expire.
- The updater needs write access to the parent directory to create a backup.
  Check the parent of `~/.hack/assets` or the location you chose with
  `HACK_ASSETS_DIR`. If you relocate your assets, set `HACK_ASSETS_DIR` to the
  new assets directory for every Hack command.

Retry the same update or repair command after fixing the path.

- **Refused (installation unchanged):** Homebrew installs, symlinks, local-dev
  wrappers, candidate launchers (`hack-next` / `hack-v5`), non-writable binaries
  or bin directories, downgrades via `--tag`, missing platform assets, missing
  out-of-archive SHA-256 digests, checksum/version/companion handshake
  mismatches, and non-regular target files.
- **Backup location:** Each v5 `hack update` / `hack update --repair` writes a
  private (`0700`) `.hack-update-backup-*` directory beside the assets directory
  (default `~/.hack/.hack-update-backup-*`, or beside `HACK_ASSETS_DIR` when
  overridden), containing a `0600` `manifest.json` and the previous `hack`,
  companions, and assets.
- **Retention:** Keeps at least the **2 newest completed** backups and every
  completed backup younger than **7 days**. Older completed backups beyond the
  newest 2, and incomplete backups (`staging`, `assets-published`, or
  already-recovered `assets-displaced`) older than **24 hours** while the live
  assets directory exists, are reclaimed best-effort on subsequent updates.
- **Older-backup & safety limitations:** Automatic cleanup never adopts or
  deletes legacy backups written before phase/identity metadata existed,
  `rollback-uncertain` backups, `assets-displaced` backups still holding
  displaced assets, unrecognized/non-private/symlinked directories, or any
  backup holding `assets/` while the live assets directory is absent. Legacy or
  skipped backups stay on disk for manual inspection.

### Check the daemon after upgrading

The preview and stable installations can use different daemon directories.
On `5.0.0-next.39`, automatic Native startup can report that it could
not verify the daemon. With that version, use `HACK_DAEMON_AUTOSTART_DISABLE=1`
when running `global up` on Compose to avoid starting a daemon there.

In later previews on Apple Silicon, `hack-next daemon start` in automatic Native mode
uses the channel’s own directory. Check `socket_path` in
`hack-next daemon status --json` before comparing it with a stable daemon.

With `HACK_RUNTIME_BACKEND=compose`, the preview uses your Compose directory.
It skips automatic daemon startup during `global up`. If v4 is still running
there, the preview refuses to replace it. Stop it with the v4 executable
before explicitly starting the preview daemon in that directory. To roll
back, stop the preview daemon with the same engine selected, then start v4.

For a standard v5 installation, start the daemon and check which version answers.

```sh
hack daemon start --json
hack daemon status --json
```

Check that `running` and `api_compatible` are both `true` and that `version`
matches `cli_version`.

If the old daemon is still running, `hack daemon start` tries to replace it.
On Linux, run it from the same install path that started the old daemon.
After an in-place upgrade, Hack checks that the old process still owns
the socket and that the running executable has no other links. A matching
version keeps its existing process. If ownership is unclear, leave the
files in place and check `hack daemon status --json` with the original
installation.

If you see `Keeping the running hackd` and an unsafe `PATH`, Hack left the
old daemon in place. Check the ownership and permissions of the executable,
the directory named in the error and the programs in it. Hack checks again
before launching the replacement. It uses the service's search path, so
changing your shell's `PATH` alone won't fix it. After correcting the
directory, run both commands again. On macOS, a group-writable
`/opt/homebrew/bin` can cause this refusal even when you restart the same
version. Check who manages that directory before changing permissions.

If Hack reports that the login service points at another executable, confirm
which installation you want to use. Run `hack daemon install` from that
installation to repoint the service, then check its status again.

For Compose projects, refresh the shared DNS and proxy setup once.
Review the plan before changing the machine.

```sh
HACK_RUNTIME_BACKEND=compose hack global install --plan --json
HACK_RUNTIME_BACKEND=compose hack global install
```

## 3. Check, snapshot and apply

`hack upgrade` checks the whole machine and every registered project. It
changes nothing until you run `apply`.

```sh
hack upgrade check
```

The report fits one screen: what it found, which projects need attention, and a
plan with one step per kind of change. Add `--verbose` for every checkout's
findings, or `--json` for everything. It exits 1 when something blocks the
upgrade, such as a tracked secret key or an encrypted store whose key is gone,
and names each blocker.

Keep a private copy of the files the upgrade changes:

```sh
hack upgrade snapshot
```

This copies the global config, the projects registry, the encrypted secret
store and its key (when used), and each project's `.hack` config, env files,
env layers, `.hack/.gitignore` and key files into
`~/.hack/upgrade/snapshots/`. It prints the rollback command.

Then run the safe repairs:

```sh
hack upgrade apply --dry-run
hack upgrade apply
```

`apply` refreshes outdated `.hack/.gitignore` files, tightens project keys that
other users can read, and removes stale agent files that the `hack` plugin
replaces. It takes its own snapshot first and skips any checkout with a
blocker. Use `--only ignore-rules,agent-integrations,env-key-permissions` or
`--project <name>` to narrow it.

For findings that need your decision (env format, keys, tracked files):

```sh
hack upgrade review
```

`review` explains each one and the command to run. It changes nothing.

## 4. Migrate env for each project

v5 reads `hack.env.default.yaml`, named overlays and private
`hack.env.local.yaml` layers. In each project that still uses
`.hack/hack.env.json` or `.env` files, preview the migration, then apply it:

```sh
cd your-project
hack env migrate --json
hack env migrate --apply
```

The preview lists files and key names, never values. Apply keeps a private
snapshot and a journal, so you can rerun the same command to resume after an
interruption. It never edits Git-tracked files unless you pass
`--accept-tracked-env-changes` after reviewing them.

Encrypted values stay encrypted. Plaintext values stay plaintext: use
`hack env protect` to list them and `hack env protect KEY...` to encrypt the
ones you choose. Keep the project key: migrated values still need it.

Teammates migrate their own local values after you commit the shared change.

## 5. Run each project

```sh
hack doctor
hack up --detach
hack open
hack logs --no-follow --tail 50
```

Check the app itself: sign in, load pages that read data, and restart it once.
`hack doctor` reports leftover problems, such as loose key permissions, and
`hack doctor --fix` applies the repairs you accept.

Existing projects keep their v4 address, such as `https://myapp.hack`. New
projects use `https://myapp.hack.local`. To move one project to `hack.local`,
run `hack doctor --domain-migration preview`, then `apply`; `rollback` undoes
it.

## 6. Clean up later

After the project has run well on v5, remove the legacy env files:

```sh
hack env migrate --cleanup --json
hack env migrate --cleanup --apply
```

Cleanup checks again that every migrated value still reaches its service before
it removes anything.

To review agent files that older Hack versions wrote into your repositories or
home directory, run `hack setup migrate`. It previews by default; `--apply`
backs the files up before removing them, and `--rollback-manifest` restores them.

For checkouts that no longer exist, preview with
`hack projects prune --dry-run --json`, then run `hack projects prune`.

## If something goes wrong

**Undo the file repairs.** `hack upgrade rollback` lists your snapshots.
Restore one with:

```sh
hack upgrade rollback --rollback-manifest <manifest>
```

A file that changed since the snapshot is left alone unless you add
`--overwrite`; anything a restore replaces is kept in the snapshot directory.

**Undo an env migration.** Use the manifest path that `hack env migrate --apply`
printed:

```sh
hack env migrate --rollback-manifest <manifest>
```

It refuses to overwrite later edits unless you add `--preserve-changes`, which
keeps those edits privately in the snapshot.

**A global secret store whose key is gone.** `hack doctor` reports it. Restore
the key file from a backup or another machine; a new key can't open the old
entries. If the key is gone for good, `hack secrets retire-store` moves the store
aside without deleting it and prints how to put it back.

**Go back to v4.** Rolling back files does not undo database changes or the CLI
version (`hack update` refuses downgrades via `--tag`). Stop your projects with `hack down`, restore the snapshot and your
application data, then reinstall v4 with the release installer:

```sh
curl -fsSL https://github.com/hack-dance/hack/releases/download/v4.3.1/hack-install.sh \
  --output hack-install.sh
less hack-install.sh
HACK_INSTALL_TAG=v4.3.1 bash hack-install.sh
```

v4 has no Linux arm64 build. Then run `hack --version`, `hack daemon start` and
`hack up --detach`, and check the app and its data.

If you are stuck, run `hack upgrade check --json` and `hack doctor`, and open
[an issue](https://github.com/hack-dance/hack/issues) with the versions, OS,
command, exit code and error code. Don't attach env values, keys or private
paths.
