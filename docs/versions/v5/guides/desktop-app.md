# Desktop app (preview)

Hack Desktop shows projects and services from the daemon used by your
selected CLI. You can check their status and run common commands.

It is an **unsupported preview**, and you do not need it to use Hack.
It runs on macOS 15 or newer, or Linux with Wayland or X11 and Vulkan.
[Download and install Hack Desktop](./install-desktop.md).

## What it is

The app saves its window layout and which CLI you chose. It holds resource
history in memory and holds no credentials. For every action it runs `hack` as
you, exactly as you would in a terminal.

```mermaid
---
title: The app runs the CLI for you
---
flowchart LR
  App["Desktop app"] -->|"runs commands"| Cli["hack CLI you chose"]
  App -->|"reads projects and status"| Daemon["hackd"]
  Cli --> Daemon
  Cli --> Runtime["Compose or native"]
  Cli --> Files[".hack/ env files"]
```

The app reads its data from the CLI and `hackd`. It collects the points shown
in the Stats charts while the app is open.

## What it shows

Click a caret in the sidebar to show or hide copies and services without
changing the selection. With keyboard navigation, use Tab or Shift-Tab to focus
a project or copy. Left collapses it and Right expands it. Enter or Space
selects the row and opens it. The `5.0.0-next.38` preview supports caret clicks
only on these rows.

| Where | What you see | CLI behind it |
| --- | --- | --- |
| Project list | Projects registered with the selected daemon and their branch instances, grouped by state. Search with Cmd-K (Ctrl-K on Linux). Projects whose folder is gone, and worktrees that were removed, move to a collapsed **Archived** group; **Remove all** there runs `hack projects prune`, which lists what it removes and asks first. | `hackd` (`/v1/projects`); `hack ps --json` for native projects |
| Project header | Start, Stop, Restart and Open, with live phases for local Compose lifecycle actions. Native projects can start when the project is stopped or the native runtime is off. Failed actions show the CLI code, diagnostic and any recovery guidance. | `hack up`, `down`, `restart`, `open`; Compose progress uses `--json --progress` |
| Native startup timing | After Start, shows elapsed startup time and the observed container-start and service-readiness milestones. If the CLI reports a warm-up, the header says **Warming…** and the sidebar says **warming…**. A running service that still needs to pass its health check shows **warming**. A route may take a little longer to answer. | Native `hack up --json`, `data.timings` and `hack ps --json` |
| Resources | Registered project containers and observed attachments, plus allocated and logical host file totals for the selected native home. Partial scans are labeled. | `hackd`; `hack ps --json`; `hack native disk-usage --json` |
| Project header | The project name, an instance switcher, the state, the URL and Open, Restart and Stop (Start when stopped), on one row. Tabs: **Services**, **Instances**, **Env**, **Config** (Cmd-1 to 4, Ctrl on Linux; with a service selected, those keys switch its own views instead); **Files** (Cmd-B) opens a side panel (with a service selected, its Files view) and **Logs** (Cmd-L) the drawer, or the selected service's own Logs view. One line under the tabs says what is wrong or in progress. | `hackd`, `hack ps --json` |
| Services tab | Each service, its state and its routes, with a filter and **Add service**. Finished one-shot services fold into one row. For a running Compose project, also CPU and memory per service, and an **emulated** mark on a service whose image runs under CPU emulation. In the sidebar, a service row's ⋯ menu starts with **Edit service** and **Edit route**, which open Config › Services and routes with that row expanded and its Image or Route host focused. Double-clicking a sidebar service row does the same as Edit service; a row of this tab's table opens the service's details, as before. Editing happens only in Config. | `hackd`; `hack ps --json`; `hack usage --json --by-service` |
| Service Stats | Up to 10 minutes of CPU, memory against the configured limit, and network rates for a Compose service. A short Info list shows the service's runtime details. | `hack usage --json --details --no-host`; `hackd` |
| Logs | For Compose, the drawer has one pill per service (or **All**), **Pause**, and search with Cmd-F. Lines show a coloured service name, dim time and the level, read from JSON, logfmt (`level=warn msg=…`) or a leading `ERROR`/`WARN`/`INFO`/`DEBUG`. Builds without the drawer show a Logs tab. For a native project, Desktop shows a terminal command. Replace `api` in the example with your service name. | `hack logs --pretty [<service>]` for Compose, `HACK_RUNTIME_BACKEND=native hack logs api --no-follow --tail 200` for native |
| Files panel | The selected instance's checkout as a tree: a Hack file opens in **Config** › Source (the config Hack reads as the editable draft; a Compose file or a config Hack passes over is shown read-only, with a link back), other files open in your editor, and Hack's generated files are read-only. Or pick a service to browse a running Compose service's directories, preview files, copy container paths and open worktree files in an editor. | `hack files ls --json`, `hack files cat --json` |
| Env tab | Variable names and values per overlay and scope. See below. | `hack env list`, `get`, `add` |
| Instances tab | The project's copies that run side by side (the main checkout, branch instances and worktrees), one row each with state, backend, path and URL, and Open, Stop and Logs. | `hack ps --copies --json` |
| Config tab | The selected instance's `.hack/hack.config.json`, by section, as a form or as source text. Overview shows what runs on `hack up` and `hack down` and the instance's routes. Lifecycle lists the steps of each stage and edits them in place; Add step adds a hook, a long-running process or a shared helper. Settings lists the options the file sets, each with a switch, a choice or a field, and **Add option** adds another with its default. Services and routes lists each service with its image, route port, dependencies and route; a row expands to edit its image, dependencies, route hostname and port, restart and command. A project that still keeps services in `docker-compose.yml` gets a notice and a link to that file. Both edit one draft. Save writes the file in place, keeps its formatting, and refuses if the file changed since it was read; you then pick Reload, Keep mine or Merge. Drafts stay while the window is open. If you close the window or press Cmd-Q with unsaved changes, **Save all** saves each file in Config with the usual checks and stops at the first file that needs you. **Discard** leaves without saving. **Cancel** keeps the drafts open. On macOS, builds with the system quit prompt also cancel Dock Quit, logout or shutdown while you decide. Repeat logout or shutdown if needed. In `5.0.0-next.38`, save before using the Dock or logging out. Force Quit can still lose unsaved edits. Env values stay on the Env tab. A legacy project (services in `docker-compose.yml`) shows a one-line notice and an Overview panel to **Convert to Hack config**. Preview runs `hack config import --dry-run` and `hack config adopt --dry-run --stop`, writes nothing, and lists what maps where with the line of anything that can't convert yet; the adoption preview decides whether Convert is on. Convert runs `hack config adopt --stop` in the terminal drawer: it stops the project, keeps its containers and volumes, moves `docker-compose.yml` and `hack.config.json` into Hack's keeping and writes `.hack/hack.project.json`. Undo runs `hack config adopt --rollback`; it works when the project is stopped. Saving `hack.project.json` with the same content is fine; if its content changed, `hack up` refuses and names Undo, and Undo keeps the edited file in Hack's adoption archive and prints its path. Until the CLI accepts a changed file, Config shows a converted project's `hack.project.json` read-only, with **Undo conversion** as the way back. | The app reads and writes the file itself. `hack config validate --json` only checks it. |
| Add a service | Pick a catalog service, review the diff, then save it to the project. | `hack service add <id> --json --dry-run`, then `--expect-revision` |
| Global config | The global `hack.config.json`, with the same Form and Source editor as Config: default domain, session multiplexer, proxy address, log stack, daemon and gateway options, with other keys (such as extensions) edited in Source. The file is the one the selected CLI uses: `hack.config.json` in that CLI's own Hack home (a `hack-next` candidate has a private one), or `HACK_GLOBAL_CONFIG_PATH` when the CLI keeps the app's home. | Reads and writes the file directly |
| Changes | Which Hack files in the checkout are modified or untracked: the count on the Config tab, which opens **Config › Not committed**. | `git status` on `.hack/` |
| Terminal panel | Log and shell tabs inside the window. On Linux, only in a build with the `terminal` feature. | `hack logs --pretty`, shells |
| Setup | A step-by-step flow for the CLI, `hackd`, Docker, local domains, HTTPS, and optional start at login. Passing checks advance automatically. | read-only checks and explicit Run actions |
| Doctor | Machine checks once, and project checks for each registered checkout. Entries whose folder is gone are one **Stale entries** row with `hack projects prune`; a check that could not run says why on its row. | `hack doctor --json` |
| hackd | Whether `hackd` runs and matches the CLI, and a summary of always-on projects. | `hack daemon status --json` |
| Upgrade | The upgrade review pane. See below. | `hack upgrade check`, `review`, `snapshot`, `rollback` |

When the CLI does not report something, the app shows a dash and says why. It
does not invent a value.

The `hackd` and **Routing and DNS** sidebar indicators follow the checks shown
in Setup. When a command finishes, the indicator updates with the result of the
fresh check. Dark mode uses Merino Dark. Your Ghostty configuration can override
the embedded terminal's look.

The Stats chart samples running Compose services every five seconds, even
while you view another pane or minimize the window. The Services tab only
requests its per-service usage and emulation details while it is visible.
When a service stops, its recent samples age out of the chart.

Network rates need two samples with the same known container
start time. Rounded Docker counters can leave gaps in the chart. The history
starts fresh each time you open the app or switch CLI installations.

## How it finds the CLI

Desktop looks for `hack` and `hack-next` on its `PATH`. It also checks
`~/.hack/bin/hack` and `~/.hack-next/bin/hack-next`. In `5.0.0-next.41`,
Desktop checks both names under `~/.local/bin` even when Finder omits that
directory from `PATH`.

If a Mac launch from Finder shows **CLI mismatch** but your terminal runs
Hack 5, compare the path in Setup with the launcher you use in the terminal.
For a [prerelease](../../guides/candidate-install.md) in a custom root, quit
Desktop with **Command-Q**. Replace the example root and app path below
with yours and launch the app with the preview on its search path.

```sh
preview="$HOME/my-preview/bin"
"$preview/hack-next" --version &&
  open --env "PATH=$preview:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin" \
    "$HOME/Applications/Hack Desktop.app"
```

Check the version and channel in the status bar. The search path applies only
to this launch. A compatible saved choice still takes priority. Use the
switch in the status bar to cycle through the compatible installs.

It offers only an install that no other user on the machine can change. Among
compatible Hack 5 installs, it prefers the one you chose last time, then stable,
then the prerelease. If the installed CLI is too old, Setup names its version
and shows the later steps as blocked. The status bar names the CLI in use and
its channel, `stable` or `prerelease`. It offers a switch when another
compatible install was confirmed. If no CLI was found, use **Set up Hack** in
the main pane to check your install.

### If the sidebar is empty

Check the CLI and channel in the status bar, then use **Check again** on
the **hackd** page. Desktop asks the selected CLI for its daemon with
`hack daemon status --json`. A green indicator means that daemon answered.
It can have an empty project list even while Compose services are running.

On Apple Silicon the Native preview has its own home. Compose normally
uses the shared Hack home. To compare the two lists without starting
projects, run these commands with your preview launcher.

```sh
preview="$HOME/.hack-next/bin/hack-next"
HACK_RUNTIME_BACKEND=native "$preview" projects --observe --all --json
HACK_RUNTIME_BACKEND=compose "$preview" projects --observe --all --json
```

Use your install path if you chose a custom root. These commands read saved
entries. Add `--runtime` to the Compose command to check live status against
the current Docker engine. Switching between installed CLIs in Desktop
does not import projects. Keep the original project home and its data.

The global `runtime.engine` setting can make the CLI list Compose projects
while Desktop still reads the preview daemon. To see which daemon each
command uses, compare `"$preview" daemon status --json` with
`HACK_RUNTIME_BACKEND=compose "$preview" daemon status --json`. Check
`socket_path` in each result.

In builds after `5.0.0-next.41`, **Check Compose** appears when a matching
preview daemon returns an empty list, only Native or missing projects,
or Desktop recovers saved names after the daemon declines the inventory.
It reads the Compose list once. The snapshot has no live log targets and
does not switch engines or move projects. On `5.0.0-next.41`, use the
commands above.

For a project in the snapshot, run `HACK_RUNTIME_BACKEND=compose hack logs`
in its checkout. Add `--branch <name>` for a branch instance. For a live
Compose project, **Copy command** in the Logs tab selects Compose and
keeps the selected checkout, branch and service. For Native, run
`HACK_RUNTIME_BACKEND=native hack logs <service> --no-follow --tail 200`
in that project's folder.

Your choice is saved in the app's settings file
(`~/Library/Application Support/dance.hack.desktop/settings.json` on macOS,
`$XDG_CONFIG_HOME/hack-desktop/settings.json` elsewhere, by default under
`~/.config`). No environment variable selects the CLI.

When the app cannot check `hackd`, use **Check again** in Setup. The routing
card shows how many DNS checks passed, such as **5 of 8**. When one issue
explains the failed checks, Setup shows it above **Details**. Open **Details**
to see individual results. If Doctor cannot check a project domain, Setup
marks it **Not checked**. Setup excludes those entries from the total and
lets you continue. When a resolver is missing, Setup offers to run
`hack global install` in the terminal panel. Enter your password there.
Setup checks the configuration again when the command finishes. If it fails,
Setup keeps a short error and its hint visible when you close the terminal.
Select **Show output** to read the full message.

Doctor runs only tools in directories that no other user can change. A
directory that only you and the macOS `admin` group can write, as Homebrew
sets up `/opt/homebrew/bin`, is accepted. A directory that anyone can write,
that another group can write, or that another user owns is refused, and the
check names that directory and the permission. To inspect the owner and
permissions, run `ls -ld` with the directory path, for example
`ls -ld /opt/homebrew/bin`. A script tool's `#!` line may
pass bash, sh or dash only `-p`, `-u` and `-e` (as `brew` does with
`#!/bin/bash -pu`); any other argument is refused and named.

### Upgrade the preview daemon

A running daemon can answer status checks and still be incompatible with
the selected CLI. For example, `5.0.0-next.41` cannot restart a daemon
started by `5.0.0-next.40`. Two launchers for the same CLI do not change
which version started the daemon.

Before a restart, Desktop checks which installation owns the daemon.
If a launcher points to another installation or Desktop cannot verify
the owner, the repair stops. This also applies to **Doctor** and **Fix all**.

1. Wait for active commands to finish. Check `daemon status --json` with
   the installation that started the daemon. Confirm the version and
   `socket_path` belong to the preview you intend to upgrade. If a different
   installation owns the socket, leave it running and use its CLI.
2. Before switching versions, run `daemon stop` with that same installation.
   If you already switched, use the preview manager to select the previous
   installed version first. Check the version and socket again before stopping it.
3. Select the new version and run `daemon start` with its launcher. Choose
   **Check again** in Desktop. Confirm `api_compatible` is true and check
   the project list for the selected engine.

## The Files panel

Press **Cmd-B** (Ctrl-Shift-B on Linux), or the panel button at the right
of the tabs, to open Files beside the current tab. It starts at the selected
instance's checkout, as a tree with `.hack` open:

- Hack's own files (`.hack/…`) open in **Config**. Generated files under
  `.hack/.internal` are read-only. Any other file opens in your editor.
- **Filter files** narrows the tree. Symbolic links are listed but never
  followed or opened, so the tree stays inside the checkout.
- The tree reads the disk again when you open the panel or a folder; **Read
  again** rereads all of it.

The picker at the top switches the panel to one Compose service instead, which
starts in its working directory. Click a directory to browse it, or enter a
relative or absolute path under **Go to file**. **Show hidden** includes
filenames that start with a dot.

For a service, each row shows where the file lives. **Worktree** files come from the checkout
and can open in your host editor. **Container** files and files in a named
**volume** have read-only previews. **Copy path** copies the container path.
The preview shows up to 64 KiB of text. The tab needs a CLI that exposes
`hack.files.v1` and a running container with common shell utilities.

## The Env tab

The Env tab shows one overlay at a time. Tabs across the top choose the
overlay (`base`, then each overlay the project has). Pills on the right choose
the scope. [Overlay and scope](run-commands.md#overlay-and-scope) explains the two words.

- **Plaintext values** load with the list.
- **A secret shows dots** until you press its eye, for that one name. It hides
  again after 60 seconds, and when you change overlay, scope, tab or project, or
  the window is hidden or loses focus.
- **Copy** puts one value on the clipboard and clears it after 60 seconds, or
  when the app quits sooner, if it is still there. On macOS the copied item is
  marked concealed, so clipboard managers that follow that convention do not
  record it. Linux has no such convention.
- **Edit** and **+ Variable** open an editor that shows the exact command Save
  runs, for example
  `hack env add API_TOKEN --secret --value-stdin --env staging --service api`.
  The value goes to the CLI on standard input. It is never a command argument.
- **A missing key** is named on its own line. Without the key, secrets cannot be
  revealed, copied or edited.
- **Declared by** appears when the checkout has a native config file
  (`.hack/hack.project.json`, or a `.hack/hack.config.json` with a
  `schema_version`).
  It names each service whose `environment` takes the key through an
  `env_ref`. Click it for every service and the path each `env_ref` sits at.
  It lists declarations only: a service also gets stored keys under their own
  name unless its config unsets them, so **not declared** does not mean the
  service never receives the key.
  With a native `.hack/hack.config.json` the list is a choice ("LOG_LEVEL goes
  to"): tick the services that should take the key and **Apply**. Apply adds
  `environment.<KEY>: { "env_ref": "<KEY>" }` to each newly ticked service and
  removes the key's `env_ref`s from each unticked one, as an unsaved edit in
  **Config**; save it there. The value stays in Env and never goes in the
  file. A service that already sets that name another way (a literal, a
  default, an unset) is left to Config. A converted project's
  `hack.project.json` is listed read-only.

Some things still need the CLI: creating an overlay
(`hack env overlay add <name>`) and, when the key is missing, choosing another
key for one run (`--key-file`, `--key-env`). The app shows these as inactive
buttons that name the command. See [Share environment and secrets](share-environment.md).

## Follow-up banners and Doctor

The project pane shows the highest-priority follow-up. Dismiss it until the
check changes or the app relaunches. Open **Doctor** to see machine and project
checks, or **Check again** to refresh the results.

Setup shows the selected CLI, its version and, when the CLI reports it, the
engine. The command label uses `hack-next` when you select the prerelease
launcher. **Run** and **Copy** use the full path to the checked CLI, even
when a different version comes first on your shell’s PATH.

The Docker step names the installed engine and offers **Skip — I only use native projects**.
If Desktop refuses a Compose plugin, the Compose row names the path, reason
and remedy. Docker engine, DNS and certificate rows show the selected CLI's
results for their own checks.

In a build with the terminal panel, **Run** opens that panel, including
**Start at login** (`hack daemon install`), which first checks that this Hack
home owns the login service. When a step's command cannot run, **Run** is
disabled and the reason is shown under it. **Fix all** runs
available repairs one at a time and checks each result before continuing. It
stops when a repair fails, a check cannot confirm it, or you choose **Stop**.
Enter a password only at the system prompt in the terminal. Use **Review** for
an available upgrade.

## The upgrade review pane

The **Upgrade** row opens the same review the CLI gives you before a v4 to v5
upgrade.

- **Check** is read-only. It shows the CLI's verdict, each blocker, each check
  that could not run, and the plan, one row per step. **Copy** copies a step's
  command. **Run** opens it in the terminal panel, in a build that has one.
- **Save snapshot** keeps a private copy of the files an upgrade changes.
- **Review findings** is read-only. It lists what cannot be applied safely, and
  why.
- **Restore** lists the snapshots and asks before it restores one. It never
  overwrites a file that changed since the snapshot.

The app never runs a whole `hack upgrade apply` on its own. See
[Upgrade from v4](../upgrade.md).

## Menu bar app (macOS)

On macOS, `Hack Desktop.app` bundles a small native status-item helper
(`HackMenuBar.app`) that can stay in your menu bar without keeping the full
window open. Start it with:

```sh
hack desktop --menubar
```

It follows the same boundary as Hack Desktop: it reads `hackd` over the
read-only Unix socket (using long-poll updates when `hackd` is running, or a
10-second check when `hackd` is off), runs the selected `hack` CLI for every
action, and stores no credentials or extra project state.

- **Status icon** — a red dot means a project, runtime or daemon needs
  attention. Otherwise the icon shows the running count. If nothing is
  running, an orange dot means a project is starting or stopping and a
  gray dot means its status is unknown. The icon dims when `hackd` is off.
- **Project status** — open the menu for the counts and project names.
  Only confirmed stops appear under **Stopped**. Hover over a shortened
  project name or description to read it in full. **Docker status unavailable**
  means the last check failed. Projects may still be running. Check the
  connection and press `⌘R` to refresh.
- **Popover actions** — open Hack Desktop (`⌘O`), start/stop/open/view logs for
  projects, start/restart/stop `hackd` or open its log file, toggle opt-in
  **Start at login** (`SMAppService`), and quit the menu bar helper (`⌘Q`)
  without stopping `hackd` or running projects.
- **Linux** — no system tray is bundled on Linux yet. `hack desktop` opens Hack
  Desktop on Linux, and `hack desktop --menubar` reports that the menu bar
  helper is macOS-only.

## What it never does

- It never runs a repair, an upgrade step or an update on its own. Doctor
  fixes, upgrade plan steps and the update command run only when you press
  **Run** or **Fix all**, in the terminal panel, where you see the command.
- It never changes always-on projects. Use `hack autostart`.
- Its setup checks only read. The only `hackd` actions it runs itself are
  `hack daemon start`, `hack daemon install`, and `hack daemon restart` for a
  `hackd` older than a stable CLI, each when you press its button.
- It never asks for an administrator password itself. A step that needs one,
  such as `hack global install` or `hack global trust`, runs in a terminal and
  you type the password at the system prompt there.
- It never puts a secret value in a command argument, a log or an error
  message.
- It never uses a `hack` that another user on the machine could change.
