# Upgrade from v4

This is the one guide for moving a machine and its projects from Hack v4 to v5.
Your projects keep their `.hack/` folder and Docker volumes, and Compose stays
the backend. Read [Breaking changes from v4](guides/breaking-changes.md) first if
you have scripts that call `hack`.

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

- **Compose stays the default backend.** Nothing moves to the native backend
  unless you opt in to the [native preview](native/start.md) on Apple Silicon.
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

Use the same install method you used for v4.

```sh
# Homebrew
brew upgrade hack-dance/tap/hack

# Release installer
hack update
hack update --repair
```

> **Upgrading from v4.3.0 or v4.3.1 with `hack update`:** The published v4.3.0
> and v4.3.1 updaters copy `hack`, `assets/`, and `binaries/` only; they do not
> install v5's companion binaries (`hack-config-compiler` and
> `hack-lifecycle-supervisor`) beside `hack`. Run `hack update --repair` once
> v5 `hack` is in place (or upgrade directly with the v5 `hack-install.sh`) so
> verified companion binaries and asset permissions are installed. `hack upgrade
> check` and `hack update --check` flag missing helpers until repaired.
> Homebrew installs use `brew update && brew upgrade hack-dance/tap/hack` (or
> `brew reinstall hack-dance/tap/hack` to repair).

Check the version, then restart the daemon on the new version if you use it:

```sh
hack --version
hack daemon start --json
```

`hack daemon start` replaces a daemon or login service from the old version
when it runs the same executable. If it reports a service that points at
another executable, run `hack daemon install` to repoint it.

Refresh machine setup once, so DNS and the proxy use v5's templates:

```sh
hack global install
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
