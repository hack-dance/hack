# Hack desktop app (preview)

An unsupported preview of a native window for Hack. It lists every project,
its state and services, and runs Start / Stop / Restart / Open. It is a view
over the `hack` CLI and the `hackd` socket. It keeps no state beyond window
layout and the chosen CLI, and holds no credentials. Every action runs `hack`
as you. For a packaged build, see [Install Hack Desktop](../../docs/versions/v5/guides/install-desktop.md).
The user-facing page is
[docs/versions/v5/guides/desktop-app.md](../../docs/versions/v5/guides/desktop-app.md).

| Crate | What |
|---|---|
| `core` (`hack-desktop-core`) | Models, CLI runner with timeouts, read-only hackd client, project state, view models, fixtures, and the `hack-desktop-state` binary. No GUI dependency. |
| `app` (`hack-desktop`) | The window, built with [gpui-kit](https://gpui-kit.com/) `=0.9.1`. |
| `ui` (`hack-desktop-ui`) | Design v1 tokens and components, and the `hack-desktop-gallery` fixture gallery. Spec and renders: [DESIGN-V1.md](DESIGN-V1.md). |
| `term` (`hack-desktop-term`) | The terminal panel, on libghostty-vt. See [term/DECISION.md](term/DECISION.md). |
| `menubar` (`HackMenuBar`) | Standalone macOS Swift status-item helper bundled inside `Hack Desktop.app/Contents/Library/LoginItems/HackMenuBar.app`. Build & test with `xcrun swift test --package-path menubar`. |

This is its own Cargo workspace with its own lockfile and target directory. It
does not touch `packages/runtime-core` or `packages/config-compiler`.

Design and the CLI/daemon requests the app depends on: [DESIGN.md](DESIGN.md).
Test harness details: [TESTING.md](TESTING.md). Doctor's tool audit:
[DOCTOR_TOOLS.md](DOCTOR_TOOLS.md).

## Build, run and test

Run Cargo from `apps/desktop` so rustup or mise selects the workspace compiler
from `rust-toolchain.toml`. The repo root keeps its own pin. Use macOS 15+ or
Linux with Wayland or X11 and Vulkan. On Linux, install `clang`,
`libfontconfig-dev`, `libwayland-dev`, `libxkbcommon-x11-dev`, `libx11-xcb-dev`,
`libssl-dev`, `libzstd-dev` and `libvulkan-dev`.

```sh
cd apps/desktop
bash scripts/build.sh                 # provision libghostty-vt inputs, then build (extra args go to cargo)
bash scripts/test.sh                  # pinned nextest, one process per test, then doctests
cargo run -p hack-desktop             # live data from the CLI and a matching hackd
cargo run -p hack-desktop -- --list-fixtures
cargo run -p hack-desktop -- --fixtures failed-start --theme dark
```

`scripts/build.sh` builds `target/<profile>/hack-desktop` with the terminal
panel. It is the only step that uses the network: it fetches the pinned
libghostty-vt inputs that are missing into `target/ghostty-inputs` and checks
each against the sha256 in `term/scripts/provision-ghostty.sh`. Cargo then
builds offline from that directory (`.cargo/config.toml` names it; an exported
`GHOSTTY_RELEASE_DIR` wins). A build without the inputs stops and names the
missing file and the script to run.

On macOS the terminal panel is always built. On Linux it is the opt-in
`terminal` feature, which `scripts/build.sh` turns on. With it the bottom
drawer is the only log view: its Logs tab has a pill per service (with the
service's CLI colour) and **All**, **Pause** / **Resume**, and find (Cmd-F),
and a service's Logs action opens it filtered. Without the feature the window
keeps its Logs tab.

`scripts/test.sh` needs the repository-pinned `cargo-nextest` (install it with
`scripts/install-cargo-nextest.sh` at the repository root). It runs with zero
retries and gives the tests a private `HOME` and `HACK_HOME`. Plain
`cargo test --workspace` is not the supported command: threaded libtest runs
can race on process creation and descriptors. For a repeated macOS run use
`HACK_DESKTOP_TEST_REPETITIONS=200 bash scripts/test.sh` (only `1` or `200` is
accepted).

### Check the live data path without a window

```sh
cargo run -p hack-desktop-core --bin hack-desktop-state            # all projects
cargo run -p hack-desktop-core --bin hack-desktop-state -- --project <name>
cargo run -p hack-desktop-core --bin hack-desktop-state -- --reads 3 --compact
```

`hack-desktop-state` reads exactly what the window reads and prints the list
and each project's detail as JSON. It also prints which CLI it used and the
others found (`cli`), the hackd socket it read, and how long each step took
(`read_steps`). `--reads <n>` reads `n` times in one process, so later reads
are warm like the window's. It runs no action, opens no window and writes
nothing.

## What the app shells out to

Every command runs the selected CLI by absolute path, in a checked context: a
clean environment with an allowlist, and a `PATH` of directories no other user
can change. The CLI's version comes from `hack version --json`.

| Area | Commands |
|---|---|
| Project list | hackd `/v1/projects` and `/v1/status`; `hack ps --json` per native project, up to 8 at a time |
| Lifecycle | `hack up` / `down` / `restart` / `open` (Compose progress via `--json --progress`); per-service Restart / Stop through `hack` with the checkout, Compose project and service |
| hackd | `hack daemon status --json`; `start`, `install`, `restart` only from their buttons |
| Services, Stats | `hack usage --json --by-service --path <root>` every 5 s while visible; `hack usage --json --details --no-host`; `hack ps --json` for the emulated flag; `hack native disk-usage --json` |
| Logs | `hack logs [--branch <b>] [--no-follow] --tail 500 --pretty [<service>]` in the drawer; `hack logs --json` in the Logs tab of builds without the drawer |
| Instances | `hack ps --copies --json` |
| Archived | stale entries from the project list; **Remove all** runs `hack projects prune` in the drawer |
| Files | `hack files ls` / `cat` with `--json --no-interactive` (`hack.files.v1`) |
| Env | `hack env list --json`, `hack env get <KEY>`, `hack env add ... --value-stdin` (values go on stdin, never argv) |
| Terminal panel | `hack exec [--branch <b>] <service> -- bash` (falls back to `sh`); `hack host shell --env <overlay> --scope <scope>`; the user's login shell |
| Doctor | `hack doctor --json` once for the machine and once per registered checkout; Fix all runs repairs one at a time in the terminal panel |
| Upgrade | `hack upgrade check`, `review`, `snapshot`, `rollback` with `--json` |
| Add a service | `hack service add <id> --json --dry-run`, then `--expect-revision <rev>` to save |
| Global config | The CLI's global `hack.config.json`, edited in place (path by the CLI's rule) |
| Changes | `git status --porcelain=v1` limited to `.hack/` |

The app never runs `hack autostart` and never runs a repair, upgrade step or
update unless you press its Run or Fix all button.

## Which CLI and which hackd

The app looks for `hack` and `hack-next` on `PATH`, then checks
`~/.hack/bin/hack`, `~/.hack-next/bin/hack-next` and both names under
`~/.local/bin`. This lets Finder find a user launcher even when it starts
Desktop without your shell's search path. If you chose a custom install in
Desktop, the app and menu bar also check that exact saved launcher when
Finder omits its directory. They leave your shell's `PATH` alone. Keep the
settings file and its folder private. The same ownership and interpreter
checks apply to every launcher. Among compatible Hack 5 installs the app prefers
your saved choice, then stable, then prerelease. A `hack` launcher reporting a
preview version counts as a prerelease. When every readable CLI is
incompatible, Setup names the installed version and blocks the other steps.
Keep the launcher path intact. A channel script finds its manager relative to
its own invocation path, so symlinking just the script can break it.
The choice is saved in `~/Library/Application Support/dance.hack.desktop/settings.json`
on macOS and `$XDG_CONFIG_HOME/hack-desktop/settings.json` elsewhere. No
environment variable selects the CLI.

The **Routing and DNS** dot reflects reported checks. A Native listener,
route or trust warning also counts, even when it appears under Native in
Doctor. A machine report without any routing or certificate check leaves
the dot unknown. To verify a project, open its HTTPS URL in the browser
you use for development.

The app reads the hackd that the selected CLI reports
(`hack daemon status --json` → `socket_path`), not a socket under `HACK_HOME`.
`hack-next` keeps its own hackd and registry. If the list is empty, compare
the selected CLI's `projects` output with the installation that started
your projects. On first load, if a matching daemon responds with
`inventory_unavailable`, Desktop asks the same CLI for saved names with
`projects --observe --json`.
It checks the daemon's identity before and after the read. For a preview
without an explicit backend, the read stays in the Native home even if a
global preference would select Compose. These names have unknown
runtime status and no logs or controls. A timeout or version mismatch still
shows the daemon error.

If Desktop already has a live list for that installation, a declined refresh
marks the list stale. Your selected branch, log filter and open editor stay
in place. Switching installations clears the previous list.

A preview with only Native projects, saved names or an empty list offers
**Check Compose**. It runs the selected CLI once with the Compose backend
and `projects --observe --runtime --all --summary --json`. Only this button
requests the separate snapshot. It never supplies actionable daemon rows.
Changing the CLI or loading live Compose rows clears the snapshot.

A linked Git worktree can be the registered project folder. If it selects a
branch automatically, choose that branch in the sidebar for logs and controls.
Desktop keeps the main instance separate. Disabling automatic branch selection
in the project makes its normal main target available again.

The global `runtime.engine` preference can select Compose for project
discovery while `hack-next daemon status --json` still reports the preview
socket. Compare that status with
`HACK_RUNTIME_BACKEND=compose hack-next daemon status --json` to check
which daemon owns each list. This override applies to one command.
An empty preview list does not mean that Compose stopped your projects.
Use the CLI that owns those projects for changes. Checking the Compose list
does not move them, restart a daemon or change the global engine.

Start and Restart hackd run the selected CLI with
`HACK_MCP_COMMAND` naming the same executable, so hackd is never started from
another `hack` on `PATH`.

If Start reports an error and you later start the selected daemon in a
terminal, choose **Check again** on the hackd pane. A fresh running status
with a healthy API and matching versions clears the old Start error.
A running daemon alone cannot confirm a restart. Setup shows any error
saving your CLI choice until you select a CLI successfully.

Equal version strings match. Otherwise the app asks the CLI
(`api_compatible`) once per version pair. With a stable CLI an older hackd
offers **Restart hackd** and a newer one offers `hack update`. A v5 preview
cannot replace an incompatible daemon. Stop it with the installation that
started it, select the preview and start hackd. See
[Upgrade the preview daemon](../../docs/versions/v5/guides/desktop-app.md#upgrade-the-preview-daemon).
When another install shares the same hackd
home, a mismatch offers neither, because the other install would replace
hackd again. A forwarding launcher that reports the same absolute executable
path, version and backend as the selected CLI counts as the same install.
A matching version or socket alone is insufficient.

Live reads refresh every 2 s with a matching hackd and retry every 10 s when it
is unavailable. Without a matching hackd the list shows Unknown states and
disables project actions; the app has no CLI project-list fallback. Only one
machine action (Setup's daemon steps, Start / Restart hackd, upgrade Snapshot
and Restore) runs at a time.

## Project Config

Select **Config** on a Compose project. **Map** shows the effective routes,
dependencies, and env values. Use **Viewing as** to select a checkout and
**Env** to select its overlay. **Edit**, **Env layers**, and **Source** share
one set of pending changes. **Save** validates and writes the selected files.
If a file changes on disk while you edit, the save dock offers **Reload**.
Route changes offer a restart. Env-only edits take effect on the next start.

The Worktrees section shows effective branch and inheritance settings,
including camelCase keys in existing project files. To override an inherited
env value with an empty string, open its cell, clear the input, and press Enter.

On macOS, Desktop asks about unsaved Config drafts before Dock Quit,
logout or shutdown. It cancels the system request while you decide. **Save
all** uses the usual checks. **Discard** quits without writing the drafts.
After saving or discarding, repeat logout or shutdown if needed. Force Quit
cannot offer this protection. Desktop keeps drafts in memory only.

## Fixtures, screenshots and drives

Every designed state has a fixture; `--list-fixtures` lists them, including
`--logs-fixture` states. The `screenshots` feature renders offscreen (WGPU on
Linux, Metal on macOS) and opens no window:

```sh
cargo run -p hack-desktop --features screenshots -- --screenshots /tmp/shots
cargo run -p hack-desktop --features screenshots -- --sequence /tmp/seq
bash scripts/build.sh --features screenshots
target/debug/hack-desktop --setup-frames /tmp/setup
target/debug/hack-desktop --service-screenshots /tmp/service
target/debug/hack-desktop --command-screenshots /tmp/commands
target/debug/hack-desktop --config-screenshots /tmp/config
```

Renders live in [screenshots/](screenshots/), for example
[fixtures, light](screenshots/fixtures-light.png) and
[fixtures, dark](screenshots/fixtures-dark.png).

`--drive <steps>` runs a steps file in the real window (`--hidden` keeps it
offscreen), quits the app, waits 5 s, and fails if any process a terminal tab
started is still alive. It needs a build with the terminal panel. The step
words (`select`, `logs`, `host`, `container`, `env`, `key`, `type`, `paste`,
`expect`, `tab`, `env-set`, `env-add`, `use-cli`, `expect-cli`,
`expect-usage`, `check-container`, `wait`, `quit` and others) are documented at
the top of `app/src/drive.rs`.

Harnesses under `scripts/`:

| Script | What it checks |
|---|---|
| `env-drive/run.sh <binary> [passes]` | Env editing against this checkout's CLI (`bun index.ts`) in a temp `HOME`/`HACK_HOME`, with a fake hackd. The secret must not appear in any plaintext YAML. Needs `bun` and `python3`. |
| `upgrade-drive/run.sh <binary> [passes]` | Snapshot, `hack upgrade apply --only ignore-rules`, and Restore against the real CLI in a temp project. |
| `usage-drive/run.sh <binary> [passes]` | Visible Services-tab usage against a stand-in CLI and fake hackd: checks per-service reads, `ps` emulated flag, branch isolation (`demo` vs `demo preview`), missing-sample negative control (`partial` omits total and renders dashes), switched-away suppression, legitimate machine stats (`usage --json --details --no-host`), and `doctor --help` within a read-only allowlist. Opens a visible fixture window. |
| `usage-drive/run-hidden.sh <binary> [passes]` | Hidden-window suppression (`--hidden`) against the same fixture: asserts zero `usage --json --by-service` and zero `ps --json` calls while hidden and when switched away, while verifying legitimate machine-wide `usage --json --details --no-host` stats sampling and `doctor --help` remain read-only. Runs offscreen. |
| `hackd-drive/hackd.steps` | The hackd pane on the `hackd` fixture. |
| `setup-drive/fixture.steps` | The Setup flow on the `empty` fixture. |

`term/scripts/check-ghostty.sh` builds and tests the app with the terminal
feature.

## Limits

- Native projects: each needs its own `hack ps` (about a second through a
  launcher that verifies its bundle), and native CPU and memory show a dash
  because the CLI does not report native usage.
- Closing a service-shell tab ends the `hack exec` session on the host but not
  a background job that shell started inside the container.
- The Logs tab bounds what the app keeps (10,000 lines, 8 MB), not the CLI's
  own memory for a single huge or unterminated service line.
- Doctor normally requires tools, their directories and script interpreters
  to be owned by you or root, with no group or other write access. On macOS
  it also accepts the Docker CLI and plugins in
  a verified Docker Desktop or OrbStack bundle under a root:admin group-writable
  `/Applications`. It checks the publisher's signature and runs a private copy.
  Docker probes use a local socket. Shared libraries a binary loads are outside
  these checks. See [Doctor's tool audit](DOCTOR_TOOLS.md#docker-cli-and-plugin-discovery).
- On Linux, Files' **Open in editor** needs `xdg-mime` and `gtk-launch`.
- Copied env values are marked concealed on macOS only. On Linux the 60-second
  clear is the only protection.
- No Activity tab, and no way to change always-on projects or apply a whole
  upgrade from the app.
