# What's new in Hack 5.0

These are the full release notes, by area. The short version is
[What's new in 5.0](../versions/v5/release-notes.md).

**These notes describe v5.** Published stable v4.3.1 uses Compose. A v4 project
can keep its Compose file, volumes and checkout. Before upgrading, review the changes to env
values, interactive sessions and command arguments below, then follow
[Upgrade from v4](../versions/v5/upgrade.md).

## Compose

### Global logging is opt-in

`hack global up` starts the proxy and DNS and waits for readiness. Add
`--logging` to start Loki and Grafana. Ordinary Compose service logs remain
available with logging off. A missing Docker Compose v2 plugin now gets its
own diagnostic. See [global setup and logging](../reference/cli.md#hack-global-up).

### Start projects at login

`hack up --always` starts a project and records it for machine-local autostart.
Use `hack autostart list` to see the enrolled projects and `hack autostart pause`
to suspend one. The daemon starts opted-in Compose projects once per boot.

### Select remote services per checkout

`hack use` lists the project's declared remote selections. Save a selection for
the checkout or pass `--use remote=target` on one Compose start. Hack checks
declared sign-in prerequisites before startup. See [the CLI reference](../reference/cli.md).

### Run branch instances from linked worktrees

With a Compose file and automatic branch selection enabled, an attached
linked worktree starts its own instance on either backend. A detached
worktree needs an explicit branch name. For a native-format project on
the native backend, pass `--branch <name>` to start a branch instance. See
[branch instances](../cli.md#branch-instances-and-linked-worktrees).

### Inspect and manage services and resources

`hack ps --copies` shows project copies. `hack files ls` and `hack files cat`
inspect files in a running Compose service. Preview a catalog addition with
`hack service add <catalog-id> --dry-run`. For cleanup, `hack resources list`
identifies resources and disk use, and `hack resources remove <id> --dry-run`
shows what a confirmed removal would delete.

### Host processes can share a helper

Projects can declare a shared host process. Hack verifies its identity before
reusing or stopping it. On supported configurations, you can opt into the
bundled lifecycle supervisor for host processes. Interactive workspaces use
tmux. See [shared host lifecycle](../reference/shared-host-lifecycle.md).

## Native (opt-in)

### Try native on Apple Silicon macOS

Use the [v5 candidate](candidate-install.md) to try Hack VMM. On Apple Silicon,
`"$HOME/.hack-next/bin/hack-next"` selects native and its private homes
unless you set `HACK_RUNTIME_BACKEND=compose`. Compose shares the stable Hack home
by default. Stop stable `hackd` before using the candidate on Compose. Linux
candidates support Compose only. The future stable v5 default on Apple Silicon
is still under review. Native runs supported services inside a Linux VM
without Docker Desktop. See
[Turn on the native engine (preview)](../versions/v5/install.md#turn-on-the-native-engine-preview)
and [Try native on Apple Silicon](../versions/v5/native/start.md).

### Check the service's working directory before upgrading

Direct VM now enters the working directory as the service user. A service
that started in an earlier preview can fail if that user cannot traverse a
parent directory. This also applies to `exec` and `run`. For example, some
Bun images start under a home directory only the Bun account can enter.
If your checkout is mounted at `/app`, set `working_dir: /app` in Compose
or `"working_directory": "/app"` in your existing native project file
(`.hack/hack.config.json` with `schema_version` or `.hack/hack.project.json`).
Check that the service user can enter the directory and read the files it needs.

### Start services and wait for readiness

For Compose-file projects on native, `hack-next up` can build project images
and start the whole project or selected services and their dependencies.
Detached startup normally returns once containers have started. Use
`hack-next up -d --wait` when the caller needs healthy services and answering
routes. A later failure appears in project status. See [started and ready](native-candidate.md).

### Prepare images and environment files

`hack-next pull` resolves and downloads project images ahead of startup.
Supported Compose `env_file` declarations deliver values in order. An
adjacent `.env` supplies interpolation values, and an unresolved bare service
key unsets the corresponding image variable. `hack-next doctor --native-preflight`
reports unsupported features before starting the project. See
[native environment files](../native/environment-files.md).

### Share a VM and inspect its disk use

Several checkouts can use one pool if their source folders were shared at
boot. An idle pool can restart to add a folder. A pool with a running project
keeps its mounted folders. `hack-next native disk-usage` reports host disk
use without starting the VM. See [disk footprint](../reference/disk-footprint.md).

### Route supported services over HTTPS

Native publishes supported TCP ports and project and branch hostnames.
`hack-next global dns preview` shows the host changes for a scoped native DNS
claim before activation. See [native routing](native-candidate.md).

### Run commands, follow logs and recover a stopped owner

Use `hack-next exec` in a running service or `hack-next run` for a one-off
command. Terminal exec supports resize and control keys. Log following can
report a partial final line. After an interrupted run, inspect `hack-next ps`
and follow its recovery instructions. `hack-next down --recover` can finish a
stop when the recorded ownership and VM state establish what happened.
Use `hack-next exec-sessions` to inspect interactive exec sessions whose
outcome is uncertain. See [native commands and limits](../native/limits.md).

### Native exec preserves the output tail

The native runtime runs on Hack's `hack-vmm` engine backed by a patched
`libkrun` that drains queued output before closing the connection. This fixes
lost tails from `docker exec` on the native engine and from native exec and
attach streams. Managed `hack-next` versions have separate native homes. If a
manual bundle reuses a home with an older provider build, setup or start offers
the update. A live project, pending recovery or open session blocks the
in-place update. See
[known issues and the workaround for older bundles](prereleases.md#known-issues).

### Validate and preview experimental project configuration

`hack config validate` and `hack config plan` inspect a supported
`.hack/hack.project.json`. `hack config import --dry-run` previews conversion.
`hack config adopt --dry-run` reads existing containers and volumes through
the Compose backend. On Apple Silicon, the `hack-next` launcher's native
default returns `E_NATIVE_PROJECT_UNSUPPORTED` even for a dry run. Run
`HACK_RUNTIME_BACKEND=compose hack-next config adopt --dry-run` for the preview.
Supported authored projects can run on Compose or on a prepared native
runtime. See [config import](../reference/native-config-import.md) and
[authored native commands](../reference/native-authored-commands.md).

### Known native limits

Compose remains the supported choice for external volumes, UDP publications
and projects that depend on Docker's cross-project networks. Native one-off
commands in authored projects refuse members with mounts. Large shared
checkouts may lose hot reload, and a shared pool can run out of bridge
sockets. Some interrupted stops still require investigation. See the
[current limits and recovery cases](prereleases.md#known-issues).

## Upgrade

### New projects default to `.hack.local`

Existing v4 projects keep their configured `dev_host`, usually a `.hack` name.
To move one to `.hack.local`, run `hack doctor --domain-migration preview`,
review the changes, then run `hack doctor --domain-migration apply`.

### Check a v4 installation before changing files

Run the **v5 CLI's** `hack upgrade check` for machine and checkout findings.
`hack upgrade review` explains decisions that need attention.
`hack upgrade apply --dry-run` previews eligible repairs. Apply records a
private snapshot and journal. Keep the manifest for resume or file rollback.
Back up application data separately. See [Upgrade from v4](../versions/v5/upgrade.md).

### Stop zellij workspaces with v4 before upgrading

Interactive workspaces now require tmux. While v4 and zellij are still
installed, use v4's `hack down` on each project with saved zellij lifecycle
state. Verify the processes stopped and back up the stopped state. Remove
`sessions.mux=zellij` and the corresponding environment override before using
v5. See [Prepare while still on v4](../versions/v5/upgrade.md#1-prepare-while-still-on-v4).

### Preview, resume and undo env migration

`hack env migrate --json` previews file actions. Apply retains legacy copies
and snapshots the originals. Tracked changes require explicit consent.
Cleanup has its own preview and requires a successful full-project start.
Keep the original encryption keys and the migration manifest.
See [env migration](upgrade-to-v5.md#preview-resume-and-undo-env-migration).

### Read and write env values explicitly

`hack env list --json` reports names and `has_value`. Use `hack env get KEY`
for a single plaintext value. `hack env hydrate` accepts a file or piped stdin,
and `hack env protect` encrypts selected plaintext entries. Managed dollar
signs now reach the service literally. Review values that relied on a second
round of Compose interpolation or used `$$` to escape a dollar sign. The
next `hack up` recreates containers whose delivered values change.
See [env and secrets](../env.md).

### Name and inspect env overlays

`hack env overlay list` shows the project's overlay files and
`hack env overlay add <name>` creates an empty one. `hack env list --json`
also reports project key state without exposing key material. See [env and secrets](../env.md).

### Diagnose an unreadable secret store

Doctor reports loose permissions and unusable env layers. An unreadable global
store blocks projects that use it. Restore its original key if the values are
needed. If the key is lost, `hack secrets retire-store` can move the ciphertext
aside after review. See [secrets after upgrading](upgrade-to-v5.md#secrets-after-upgrading).

### Review host setup and targeted repairs

`hack global install --plan --json` and `hack global trust --plan --json`
show the proposed administrator commands. Doctor can observe the machine
and expose per-check metadata so a caller can select one supported repair.
See [administrator plans](../reference/global-admin-plan.md).

### Install and switch versions separately

Stable self-updates (`hack update`) verify the archive and staged executable,
and retain a private backup. After upgrading from v4, restart the daemon with
`hack daemon start --json`. The native preview's `hack-next` manager can select
a retained installation and roll back its software selection; each installation
keeps its own native home. See [Install](../versions/v5/install.md#update).

### Agent setup is opt-in

The client can install the skills-only `hack` plugin and the separate
`hack-mcp` integration. `hack setup migrate` previews the move from standalone
files. `hack agent prime` prints a retirement notice and exits 0.
`hack setup sync` refuses with `E_USAGE` and exits 1.
`hack project target` inspects a command's destination and
`hack project task list` lists reviewed task recipes without running them.
Hosted accounts, the dashboard, Hack Tickets and the built-in GitHub and
Linear integrations are retired. See [agent integrations](../integrations.md).

## Data

### Export a stopped project's Compose named volumes

Run `hack down`, then `hack data export`. If the checkout has env overlays
and no recorded selection remains, pass the original `--env <name>` or
`--env base`. For a `hack-next` Compose trial on macOS arm64, set
`HACK_RUNTIME_BACKEND=compose` for both commands. Hack writes one verified tar per owned volume and a manifest
with sizes and digests. External, foreign and absent volumes are reported as
skipped. Bind mounts and anonymous volumes are outside the backup.

### Restore a verified backup into Compose volumes

With the destination project stopped, run `hack data import <backup-dir>`.
Select the destination overlay with `--env <name>` or use `--env base`
for the base layers. On Apple Silicon with `hack-next`, set
`HACK_RUNTIME_BACKEND=compose` for import too. To restore into a different
branch instance or a renamed project, pass `--from-project` with the source
Hack project name from the manifest.

Import verifies the manifest and archives before writing. It creates missing
plain local volumes or fills empty ones owned by the destination project.
It checks the restored tree digest and entry count against the manifest.
Foreign volumes and unrelated non-empty volumes cause a refusal.
Switching backends or prerelease versions does not move data.
See [data backup and import recovery](../reference/data-backup.md).

## CLI output

### Put Hack options before the command tail

For `exec`, `run`, `host exec` and `env exec`, arguments after the start of
the child command belong to that command. An undeclared Hack option before
the tail returns `E_USAGE`. For example,
`hack exec --workdir /tmp web -- pwd` sets the container working directory.
See [option parsing](../cli.md#option-parsing).

### Read startup progress and failures

Detached Compose startup captures the Compose client's output and reports
failed services and completed hooks. With `--json --progress`, Compose
`up`, `restart` and `down` emit newline-delimited events followed by the
result. `hack activity` shows recent lifecycle operations. Native `up`, `ps`
and `down` accept `--timings` for a timeline on stderr.
See [lifecycle progress](../reference/lifecycle-progress.md) and [timings](../reference/timings.md).

### Observe machine state from scripts

`hack version --json` identifies the running executable. Observe-only project
and global status, update checks and administrator plans expose versioned
results. The daemon's project list can wait for a changed state token.
For service-level measurements use `hack usage --path . --by-service --json`.
For versioned success envelopes, read `data.schema` before using the payload.
For a failure, check `ok` and `error.code`. Several older JSON commands keep
their original shape. See [machine-readable output](../reference/machine-readable-output.md).

### Follow service and background-command output

`hack logs --json` exposes service and stream information. Plain native follow
writes application text to stdout and Hack notices to stderr. Supported
detached `exec` and `run` commands return an ID. Use `hack commands read` to
continue from a cursor, `show` to inspect the outcome or `cancel` to request
cancellation. See [log output](../reference/logs-json.md).

## Linux

### Linux arm64 builds

Stable archives and the Homebrew formula now include Linux arm64 beside x86_64
(glibc). Linux uses Compose; native setup reports `E_UNSUPPORTED_PLATFORM` there.
See [Install](../versions/v5/install.md).

### Resolve project domains and check certificate trust

On supported systemd-resolved setups, Hack routes its DNS suffixes to CoreDNS
on the Docker bridge. Other resolver configurations get setup instructions.
Doctor checks local CA trust separately from the exported certificate file.
See [Linux DNS setup](linux-setup.md) and [local CA trust](../reference/local-ca-trust.md).

### Manage the daemon as a user service

`hack daemon install` can register a systemd user unit. `hack daemon status` identifies the
service and reports daemon compatibility. If `hack daemon restart` finds an
incompatible service whose unit points to another existing executable, it
refuses and names `hack daemon install` as the repair. See
[Upgrade the CLI](../versions/v5/upgrade.md#2-upgrade-the-cli).

For commit-level changes, see the
[full history since v4.3.1](https://github.com/hack-dance/hack/compare/v4.3.1...next)
and the [CHANGELOG](../../CHANGELOG.md).
