# Install a Hack prerelease (hack-next)

Use the `hack-next` channel to test a specific `next.N` build alongside stable
Hack. Stable v4.3.1 uses Compose only. For Hack VMM on Apple Silicon,
[prepare the native engine](../versions/v5/native/start.md) after installation.

On Linux, `hack-next` runs the Compose backend only; see
[Linux: Compose-only prereleases](#linux-the-compose-only-candidate). The rest
of this guide describes the macOS bundle unless it says otherwise.

`hack-next` releases are opt-in bundles identified by `5.0.0-next.N`,
with a positive number and no leading zero. After a stable release, prereleases
move to the next line, such as `5.1.0-next.N`; see
[versions and artifacts](prereleases.md#versions-and-artifacts). Each release ships
a shell bootstrap, `hack-next-install.sh`, that installs a standalone manager and
that release's bundle into a private channel root. Download the bootstrap from the
exact release tag over HTTPS, review it, then run it:

```sh
curl --fail --location --proto '=https' --proto-redir '=https' --tlsv1.2 \
  https://github.com/hack-dance/hack/releases/download/v5.0.0-next.41/hack-next-install.sh \
  --output hack-next-install.sh
less hack-next-install.sh
sh hack-next-install.sh
```

The bootstrap pins its manager checksum and release version; it does not look up a
mutable latest release. It needs only system tools such as `curl`, `shasum` and
`codesign`, not Python, Bun or a source checkout. The bundle includes the compiled
CLI, the native executor, the Linux guest relay, the launcher, provider pins, the
config compiler and its schemas, the storage witness and checksums; the installer
requires each group to be complete or absent and verifies every macOS binary's
signature before selecting the bundle.

Installation creates a private, current-user-owned `~/.hack-next` directory. Each
version directory holds a complete bundle. On macOS the first install creates
a private `native-home` and `cli-home`. A manager with shared-home support binds
each upgrade to the same directories by path, volume and inode. Your stable `hack`
(Homebrew or `~/.hack/bin/hack`) and `~/.hack` are untouched; no shell profile or PATH entry is edited. When you run the candidate on [Compose](#test-both-backends), including on
Linux, it uses your regular Hack home by default.

### After a macOS restart

New macOS channels created by the .39, .40 or .41 manager (install receipt v3)
record the volume UUID for the root and both private homes. A device number
change alone needs no repair. Run `"$HOME/.hack-next/bin/hack-next" --manager status`.
The manager still checks the directory identities, ownership, permissions,
receipts and bundle checksums. If it cannot verify the UUID, it refuses to start.

Older channels, including those created by next.38, have only a device number
in their v2 receipt. Upgrading the manager keeps that binding. If the number
has changed, the manager cannot prove which volume held the original install.
Keep the old root and its data intact. Use the new installer with a fresh
`--root` and run that root's launcher. This creates separate homes and does
not migrate data. Never edit receipts to make a channel start.

## Check the selected launcher

Use the full path so your shell runs the selected candidate.

```sh
"$HOME/.hack-next/bin/hack-next" --version
"$HOME/.hack-next/bin/hack-next" ps --path /absolute/project
"$HOME/.hack-next/bin/hack-next" --manager status
```

With both the .41 manager and bundle, Apple Silicon uses
[project selection](#project-selection-in-newer-builds). The .38 bundle
keeps its previous native default unless overridden. When using native,
the launcher sets `HACK_NATIVE_BINARY`, selects the recorded `native-home`
and `cli-home` and rejects a conflicting `HACK_NATIVE_HOME`.
[Stop stable hackd](#stop-stable-hackd-before-a-compose-run) before running
the candidate on Compose. Compose uses your regular Hack home.
On Linux, `hack-next` uses Compose and refuses explicit native selection.
Native adaptation, dependency, routing and source-sharing settings still reach the CLI, as
do the committed `.hack/native/adaptation.json` and the per-machine
`~/.config/hack/native/<project>/settings.json`
([native settings files](native-candidate.md#native-settings-files)).

## Project selection in newer builds

On Apple Silicon, project selection requires both a manager and a bundle
that support it. Selecting an older bundle keeps its original behavior.
[Stop stable hackd](#stop-stable-hackd-before-a-compose-run) before testing
a project that might use Compose. In the checkout, check the choice with
`"$HOME/.hack-next/bin/hack-next" config get runtime.engine --json`.
`HACK_RUNTIME_BACKEND` overrides the project's `runtime.engine`, which
overrides your global setting.

Without a setting, a new native-format project selects native without querying
Docker. A saved Compose launch, a matching container (even stopped) or a
retained project volume keeps that instance on Compose after `down`.
For a legacy project, Hack may need to check the selected Docker engine.
If Hack cannot verify ownership, it stops before startup. Check the Docker
context, checkout and branch. Hack never moves data or retries a failed
start on another engine.

Native uses the verified bundle and recorded homes. Compose keeps your
`HACK_HOME` and `HACK_GLOBAL_CONFIG_PATH`. Explicit `native` commands still
use the native homes even in a Compose shell.

For project commands that choose the engine by checkout, including live
`projects --project NAME`, Hack can find the name in either registry.
If only one home knows the checkout, the command keeps it for that run,
including detached starts and restarts. The lookup does not register the
name in the other home, grant access or copy automatic start settings.
`up --always --project NAME` needs a registration in the selected home.
To opt in on Compose, select the reviewed checkout with `--path`. Also
use `--path` if the homes register different checkouts under one name.

In an existing checkout, `init` checks the project before scaffolding.
Each MCP tool that runs a project command selects its own engine. The
server checks paths against the caller's registry. Machine-wide `global`,
unfiltered `projects` and offline `projects --observe` use the environment,
then the global setting, then the candidate default. They do not combine
registries. The caller's global `runtime.engine` selects the home for
other global settings such as `default_domain`. Set `HACK_RUNTIME_BACKEND`
for the configuration command to target a specific home.

## Bundle verification

Every invocation re-verifies the retained bundle bytes and receipts, and strict
signature verification checks all bundled macOS binaries. Download and archive code
loads only when installing software. Concurrent observation and stop commands can
accompany a foreground `hack-next` command. The .38 manager requires running commands
to finish before it switches versions. In newer builds with online upgrades,
installing and upgrading can run
alongside long-lived MCP servers and host exec sessions. Each launch keeps the
bundle it started with until it exits; an upgrade selects the bundle for new launches.

## Linux: the Compose-only candidate

Current releases also carry bundles for Linux on x86_64 and arm64 with glibc
(`SHA256SUMS-linux` is in the release asset list). They run
the Compose backend only. The native backend is Apple Silicon macOS only. musl-based systems such as Alpine and other architectures are not
supported; the installer refuses there and names the supported platforms.

Install with the same commands as above. The same `hack-next-install.sh` picks the Linux manager
from `uname`. It needs `curl`, `sha256sum` (or `shasum`), `mktemp`, `chmod`, `rm`
and `date`. It runs without `sudo` and needs no compiler, Python or Bun, so it
works in a dev container or an agent sandbox. It checks the manager against the
digest it carries for your architecture, installs under `~/.hack-next`, does not
edit PATH, and ends with:

```text
Installed the Compose backend. The native backend is Apple Silicon macOS only.
```

Install at run time, not during a container image build. The channel root
records its directory's identity, and a root built into an image layer, copied,
or restored from a filesystem snapshot has a new one; the manager then refuses
it and says so. In a Dockerfile-based environment, run the installer in the
environment's setup or start step instead.

Running projects needs a Docker-compatible engine and Docker Compose, as on any
Compose install. For everyday Linux use, install stable `hack` instead; see
[Install](../versions/v5/install.md).

What differs from the macOS bundle:

- `hack-next` runs Compose when `HACK_RUNTIME_BACKEND` is unset. With
  `HACK_RUNTIME_BACKEND=native` it refuses before starting.
  `hack-next native setup` reports `E_UNSUPPORTED_PLATFORM`.
- The bundle holds the CLI, the launcher, the config compiler and its schemas, the
  lifecycle supervisor, this guide, checksums and provenance. It has no native
  executor, guest relay, storage witness, provider pins or MCP bundle.
- Linux executables are not code signed. The installer checks the manager against
  its embedded SHA-256, the manager checks the archive against
  `SHA256SUMS-linux`, and every launch re-verifies each bundle file against the
  installation receipt.
- A version directory holds only the bundle and its receipt. There are no private
  `native-home` or `cli-home` directories: Compose runs use your own Hack home
  (`HACK_HOME`, default `~/.hack`), as described under
  [Test both backends](#test-both-backends).
- `uninstall` does not stop the global proxy and logging containers either: run
  `hack-next global down` before `hack-next --manager uninstall --apply`.
- Installation and forward `upgrade` leave running Compose projects and CLI
  processes alone. `select`, `rollback`, `stable` and `uninstall` still require
  launchers to exit; they never stop your Compose projects.

Trust model, the same on macOS and Linux: the installer pins only the manager's
SHA-256, and the manager then accepts the archive digest listed in the release's
checksum file (`SHA256SUMS-linux` on Linux, `SHA256SUMS` on macOS), which it
downloads over HTTPS from the same GitHub release as the archive, so an archive is
only as trustworthy as that release's assets.

`--manager status`, `upgrade`, `select`, `rollback`, `stable` and `uninstall` work
as described under
[upgrade, roll back and return to stable](#upgrade-roll-back-and-return-to-stable).
To check the standalone Linux manager yourself, download
`hack-next-manager-linux-x86_64` (or `-arm64`) and `SHA256SUMS-linux` from the
release and compare with `sha256sum --check --ignore-missing SHA256SUMS-linux`;
there is no `codesign` step. To install from files you already downloaded, pass
the installer `--manager /absolute/manager` (still checked against its embedded
digest) and `--archive /absolute/archive --sha256 DIGEST`.

## Test both backends

The same selected prerelease can run on either backend. You do not need to call the
bundled `hack-cli` directly or create a private `HACK_HOME` to test Compose.

| Backend | Command | Hack home | Routing, DNS and TLS |
| --- | --- | --- | --- |
| Native (Apple Silicon macOS) | `HACK_RUNTIME_BACKEND=native "$HOME/.hack-next/bin/hack-next" up --path /absolute/project` | The receipt-owned `cli-home` and `native-home` | Native routing, set up through [the native backend reference](native-candidate.md) |
| Compose | `HACK_RUNTIME_BACKEND=compose "$HOME/.hack-next/bin/hack-next" up --path /absolute/project` | Your own `HACK_HOME` (default `~/.hack`) and `HACK_GLOBAL_CONFIG_PATH` | Your existing global Caddy, CoreDNS and local CA |

Projects and linked worktrees can share the native pool's VM and HTTPS router.
For a project with a Compose file, `up` can restart an idle pool to add an
approved project folder. If other projects use the pool, run
`"$HOME/.hack-next/bin/hack-next" down` in each first. A native-format start
keeps the folders of an existing VM.
See [one pool, several project roots](native-candidate.md#explicit-writable-development-source).

With `HACK_RUNTIME_BACKEND=compose`, `hack-next` verifies the selected bundle as
usual and then runs its `hack-cli` on the Compose backend. It keeps your Hack home,
so routes, container DNS and CA trust use the shared global services.
Stable v4.3.1 sets up `.hack` and `.hack.gy`. New v5 projects default to
`.hack.local`. Follow [Compose machine setup](../versions/v5/install.md#set-up-the-machine)
for that domain. It removes `HACK_NATIVE_BINARY`
and `HACK_NATIVE_HOME` so native selections cannot reach Compose children. The
channel's private homes are not used. Compose `up` still uses the configurable
Compose startup budget. For detached runs, `HACK_COMPOSE_IMAGE_TIMEOUT_MS`
limits image builds, pulls and container creation. `HACK_COMPOSE_STARTUP_TIMEOUT_MS`
and `HACK_COMPOSE_STARTUP_CEILING_MS` apply to starting containers and waiting
for dependencies.

Compose testing shares state with stable Hack:

- `hack-next` reads and writes the same project registry, global configuration
  and project `.hack/` files as stable `hack`. Do not run stable `hack` and
  `hack-next` against the same home at the same time. Stop one before you start the other, including the
  stable `hackd` daemon; see
  [Stop stable hackd before a Compose run](#stop-stable-hackd-before-a-compose-run).
- Review the v5 Compose setup plan before changing shared global services.
  Use the same Compose launcher throughout the test.
- Both backends write generated files under the project's `.hack/.internal/`.
  Keep that directory out of Git; see
  [Keep `.hack/.internal/` out of Git](#keep-hackinternal-out-of-git).
- To test Compose in isolation instead, set `HACK_HOME` to a separate private
  directory. That home has no global services, so routing, container DNS and CA
  trust are not tested.

Set `HACK_RUNTIME_BACKEND=native` to test native explicitly. Unset the variable
to resume the selected bundle's default behavior.

The bundled `hack-v5` entrypoint follows the same backend rule for manual bundles.
Native defaults to `~/.hack/native-runtime`, or `$HACK_HOME/native-runtime` when
`HACK_HOME` is selected. An absolute `HACK_NATIVE_HOME` overrides that default.
Selecting a home creates nothing; setup creates missing directories privately
after consent. Existing homes must be owned by you, mode 0700, and have no symlink
components. `compose` needs no native home and uses your own Hack home.

### Prepare the native runtime once

Use `hack-next` for setup. For a Compose project on Apple Silicon, run

```sh
"$HOME/.hack-next/bin/hack-next" native setup
HACK_RUNTIME_BACKEND=native "$HOME/.hack-next/bin/hack-next" doctor --native-preflight --json
```

The override selects Native only for the read-only preflight. It does not
change the engine for the next start. If automatic selection cannot verify
ownership, resolve that first. A successful preflight checks compatibility
and does not transfer existing resources.

For a native-format `.hack/hack.config.json`, run `native setup` and then
`"$HOME/.hack-next/bin/hack-next" config validate` instead of the preflight.
After checking the project, start it with `"$HOME/.hack-next/bin/hack-next" up -d`.

The command is `native setup` because it prepares native provider files without
starting a VM or changing the Compose backend. It lists the pinned downloads,
sizes, SHA-256 hashes, cache and destination, then asks once. Scripts use
`hack-next native setup --accept-downloads --json`; JSON never prompts and passes
the runtime's setup result through unchanged. Completed files are verified and
reused; interrupted downloads resume. The complete offline archive input form is
also available; see [provider setup](native-candidate.md).
Setup also installs the image builder that `build:` services need. A home that an
earlier build set up gains it with `hack-next native setup --accept-downloads`,
which downloads that one file and leaves the rest of the home in place.

Preflight reports runtime installation separately from project review, in text
and in the JSON `runtime_setup` item. A fresh or interrupted home blocks startup
with `native setup` as its fix, printed for the launcher you ran (see
[Printed commands name your launcher](#printed-commands-name-your-launcher)). Noninteractive `up` refuses before starting
an owner; interactive `up` offers the same pinned setup and continues only after
successful setup and a fresh readiness check. Record readiness is a quick check;
startup still verifies prepared content before executing it.

![Native first-use flow](native-first-use.svg)

Diagram [source](native-first-use.mmd); rendered with Pele 1.9.0.

Managed `hack-next` keeps its receipt-owned `native-home` so upgrades
can find and stop its runtime. It refuses a differing `HACK_NATIVE_HOME` rather
than silently ignoring it. Use that version's bundle `hack-v5` launcher for a
custom home; the refusal prints its path,
`$HOME/.hack-next/versions/<version>/bundle/hack-v5`. To move a manual bundle's home, stop its projects and runtime using
the old home and matching executor, preserve the old home for retained data, then
select a fresh absolute `HACK_NATIVE_HOME` and run `native setup` again. Setup
does not migrate live receipts, disks or project data. The machine home is
distinct from each project's `.hack/native/` adaptation directory.
An explicit `native setup` selects the native home even when the surrounding
shell sets `HACK_RUNTIME_BACKEND=compose`; ordinary Compose commands still remove
native selectors.

The frontend passes only system environment variables to setup; project values,
credentials and proxy variables are excluded. Downloads need direct HTTPS access;
use the offline inputs where a proxy is required. Invalid prepared trees and pin
mismatches are preserved and need their own repair or a fresh home, rather than
an endless setup retry. Setup-only homes permit managed upgrades only after an
existing-lock quiescence check; unexpected or busy state still refuses. As with
the previous empty-home check, a detached process that has not created any state
is outside this observation's proof.

Older prerelease executors cannot prove the newer setup-only quiescence predicate.
If an older selected version was set up but never started, finish its setup,
start a project with that old version's `hack-next up`, then run `hack-next down`
before upgrading. Its runtime must report `stopped`. An interrupted or unknown
old home still refuses an upgrade; do not remove its receipts to bypass the check.

### Stop stable hackd before a Compose run

A Compose `hack-next` run uses the same `~/.hack` as stable Hack, so the stable
`hackd` daemon must not run while `hack-next` does. Stopping it once is not
enough: stable `hack global up` starts `hackd` again whenever it is
stopped, because the `daemon.autoStart` setting is on by default. Stable
`hack doctor --fix` also starts a stopped `hackd`: it asks first in a
terminal, and starts it without asking in a non-interactive run. Other
stable commands that talk to `hackd` can also start it again. Prerelease
builds turn off daemon autostart in `hack-next` and the bundled `hack-v5`
entrypoint, so `hack-next` does not start the stable `hackd` on its own, not
even from `global up`, `global install` or `doctor --fix`. A
`hack-next doctor --fix` skips its `hackd` repair without asking, in a
terminal or not, and prints the reason and the command to run yourself, such as
`hack daemon start`. In a `hack-next` run, `daemon start` starts the prerelease's own
`hackd` through the bundle's `hack-v5` launcher, never the stable `hack` on PATH,
and it refuses rather than replace a running stable `hackd`.
Older prerelease bundles can start stable `hackd`. The following sequence
assumes you have stable Hack and a working global proxy for an existing
project. If you have only the candidate, skip the stable commands. For a
new `.hack.local` project, use [v5 Compose setup](../versions/v5/install.md#set-up-the-machine).

```sh
hack global up                  # stable: global services up; also restarts hackd
hack doctor                     # stable, optional: run any doctor or --fix here
hack daemon stop                # stable: stop hackd after global up and doctor
pgrep -fl "hack daemon start"   # must print nothing
HACK_RUNTIME_BACKEND=compose "$HOME/.hack-next/bin/hack-next" up --path /absolute/project
```

1. Run stable `hack global up` first, so the global Caddy and CoreDNS services run.
2. If you want a stable `hack doctor` or `hack doctor --fix` check, run it now,
   before you stop `hackd`. After you stop `hackd`, do not run stable
   `hack doctor --fix` again: it asks "Start hackd now?" in a terminal and
   starts `hackd` without asking in a non-interactive run.
3. Then run stable `hack daemon stop`.
4. Then check with `pgrep -fl "hack daemon start"`. If it lists a process, a
   stable `hackd` is still running, usually one that its per-user launchd
   service (`dance.hack.hackd`) started again. Run stable `hack daemon uninstall`
   to unload that service and remove its plist, or run
   `launchctl bootout "gui/$(id -u)/dance.hack.hackd"` to unload it only. Then run
   `hack daemon stop` again and repeat the check. Do not start `hack-next` until
   the check prints nothing. If you uninstalled the service, run stable
   `hack daemon install` after the `hack-next` run to restore it.

Run no stable `hack` command against the same `~/.hack` while the `hack-next` run
is active, including `hack global`, `hack status`, `hack doctor` and project
commands. Any of them can start `hackd` again or take the older registry lock.
When you finish, stop the `hack-next` graph with
`HACK_RUNTIME_BACKEND=compose "$HOME/.hack-next/bin/hack-next" down --path /absolute/project`,
then use stable `hack` again. Stable `hack global up` or `hack daemon start`
starts `hackd` again when you need it.

### Keep `.hack/.internal/` out of Git

Do not commit a project's `.hack/.internal/` directory. It holds generated,
machine-local files, such as `.hack/.internal/compose.runtime.override.yml`, and Hack
rewrites them when project commands such as `up` run. Newer generators, including
prerelease bundles, can write different content into those files than older ones.
If a project tracks `.hack/.internal/`, every run of a newer generator leaves its
working tree dirty, and switching between stable Hack and `hack-next` can make
the files change back and forth.

Hack's committed `.hack/.gitignore` already ignores `.internal/`, but an ignore
rule does not untrack files that are already committed. Before a `hack-next` run,
run stable `hack doctor` in the project. Its generated-files check lists any
tracked `.hack/.internal/` paths. `hack doctor --fix` removes them from the Git
index with `git rm --cached` and keeps the files on disk; commit that removal.
See [ignore rules](../env.md#ignore-rules-committed-hackgitignore).

### Printed commands name your launcher

Stable `hack` stays on your PATH, so `hack-next` never tells you to run a
bare `hack`. Commands it prints, such as the next steps of `init`,
`global install`, `upgrade check` and `upgrade apply`, the `native setup` fix and
the Compose-backend hint, name the launcher the command ran through:

| You ran | Printed commands start with |
| --- | --- |
| `hack-next` | your channel's launcher by full path, `$HOME/.hack-next/bin/hack-next` by default or `<root>/bin/hack-next` for a `--root` install (it is not on PATH) |
| a bundle's `hack-v5` | that bundle's `hack-v5`, by its full path |
| stable `hack` | `hack` |

A Compose run also prints `HACK_RUNTIME_BACKEND=compose` in front. A custom
`HACK_NATIVE_HOME` is the one exception: `hack-next` refuses it, so that fix
names the selected bundle's `hack-v5` instead.

Messages about the native image builder (from `up`, `native setup` and
`doctor`) print a launcher under your home from the home, as
`~/.hack-next/bin/hack-next native setup --accept-downloads`. It is the same
launcher, runs as pasted, and keeps the home directory out of saved reports.

## Upgrade, roll back and return to stable

The standalone manager runs through the launcher. For `5.0.0-next.38`,
let candidate commands exit and stop the affected native projects and
runtime before changing versions. Use `select` for a version you already
installed. If the manager refuses a busy channel, keep the original home.
Online upgrades require a newer manager than the one shipped in .38.

Bundles starting with .39 include `hack-cli-compat`. Managers from
`5.0.0-next.38` and earlier cannot install that file. First
[replace the manager](#rollback-recovery-and-replacing-the-manager) using the
download from the target release. Then run `upgrade` again. A fresh channel
already has the manager for its release.

```sh
"$HOME/.hack-next/bin/hack-next" --manager status
"$HOME/.hack-next/bin/hack-next" --manager upgrade --version 5.0.0-next.NEWER
"$HOME/.hack-next/bin/hack-next" --manager rollback --version 5.0.0-next.OLDER
"$HOME/.hack-next/bin/hack-next" --manager select --version 5.0.0-next.INSTALLED
"$HOME/.hack-next/bin/hack-next" --manager stable
"$HOME/.hack-next/bin/hack-next" --manager upgrade-manager
```

`NEWER` and `OLDER` stand for prerelease numbers: `upgrade` takes a version newer than
the selected one, and `rollback` takes an older version you already installed.

`select` takes any installed version, older or newer. Use it to move
forward again after a rollback. The .38 manager refuses `upgrade` for a
version that is already installed.

### Managers with online upgrades

Newer managers can also use `upgrade` to select an installed newer version in
the same native-home lineage. A version bound to an independent native home
still requires an explicit `select`, so an upgrade cannot silently change which
retained data you use. This distinction does not apply to Compose-only Linux.

`install --version VERSION` downloads, verifies and retains a bundle without
changing an existing selection. The first install selects its initial bundle.
`upgrade` installs and selects a newer bundle while keeping the previous one.
Both work while MCP servers, daemons and host exec sessions run. A reviewed
`upgrade-manager` also replaces the retained manager while those processes run,
so an existing busy channel can adopt this behavior. New launches
continue during download and verification; only the short publication and launch
pinning steps coordinate. Another installer must finish before a new one starts.
The manager retains the original lifetime-lock inode and uses the existing
`versions` and `bin` directory inodes for writer and snapshot coordination.
This leaves predecessor channel layouts unchanged on inspection or refusal.
Launches wait through a publication snapshot; stage cleanup uses the same
coordination as validation. Status releases its snapshot before sampling processes.
Running processes keep their original executables. Neither command stops a pool,
restarts a daemon, or migrates native state. Native executor compatibility checks
still apply; a different provider pin can require an idle-pool setup upgrade.

`--manager status`, `hack-next upgrade check` and `hack-next doctor` report the
installed/selected version and observed processes grouped by running bundle,
including their PIDs. Process enumeration is a sample; an unavailable process
table reports unknown, and a process that hides its executable path may be omitted.
These observations never authorize stopping a process.

### Rollback, recovery and replacing the manager

Before `select`, `rollback`, `stable` or `uninstall --apply`,
let launchers exit and stop affected native graphs and runtimes. These operations
retain the exclusive lifetime lock and native quiescence checks.
`rollback` selects a retained older bundle. With the shared-home manager,
`upgrade` keeps the original native volumes, CLI state and project mapping.
`--manager status` reports the selected `native_home` on macOS. Keep the
version directory that owns it. Installations created with an older manager
keep their separate homes. Before upgrading, select the version with your data
and replace the old manager using the procedure below. Rollback selects the
earlier executable against its recorded home. It cannot reverse a provider or
application data format change.

A Direct VM can use an installed home without ever starting the shared pool.
The pool can still say `uninitialized` after `hack-next down`. Keep the stopped
project's files, including its volume directories. If the manager reports
“Uninitialized home contains runtime or unknown state”, check both versions
and the home with `--manager status`. Use the verified standalone download and
the `upgrade-manager` procedure below to replace an older manager. Running the
old manager again cannot add the new check.

For a switch between two installed versions that share this home, the manager
uses the newer bundle to check the stopped Direct projects. Both versions must
still pass their own pool checks. A busy worker, an incomplete shutdown or a
changed ownership record prevents the switch. Leave the current selection
and data intact. Finish the stop with the owning version and check its project
status before retrying. If neither version supports this check, keep the current
selection. This procedure does not authorize uninstalling a home with retained
data or switching to an unrelated home.

For example, a newer CLI can record which Docker daemon owns a native-format
project running on Compose. After a rollback to `5.0.0-next.38`, `ps --json` on
Compose can report “Native Compose state is unsafe or changed” even for a
stopped project. Keep the original Docker settings and the saved project state.
Do not delete or edit the record.

If this started after rollback, let candidate commands exit and stop affected
native runtimes. Select the installed version that last ran the project.
Replace `NEWER` with its prerelease number and use the same checkout and branch.

```sh
"$HOME/.hack-next/bin/hack-next" --manager select --version 5.0.0-next.NEWER
"$HOME/.hack-next/bin/hack-next" config get runtime.engine --json
```

Once you confirm Compose, run `"$HOME/.hack-next/bin/hack-next" ps --json`.
If it still refuses, verify the original Docker context and daemon before
trying to start the project.

`stable` deselects the prerelease: `hack-next` then reports that no prerelease is
selected, all bundles and homes are retained, and your stable `hack` is unchanged.

If a recorded version folder is missing, the manager names it on stderr. When the
selected folder and its data owner are intact, the launcher, status and upgrade still work. Status
omits the missing version, and the next selection write drops its record.
If the selected folder is missing, run the printed `--manager install --version`
command to reinstall that version, or `--manager rollback` if the previous version
is available. Reinstalling an upgraded bundle uses its recorded home. If the directory
that owns shared data is missing, restore that original directory first.
An incomplete or altered folder still fails verification. If an older manager
stops at `ENOENT`, use the standalone manager replacement procedure below with
a release that includes this fix.

A bundle whose layout the installed manager does not understand needs a newer
manager first. Such an `upgrade` refuses, names the unknown file and this step,
and changes nothing. The installed manager cannot fetch a newer one:
`upgrade-manager` installs the executable it is run from. Download the
standalone manager from the release you are upgrading to, verify it against that
release's checksums, then run the downloaded file against your channel root.

| Platform | Download | Checksum file |
| --- | --- | --- |
| Apple Silicon macOS | `hack-next-manager-darwin-arm64` | `INSTALLER-SHA256SUMS` |
| Linux x86_64 | `hack-next-manager-linux-x86_64` | `SHA256SUMS-linux` |
| Linux arm64 | `hack-next-manager-linux-arm64` | `SHA256SUMS-linux` |

The example names `v5.0.0-next.41`. Set `V` to the **target** release without
the leading `v` before running either example. Both downloads and the upgrade
use that setting. For a bundle with `hack-cli-compat`, use the newer manager
from the release containing that file. The next.38 manager cannot add support
for it. If the newer manager refuses to validate your older channel layout,
install into a fresh `--root` instead. If you use a custom channel root,
replace both occurrences of `$HOME/.hack-next`.

On Apple Silicon macOS, verify the checksum and signature before running the
downloaded manager.

```sh
V=5.0.0-next.41 &&
release="https://github.com/hack-dance/hack/releases/download/v$V" &&
dir=$(mktemp -d) && cd "$dir" &&
curl --fail --location --proto '=https' --proto-redir '=https' --tlsv1.2 \
  "$release/hack-next-manager-darwin-arm64" \
  --output hack-next-manager-darwin-arm64 &&
curl --fail --location --proto '=https' --proto-redir '=https' --tlsv1.2 \
  "$release/INSTALLER-SHA256SUMS" \
  --output INSTALLER-SHA256SUMS &&
grep '[ *]hack-next-manager-darwin-arm64$' INSTALLER-SHA256SUMS > manager.sha256 &&
shasum -a 256 --check manager.sha256 &&
codesign --verify --strict hack-next-manager-darwin-arm64 &&
chmod 0700 hack-next-manager-darwin-arm64 &&
./hack-next-manager-darwin-arm64 --root "$HOME/.hack-next" upgrade-manager &&
"$HOME/.hack-next/bin/hack-next" --manager upgrade --version "$V"
```

On Linux, choose the manager for your architecture and verify it against the
Linux checksums.

```sh
V=5.0.0-next.41 &&
release="https://github.com/hack-dance/hack/releases/download/v$V" &&
case "$(uname -m)" in
  x86_64) manager=hack-next-manager-linux-x86_64 ;;
  aarch64|arm64) manager=hack-next-manager-linux-arm64 ;;
  *) echo "Unsupported Linux architecture" >&2 && false ;;
esac &&
dir=$(mktemp -d) && cd "$dir" &&
curl --fail --location --proto '=https' --proto-redir '=https' --tlsv1.2 \
  "$release/$manager" --output "$manager" &&
curl --fail --location --proto '=https' --proto-redir '=https' --tlsv1.2 \
  "$release/SHA256SUMS-linux" --output SHA256SUMS-linux &&
grep "[ *]${manager}$" SHA256SUMS-linux > manager.sha256 &&
sha256sum --check manager.sha256 &&
chmod 0700 "$manager" &&
"./$manager" --root "$HOME/.hack-next" upgrade-manager &&
"$HOME/.hack-next/bin/hack-next" --manager upgrade --version "$V"
```

Run the block for your platform as one command. Each step uses `&&`, so a failed download, a
missing or mismatched checksum, or a failed signature check stops before the
manager runs. The work happens in a new private temporary directory.

The manager replacement serializes publication, recognizes only
reviewed predecessor managers and the standard launcher, and keeps every installed
bundle, home and selection. A reviewed local archive can be installed with an
independently obtained digest through `--archive /path` and `--sha256 DIGEST` on
`install` or `upgrade`.

Selection changes commit by one atomic receipt replacement. A failed download,
checksum, signature or pre-publication quiescence check preserves the previous
selection. An interruption during receipt publication can leave either selection;
if durability is reported as unknown, inspect the on-disk status before retrying.

If the manager stopped after publishing a version but before recording it,
check `"$HOME/.hack-next/bin/hack-next" --manager status`. Retry the same
`install` or `upgrade` with the same version and archive. The .41
manager verifies a fresh copy against the retained bundle, signatures and
original home identity. A match lets it finish without replacing the bundle
or homes. It refuses a different archive, a different home owner or an
unregistered independent home that already contains data. Older managers,
including next.38, can refuse the retry. Keep the directory intact and use
the verified .41 manager upgrade procedure above.

Retained bundles and homes are preserved. Old or foreign roots refuse; do not delete or rewrite a
root to bypass ownership checks. If you previously exported native selectors in
your shell, unset `HACK_RUNTIME_BACKEND`, `HACK_NATIVE_BINARY`, `HACK_NATIVE_HOME`,
`HACK_HOME` and `HACK_GLOBAL_CONFIG_PATH` before running stable Hack.

The [prerelease channel guide](prereleases.md) covers versioning, platform support
and publication gates; [the native backend reference](native-candidate.md) covers
provider preparation and the supported command subset.
