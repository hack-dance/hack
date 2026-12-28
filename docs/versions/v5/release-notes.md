# What's new in Hack 5.0

Hack 5 keeps the v4 project model. Your `.hack/` folder, your encrypted env
values, branch instances and lifecycle processes carry over. Published stable
`v4.3.1` uses Docker Compose, and existing Compose users can keep Compose and
their existing data in v5. The separate `v5.0.0-next.41` preview ships
the Rust CLI with its bundled compatibility executable. On Apple Silicon,
eligible new native projects run in their own Direct VM. Existing pool
projects keep their data in the shared pool. Existing Compose projects
with retained data use Compose by default. Stop stable `hackd` before
using the same `~/.hack` home on Compose. Linux candidates use Compose.
The stable v5 release is still being qualified.

If you use the .38 manager, [replace it with the verified .41 manager](native/install.md#rollback-recovery-and-replacing-the-manager)
before upgrading. The old manager cannot install `hack-cli-compat`.

### Changes in preview .41

- Desktop on macOS and Linux checks `~/.local/bin` for `hack` and `hack-next`,
  even when you open the app from Finder or a desktop menu.
  A compatible saved choice still takes priority.
  After a successful daemon check, Desktop clears an earlier start warning.
- If a cached project row came from a different engine, `hack projects --json`
  reads the list again. Each daemon still uses its own project list.
- On macOS, routing diagnostics distinguish a successful DNS lookup from
  a working HTTPS connection. Check the [browser network guide](guides/macos-browser-network.md)
  when a local hostname resolves but the page does not load.

### Changes in preview .40

- Direct VM now [forwards Mac saves to file watchers](native/limits.md#hot-reload-in-a-direct-vm).
  If your VM started on .39, replace it once from the project directory.
  The `restart` command keeps the existing VM. With the default install, run

  ```sh
  "$HOME/.hack-next/bin/hack-next" down
  "$HOME/.hack-next/bin/hack-next" up -d
  ```
- When a service exceeds its shutdown grace period, [`down --json`](guides/run-project.md)
  lists confirmed Direct VM timeouts in `killTimeouts`. Older guests
  cannot report them.
- Compose command arguments now accept a regular expression ending in
  `$/`. The escaped spelling `$$/` still works.
- Automatic Native startup uses the [preview daemon directory](upgrade.md#check-the-daemon-after-upgrading).
  Compose skips automatic daemon startup during `global up`.

In short:

- **When you upgrade:** deal with the old daemon, install tmux, and check your
  scripts for the changes in section 1.
- **Every day:** `hack env list` hides values; starts wait for migrations;
  `exec` and `run` keep the overlay.
- **New:** an upgrade assistant, single repairs in `hack doctor`, a history of
  starts and stops, and background commands.
- **Optional:** the agent plugin, and the native backend preview on Apple Silicon.
- **Gone:** hosted accounts, the dashboard, Hack Tickets and zellij.

```mermaid
---
title: Upgrading from v4
---
flowchart LR
  Prep["Stop zellij, back up"] --> Install["Upgrade hack"]
  Install --> Check["hack upgrade check"]
  Check --> Apply["snapshot and apply"]
  Apply --> Try["Run each project"]
  Try --> Keep{"App works?"}
  Keep -->|yes| Clean["Clean up later"]
  Keep -->|no| Back["Roll back"]
  class Clean ok
  class Back fail
```

## 1. What you meet first when you upgrade

### How a standard v5 build chooses an engine

On Apple Silicon, builds with automatic selection prefer native when the
installed bundle matches and macOS reports virtualization support. Linux
and Intel Macs keep Compose. A stopped container or labelled volume left
after `hack down` can keep an existing project on Compose. Hack refuses to
guess when it cannot verify ownership. Check Docker access and the selected
checkout before starting.

Run `hack config get runtime.engine --json` in the checkout. The environment
overrides the project setting, which overrides the machine setting. Use
`hack config set runtime.engine compose` to keep a project on Compose.
The [install guide](install.md#check-the-selected-engine) explains when
Hack can fall back before startup. Hack never moves volumes or retries a
failed start on the other engine.

Direct VM now enters the working directory as the service user, including
for `exec` and `run`. If an image starts in a home directory the user cannot
enter, choose an accessible path with `working_dir` in Compose or
`working_directory` in your existing native project file.
See [Direct VM limits](native/limits.md#direct-vm-projects).

If a starter with a shared folder will not start, check that the service
user can enter the mounted directory and read the project files. A mount
can hide the working directory in the image. Keep private files out of
the share.

In `5.0.0-next.39`, a file watcher inside a Direct VM can miss a save on
the Mac. If your development server keeps running old code, restart the
project with the same launcher you used to start it. For example, run
`"$HOME/.hack-next/bin/hack-next" restart` in the checkout if you installed
the preview in its default location. This restarts every service in the
project.

### Other upgrade changes

| Change | What to do |
| --- | --- |
| **An old `hackd` may still be running after an in-place upgrade.** | Run `hack daemon start --json`, then check `hack daemon status --json`. If Hack keeps the old daemon running because the service `PATH` is unsafe, follow [Upgrade from v4](upgrade.md#2-upgrade-the-cli). |
| **`hack session` needs tmux.** Zellij is removed. | Install tmux. Stop any project that has saved zellij state with the v4 CLI first. |
| **Hack options go before your command.** In `hack exec`, `hack run`, `hack host exec` and `hack env exec`, everything from the command's first word on belongs to that command, including `--json` and `--help`. v4 read Hack flags anywhere, so a tool's own flag after the command could be refused. v5 passes everything after the command to it. | Move Hack options in front of the command in your scripts. |
| **Native `hack up` and `hack restart` return once every container has started, not once every service is ready.** Health checks and routes keep warming after it returns, and `up.after` hooks run at that point, as with Compose `up -d`. `hack exec` and `hack run` wait for ready on their own. | A script or hook that calls a project URL right after `up` should run `hack up --wait` (the old behaviour). `--json` results say `readiness: "warming"` or `"ready"`. |
| **Env migration keeps your old files.** v4's `hack doctor --migrate-env-config` deleted them. | Run `hack env migrate --json` to preview, then `hack env migrate --apply`. Start the project and check it. Then run `hack env migrate --cleanup --apply`. Undo with `hack env migrate --rollback-manifest <path>`. |
| **Managed values that contain `$` are delivered as stored.** v4 let Compose expand `$VAR` inside a managed value. | Check values that relied on that, or that escaped `$` as `$$`. The next `hack up` recreates those services. |
| **In a project that still uses `.hack/hack.env.json`, lifecycle hooks receive only `global` values.** | Move the values a hook needs into the `global` scope. |
| **The text columns of `hack env list` changed.** | Parse `hack env list --json`, not the text. |
| **Plain `hack init` now writes the native-format `.hack/hack.config.json` by default** (with `"schema_version": 1` and no Compose file). Existing Compose-format `.hack/` projects keep working unchanged. | Pass `--compose` (`hack init --compose`) for the legacy `.hack/docker-compose.yml` layout; `--with` requires `--compose`. `--native` stays accepted as a compatibility alias. |
| **Hack no longer writes agent files.** `hack setup sync`, `hack setup cursor`, `hack setup claude` and `hack setup agents` refuse. `hack agent prime` only prints a retirement notice. | Install the optional plugin if you want agent guidance. |

Follow [Upgrade from v4](upgrade.md). It says how to go back.

## 2. What you will notice every day

**`hack env list` hides every value.** It shows names, scopes and source files.
Read one value with `hack env get <KEY>`. See
[Share environment and secrets](guides/share-environment.md).

**A first start no longer times out during migrations.** `hack up -d` keeps
waiting while a one-shot service such as a migration runs, up to 30 minutes.
Image builds and pulls have their own 30-minute limit. In v4, one 90-second
limit covered all of it. See [First project](getting-started.md).

**`hack exec` and `hack run` keep the running overlay.** After
`hack up --env qa`, plain `hack exec api -- env` uses `qa`. You no longer repeat
`--env`. See [Choose where a command runs](guides/run-commands.md).

**Ctrl-C on a foreground `hack up` stops cleanly.** Hack asks the project's
processes to stop and waits for them. A second Ctrl-C forces the stop.

## 3. New commands

| Command | What it is for |
| --- | --- |
| `hack upgrade check`, `review`, `apply`, `snapshot`, `rollback` | Check a v4 machine before the upgrade, apply selected file repairs with a snapshot, and restore those files. It does not install a release or back up application data. |
| `hack doctor --fix --only '<check>'` | Run one named repair and verify it: `hack gitignore`, or `polling watchers`. Doctor also reports settings that make a project slow: emulated images, polling file watchers, mixed CPU types on one volume, and `:latest` images that may be old. |
| `hack activity` | Read the history of `up`, `down` and `restart` for a project. |
| `hack exec --detach`, `hack run --detach`, `hack commands` | Run a long command in the background, then read its output, inspect it or cancel it. |
| `hack env migrate` | Preview, apply, resume, roll back and clean up the env file migration. |
| `hack env hydrate` | Import many values at once into your machine-local env file, from standard input or a file, never from arguments. |
| `hack env overlay list`, `hack env overlay add <name>` | List and create env overlays. |
| `hack autostart` | Start chosen Compose projects at login. |
| `hack usage --json --by-service` | CPU and memory for each service of one project. |

`hack dev`, which runs a repository's own side-by-side development build,
shipped in 4.3.0 and is part of v5. The [command reference](reference/cli.md)
has every flag.

## 4. For scripts and agents

- **With `--json`, stdout is one JSON value.** Output from lifecycle hooks and
  from Compose goes to stderr.
- **`hack up`, `down` and `restart` take `--json --progress`** for a line-by-line
  progress stream on Compose.
- **`hack logs --json` adds `--services` and `--max-line-bytes`.**
- **`hack ps --json` adds `emulated`** for a container that runs under CPU
  emulation, **and `waiting`** for services held behind a one-shot.
- **New read-only reports** for apps and monitors: `hack version --json`,
  `hack projects --json --observe`, `hack global status --json --observe` and
  `hack update --check --json --observe`.
- **`hack config validate --json` reads a Compose patch only with `--stdin`.**
  Without it, validation never reads stdin, so an inherited open stdin cannot
  make it wait. Scripts that pipe a patch add `--stdin`.

See [Scripts and JSON output](guides/machine-output.md) and
[Command and output contracts](reference/command-contracts.md).

## 5. What you can choose to add

**The agent plugin.** v4 wrote instructions into `AGENTS.md` and `CLAUDE.md`
and installed hooks. v5 does none of that. You can install the `hack` plugin
through your agent's own plugin manager. An agent with a shell needs nothing:
most commands have `--json`, and every command takes `--no-interactive`. See
[Agent integrations](integrations.md).

**The native backend preview.** On an Apple Silicon Mac, prepared projects can
run in a Linux virtual machine without a Docker app. Enable the preview with
`hack config set runtime.engine native`. Native and Compose keep
separate data. See [Try native](native/start.md) and
[What works and known limits](native/limits.md).

## 6. What is gone

| Retired | Use instead |
| --- | --- |
| Hosted accounts, organizations and teams | Nothing. Hack is local-only. |
| The web dashboard | `hack status`, `hack ps`, `hack tui` |
| Hack Tickets | The tracker your project already uses |
| Built-in GitHub and Linear integrations | `git`, `gh` and the tracker's own CLI |
| Zellij workspaces | tmux |
| Automatic agent instruction files | The optional `hack` plugin |

Remote, gateway, node and dispatch commands and the macOS app remain in the
repository. They are unsupported.

## Platforms

Hack 5.0 runs on macOS (Apple Silicon and Intel) and Linux (x86_64 and arm64)
with the Compose backend. The native preview is Apple Silicon macOS only. See
[Install](install.md).

## More detail

The [CHANGELOG](https://github.com/hack-dance/hack/blob/next/CHANGELOG.md) lists
every commit.
