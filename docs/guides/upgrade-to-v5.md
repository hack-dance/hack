# Upgrade to v5

For the summary of the release, read [What's new in Hack 5.0](v5-release-notes.md).

Compose is the default backend for v5 stable. Existing Compose projects keep
their checkout, named volumes and branch instances. Review env migration and
stop any v4 zellij lifecycle from the old CLI before replacing it.

## What stays the same

- Project configuration stays in `.hack/`; legacy env files can be migrated.
- Existing v4 projects keep their configured `dev_host`, usually a `.hack` name.
  New v5 projects use `.hack.local` unless you set the global `default_domain` or pass
  `--dev-host` to `hack init`. To move an existing `.hack` project, run
  `hack doctor --domain-migration preview` and review the proposed changes
  before running `hack doctor --domain-migration apply`. Doctor can also
  check whether the system trusts the certificate authority.

## What is new

- **Native backend (beta, Apple Silicon macOS).** Through the `hack-next` channel only,
  the macOS arm64 launcher selects native by default. Use `HACK_RUNTIME_BACKEND=compose`
  for a Compose trial. Native runs prepared projects without Docker Desktop. It
  supports a bounded command subset and is qualified project by project. See
  [the native backend overview](../native/README.md).
- **A config compiler.** `hack config validate`, `config plan`, `config import
  --dry-run` inspect and preview native configuration without starting workloads.
  `hack config adopt --dry-run` requires Compose because it reads existing Compose
  containers and volumes. See [Native config import](../reference/native-config-import.md).
- **`hack dev`.** Runs a repository's declared development command from a committed
  `.hack/dev.json`, without Docker. It first shipped in 4.3.0; if you are coming from
  an older v4, it is new to you. See [Side-by-side development](../dev.md).
- **A separate prerelease channel.** `hack-next` installs immutable `5.0.0-next.N`
  builds beside stable Hack. See [Install a prerelease](candidate-install.md).
- **Stricter command parsing.** Hack options go before the command tail. For
  `exec`, `run` and `host exec`, everything after the service or `--` is passed
  through unchanged.
- **Safer env handling.** `hack env hydrate` imports values from a file or stdin so
  secrets never appear in command arguments. The env migration preserves
  secret-store and legacy values.

## What was retired

| Retired | Use instead |
| --- | --- |
| Hosted accounts, organizations and teams | Nothing; Hack is local-only |
| The web dashboard | `hack status`, `hack ps`, `hack tui` |
| Hack Tickets | The tracker your project already uses |
| Built-in GitHub and Linear integrations | `git`, `gh` and the tracker's own CLI |
| Automatic agent instruction injection (`hack setup sync`, primer hooks, injected rules) | The opt-in `hack` plugin and `hack agent onboard`; see [Agent integrations](../integrations.md) |

Remote, gateway, node and dispatch commands and the macOS app remain in the
repository but are unsupported; see [unsupported retained surfaces](../extensions.md).

## Upgrade path

1. Before replacing v4, stop any saved zellij lifecycle processes with the v4
   CLI and keep a private backup of the stopped state, keys and data. Install
   tmux for interactive workspaces.
2. Before stable 5.0.0 is published, keep v4 installed and
   [install the prerelease beside it](candidate-install.md). For a Compose
   trial, [stop the stable daemon first](candidate-install.md#stop-stable-hackd-before-a-compose-run).
   On macOS arm64, set `HACK_RUNTIME_BACKEND=compose` when invoking `hack-next`.
   After 5.0.0 ships, upgrade stable using the same method you used to install it.
3. Use the v5 executable for the following checks (substitute `hack-next` during
   a trial). Run `hack upgrade check` and `hack upgrade review`. Preview file
   repairs with `hack upgrade apply --dry-run` and review env migration separately.
4. Run the application on Compose. Verify sign-in, data-backed pages and data
   written before a retaining stop and start. For native, start with a disposable
   project and follow [try the native backend](../native/try-it.md).

## Secrets after upgrading

Ordinary `hack env list --json` reports `has_value` and omits values. If a
script needs one value, `hack env get KEY` prints plaintext. Select the same
overlay and service. Bulk `--show-values` (alias `--show-secrets`) requires
interactive terminal input and output.

Values migrated from plaintext dotenv remain plaintext until protected. Run
`hack env protect` for a names-only inventory, then select keys to encrypt.
Use `--secret --value-stdin` for later secret updates. Review local layer
permissions, tracked dotenv files and retained copies. Keep a readable private
backup of the original project key, including any key shared with a legacy
store. See [env and secrets](../env.md#legacy-repos-and-migration).

## Preview, resume and undo env migration

Since next.18 (HACK-2191), use `hack env migrate --json` to review names and
file paths before applying. `hack env migrate --apply` snapshots originals outside
the working tree and records resumable steps; repeat the same command after an
interruption. Add `--accept-tracked-env-changes` only when consenting to the
previewed shared edits. `doctor --migrate-env-config` still applies the migration,
alongside its existing hygiene repairs; the env journal covers migration writes,
not earlier doctor repairs. Snapshot storage and the target files must share a
filesystem. Apply refuses before writing project files if rollback would cross one.
Every migrating route now retains all legacy copies, including untracked dotenv files and tracked
`hack.env.json`. Implicit migrations retain them too.

After checking a successful complete-project `hack up`, preview the separate
cleanup with `hack env migrate --cleanup --json`, then apply it explicitly with
`--cleanup --apply`. Cleanup rechecks delivery, live inputs and the original
snapshot. Restore with `hack env migrate --rollback-manifest <path>`; it refuses
later edits and preserves replaced data. Keep snapshot blobs and the migration
journal until the upgrade is accepted. See the [env migration
protocol](../reference/env-migration.md).
If later edits block rollback, `--rollback-manifest <path> --preserve-changes`
explicitly restores originals and keeps those edits privately for recovery.
Rollback retains project/shared keys and their required ignore entry because
another checkout may already depend on them.

## After upgrading, check secrets at rest

Earlier versions could leave env values and keys more exposed than v5 does:
machine-local env files created by hand or by an older release with mode 0644,
staging copies of `.hack/.env` or the project key under names git does not
ignore, env values staged for a terminal session that never ran, or an
encrypted secret store whose key file is gone. Run this once
in each project, and once outside any project for the global Hack home:

```bash
hack doctor          # read the "secrets hygiene" section
hack doctor --fix    # apply the fixes after reviewing the report
```

The "secrets hygiene" section reports loose modes, links, tracked or unignored
secret-bearing files, staging leftovers and stale terminal-session payloads.
It names files and what they hold, never values. `hack doctor --fix` removes
group and other permission bits from eligible files owned by this user, adds
missing ignore entries inside the project, and removes Hack's staging leftovers
and terminal payloads older than ten minutes. It prints each change.

Removal never includes a live input: the configured store or key, project/shared
keys, config and env layers are protected by their paths and resolved paths.
Doctor rechecks the configuration before each removal and leaves the file when
it cannot prove removal is allowed. Retired stores are kept too. It never deletes
a store, a key or a file you wrote, and never untracks a file git already tracks.
Review any suggested `git rm --cached` and treat earlier shared copies as exposed.
For a store whose key is lost, use the restore-or-retire choices below, not hygiene
cleanup. Keep these repairs separate from `--migrate-env-config` and its backup step.

### An old global secret store whose key is gone

Doctor reports an old store with a missing or wrong key as an error where
the project's runtime reads it. Other projects
receive a warning. Choose one: restore the original key from a private backup,
or retire the store if the key is gone for good. A new key cannot open the old
entries.

`hack secrets retire-store --path <project>` selects the store for that project
and moves it into a timestamped directory beside it. It deletes nothing, leaves
the key file alone and prints how to put the encrypted file back. Retirement
does not decrypt or print entries. Doctor then lists the retired file as
information.

Retiring requires `--allow-unchecked` because another shell may hold the key in
`HACK_SECRETS_FILE_KEY`, which Hack cannot check. Pass it only after confirming
that no shell for a project selecting the store has that key; it also acknowledges
registered projects Hack could not check. Without a terminal, add `--yes` to
confirm the move. A store that an available key opens is refused. See
[the recovery and retirement details](../env.md#compatibility-notes).

## The daemon after an upgrade

After replacing the stable CLI, run `hack daemon status`. An unmanaged v4
daemon can still be running. Use `hack daemon restart` to replace it. On
Linux, `hack daemon status` also identifies the systemd user service. If
`hack daemon restart` finds an incompatible service configured to run another
existing executable, it refuses and prints the `hack daemon install` repair. See [daemon upgrade cases](../versions/v5/guides/upgrade-from-v4.md).
