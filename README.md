<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./assets/brand/hack-mark-dark.svg" />
    <img alt="Hack" src="./assets/brand/hack-mark-light.svg" width="132" />
  </picture>
</p>

# Hack

**Hack on your project, not your setup.**

Hack runs your whole project from one folder committed with the code: the
services, the settings and encrypted secrets, and the helpers around them.
Branches run side by side, each at its own HTTPS address. With a Compose file,
a linked Git worktree on a branch gets its own running copy by default.
The same folder starts the project on another machine with Docker.

- **One command starts a repository.** `hack up` starts the services, loads the
  settings and secrets, and serves the project at `https://myapp.hack.local`.
- **Each branch can have its own running copy.** Each gets its own containers,
  addresses and logs, so three coding agents can test the app at once. With a
  Compose file, `hack up` uses the linked worktree's branch by default. For a
  native-format project on the native backend, use `hack up --branch <name>`.
- **The parts around the containers are declared too.** A sign-in check or a
  migration can run as a lifecycle hook. A tunnel or a worker runs as a host
  process the project declares. `hack down` stops what this copy started and
  nothing another copy still uses. A named overlay changes the settings for one
  command:
  `hack host exec --env qa --scope api -- bun db:migrate`.
- **Nothing is hosted.** The setup is a small `.hack/` folder committed with the
  code. There is no account and no service to sign in to.

```bash
cd myapp && hack up --detach      # → https://myapp.hack.local
hack open                         # open it in the browser
hack logs --pretty                # follow the logs

git worktree add ../myapp-fix -b fix-login
cd ../myapp-fix && hack up --branch fix-login --detach
# → https://fix-login.myapp.hack.local, while myapp keeps running

hack down --branch fix-login      # stop this copy and keep its data
```

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./docs/assets/readme/instances.dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./docs/assets/readme/instances.light.svg" />
  <img alt="A main checkout and two git worktrees each start their own Hack instance, and each instance has its own HTTPS address" src="./docs/assets/readme/instances.light.svg" />
</picture>

Each checkout of the repository starts its own running copy, which Hack calls an
instance. Each instance has its own containers and its own address, so none of
them wait for another to stop.

## Install

You need a running Docker-compatible engine with Docker Compose. Hack runs on
macOS (Apple Silicon and Intel) and Linux (x86_64 and arm64).

[Download Hack Desktop for macOS or Linux](docs/versions/v5/guides/install-desktop.md).

```bash
brew install hack-dance/tap/hack
```

Or without Homebrew:

```bash
curl -fsSL https://github.com/hack-dance/hack/releases/latest/download/hack-install.sh | bash
```

Then set up the machine once (local DNS, trusted HTTPS and the shared proxy):

```bash
hack global install
```

Update with `brew upgrade hack-dance/tap/hack`, or `hack update` for the release
installer. Coming from v4? Follow [Upgrade from v4](https://hack.foo/docs/v5/upgrade).
See [Install](https://hack.foo/docs/v5/install) for details.

## Why it exists

Running one project locally is easy. Running many is not:

- Two projects both want port 3000.
- A repo you have not opened in a month takes an afternoon to start again.
- Secrets sit in `.env` files that people pass around in chat.
- To test a pull request, you have to stop the branch you were working on.

Coding agents made the last one a daily problem. A git worktree gives each agent
its own copy of the files. It does not give it a running app. Copy the same `.env`
into three worktrees and all three want the same ports and the same database, so
an agent either cannot start the app or tests against another branch's server.

Hack treats these as one problem. It runs the whole project, not only its ports.
Docker Compose describes your containers. The `.hack/` folder describes your
project: the Compose file, plus the settings, encrypted secrets, addresses and
helper processes around it. A project has one identity, and Hack uses it to route
`api.myapp.hack.local`, decrypt the project's secrets, start its helper processes,
label its logs, and keep its instances apart.

| The job | A common workaround | With Hack |
| --- | --- | --- |
| Two branches at once | a second clone and changed ports | `hack up --branch review` starts a second instance |
| Local addresses with trusted HTTPS | mkcert, `/etc/hosts` edits, a list of ports | `https://myapp.hack.local`, certificate authority trusted once |
| Secrets and settings | `.env` files passed around | encrypted values committed with the repo |
| "How do I run this?" | a README, a Makefile and asking a teammate | the `.hack/` folder and `hack up` |
| Tunnels, single sign-on, proxies | scripts left running in a terminal tab | processes the project declares; `hack down` stops them |
| Logs | terminal scrollback, gone on restart | saved history: `hack logs --loki --since 2h` |
| A script or agent driving the project | parsing terminal output | `--json` results; newer ones carry stable error codes |

## What you get

**Many projects and branches, each at a real HTTPS address.**

- Every project gets an address such as `https://myapp.hack.local`. Each service
  gets its own, such as `api.myapp.hack.local`. The certificates are trusted on
  your machine once `hack global install` has run.
- `hack up --branch review` starts a second instance of the same project with its
  own addresses. With a Compose file, `hack up` in a linked worktree uses the
  checked-out branch by default. A detached worktree needs `--branch <name>`
  unless `worktree.auto_branch=false` selects the base instance. For a native-format
  project on the native backend, omitting `--branch` selects the base instance.
- An instance has its own containers, so each one has its own database container.
  Instances still share anything outside them: an external database, a
  bind-mounted folder, the same credentials. Hack separates what runs; it is not a
  security boundary.
- `.hack.gy` alias hosts cover OAuth providers that reject local domains.

See [core concepts](docs/core.md) and
[worktrees and watchers](docs/guides/development-runtime-safety.md).

**Settings and secrets that travel with the repo.**

- Settings live in committed YAML files. Each secret is encrypted on its own, so
  the file is safe to commit.
- One key, kept out of git, decrypts them. Linked worktrees share it, and CI passes
  it as `HACK_ENV_SECRET_KEY`.
- Overlays hold the values that differ, for example for `qa`, and a worktree can
  keep local overrides that are not committed.
- `hack env list` shows names and whether each is set, never values. Reading a
  value takes an explicit `hack env get KEY`.
- `hack host exec` runs a command on your machine with the project's settings
  loaded, so scripts do not need `.env` files.

See [env and secrets](docs/env.md).

**Start, stop and inspect the whole project.**

- `hack up`, `hack down` and `hack restart` start and stop the project, including
  the tunnels, proxies and other helper processes it declares.
- `hack logs` follows logs or searches saved history.
- `hack doctor` checks your setup and proposes specific repairs. It also reports
  settings that make a project slow, such as a container image built for another
  processor or a file watcher that polls.
- `hack session` keeps a project's terminal workspace alive when you close the
  terminal or reconnect over SSH.

See [lifecycle](docs/lifecycle.md) and [sessions](docs/sessions.md).

## How it fits together

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./docs/assets/readme/project.dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./docs/assets/readme/project.light.svg" />
  <img alt="Your machine, shared local routing, and project services in the selected backend" src="./docs/assets/readme/project.light.svg" />
</picture>

The `hack` command reads the project's `.hack/` folder and starts its services
through Docker Compose. One shared local proxy gives every instance its names and
HTTPS, with local DNS helpers for the names and Caddy for the certificates. An
optional daemon, `hackd`, caches project state so status commands answer quickly.
See [backends](#backends) for the native preview on Apple Silicon.

## First run

```bash
hack global install        # once per machine: DNS, TLS, proxy
cd /path/to/project
hack init                  # generates .hack/; review it before starting
hack up --detach
hack open
```

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./docs/assets/readme/first-run.dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="./docs/assets/readme/first-run.light.svg" />
  <img alt="Numbered interactions between you, Hack, the Compose engine and the browser" src="./docs/assets/readme/first-run.light.svg" />
</picture>

After global setup, `hack init` writes config, `hack up --detach` starts services
that the shared proxy routes, `hack open` opens HTTPS, `hack logs` streams output
until Ctrl-C, and `hack down` stops services while keeping data.

If something looks wrong, run `hack doctor` and read what it reports. Then run
`hack doctor --fix` to apply the repairs you accept.
[First project](https://hack.foo/docs/v5/getting-started) walks through each step.

## Core commands

```bash
hack up --detach                     # start the project (hack down stops it)
hack restart                         # restart the project or selected services
hack status                          # what is running across projects
hack logs --pretty                   # tail logs (or: hack logs <service>)
hack open                            # open the project URL
hack exec api -- bun test            # run inside a running service
hack run api -- bun db:migrate       # one-off container command
hack env list                        # env names and layers (no values)
hack host exec --scope api -- bun db:seed   # host command with injected env
hack up --branch review              # parallel branch instance
hack dev                             # run .hack/dev.json beside your installed build
hack session start myapp             # persistent tmux workspace
hack doctor                          # diagnose setup
```

Run a command from the project's folder, or from anywhere with `--project <name>`.
`hack help` lists the commands by group. The [CLI overview](docs/cli.md) explains
which one to use.

## Working with coding agents

A coding agent that can run shell commands can use Hack as it is. Give each
agent a worktree and a distinct branch name. Have it run `hack up --branch <name>`
and use that same name to open, test, read logs and stop its copy.

- Many commands accept `--json`. Newer outputs share one envelope with stable
  error codes; older ones keep their published shapes. `--no-interactive` avoids
  prompts. See [machine-readable output](docs/reference/machine-readable-output.md).
- Hack does not write `AGENTS.md` or `CLAUDE.md` sections, Cursor rules or global
  skill copies on its own. Everything below is optional.
- The `hack` plugin gives Codex, Claude Code and Cursor ten Hack skills through
  the client's own plugin manager. The separate `hack-mcp` plugin is for clients
  without shell access.
- `hack init --compose --with claude|codex` and `hack agent onboard` hand
  Compose-format project setup to an agent.

```bash
codex plugin marketplace add hack-dance/hack && codex plugin add hack@hack-dance
# or, in Claude Code:
claude plugin marketplace add hack-dance/hack --sparse .claude-plugin plugins/hack plugins/hack-mcp
claude plugin install hack@hack-dance
```

When several people or agents share a machine, agree who starts and stops each
instance. See [agent integrations](docs/integrations.md).

## Backends

**Compose works across platforms, and published stable Hack (`v4.3.1`, via
Homebrew or the release installer) uses Docker Compose only.** Existing Compose
users can keep Compose and their existing `.hack/` folders and volumes. Project
config format (native-format `.hack/hack.config.json` with `"schema_version": 1`
written by v5 `hack init`, vs `.hack/docker-compose.yml` written by
`hack init --compose`) and runtime engine (`runtime.engine`: `compose` or
`native`) are separate choices; do not write `runtime.engine` using `v4.3.1`.

**Native is an Apple Silicon macOS preview.** Powered by Hack's bundled
**Hack VMM** (`hack-vmm` with `libkrun`), it runs prepared projects in a Linux
VM without Docker Desktop or OrbStack. It ships today through the separate
`hack-next` v5 candidate channel (`v5.0.0-next.38`), which installs under
`~/.hack-next` without editing `PATH`. On native, it uses its own receipt-owned
homes and leaves stable `hack` and `~/.hack` alone. Invoking
`"$HOME/.hack-next/bin/hack-next"` on Apple Silicon selects **native unless
overridden** (pass `HACK_RUNTIME_BACKEND=compose` to run the candidate on
Compose, which shares `~/.hack` with stable — stop stable `hackd` first; on
Linux, `hack-next` uses Compose only). The future stable v5 default on Apple
Silicon remains conditional on qualification. Native `hack up`
returns once containers start while routes warm (pass `hack up --wait` to wait
for readiness; on Compose `--wait` requires `-d`). Native and Compose keep
separate retained data — `hack down`
keeps volumes on both engines, and neither migrates the other's volumes. See
[Try native on Apple Silicon](https://hack.foo/docs/v5/native/start) and
[native support and limits](docs/native/limits.md). We make no unverified speed
or resource claims for native until reproducible public-build benchmarks exist.

To back up a stopped Compose project's named volumes, use `hack data export`;
restore into a stopped Compose project with `hack data import <backup-dir>`. See
[data backup](docs/reference/data-backup.md).

**Single project file (experimental).** The compiler validates a supported
subset of `.hack/hack.project.json`. You can run supported authored projects
through [Compose](docs/reference/native-compose-commands.md) or a
[prepared native runtime](docs/reference/native-authored-commands.md).

**Another machine or a cloud agent.** The same `.hack/` folder starts the
project on another machine with Docker and Docker Compose. That machine also
needs whatever the project's host hooks and host processes call, such as a cloud
CLI or a language runtime; Docker and Compose do not supply those. It gets the
project's key as the environment variable `HACK_ENV_SECRET_KEY`, from its own
secret settings. Hack adds no isolation there: it runs inside whatever machine
you give it. [Another machine or a cloud agent sandbox](https://hack.foo/docs/v5/guides/cloud-environments)
covers Linux hosts, Dev Containers, and hosted agent sandboxes. v5 publishes a plain
Hack + Docker CLI + Compose v2 image (`ghcr.io/hack-dance/hack:next` /
`hackdance/hack:next`, moving to `:latest` at v5.0.0), a Dev Container Feature
(`ghcr.io/hack-dance/hack/features/hack:1`), and a slim image for settings and
host commands without Docker (`ghcr.io/hack-dance/hack:next-slim` /
`hackdance/hack:next-slim`, `:slim` at v5.0.0; see
[managed environments](docs/guides/codex-managed-environments.md)).

## What Hack is not

- **Not a hosted service.** There are no accounts, teams or dashboards.
- **Not a sandbox.** Hack runs your project; it does not confine what an agent or
  a process may touch. Use your agent's own sandbox for that.
- **Not a deploy tool.** It is for the machine you develop on.

The command-line tool is the supported product. The remote, gateway, node and
dispatch commands and the macOS app in this repository are unsupported, and setup
does not use them. An unsupported desktop app preview lives under `apps/desktop`
and is not part of a release yet.

## Documentation

Start with [Install](https://hack.foo/docs/v5/install) and
[First project](https://hack.foo/docs/v5/getting-started), or the
[documentation index](docs/README.md). The public site is
[hack.foo](https://hack.foo); its source lives in [`site/`](site/README.md).

- [CLI overview](docs/cli.md) and the [generated command reference](docs/reference/cli.md)
- [Env and secrets](docs/env.md) · [Lifecycle](docs/lifecycle.md) · [Sessions](docs/sessions.md)
- [Agent integrations](docs/integrations.md) · [Agent-first setup](docs/guides/agent-first-setup.md)
- [What's new in 5.0](https://hack.foo/docs/v5/release-notes) · [Upgrade from v4](https://hack.foo/docs/v5/upgrade) · [v4 docs](https://hack.foo/docs/v4)

## Contributing

See [AGENTS.md](AGENTS.md) for how to build, test and propose changes.

To run hackd from this checkout, use the pinned Bun and a private Hack home:

```sh
export HACK_HOME="$(mktemp -d)/hack-home"
export HACK_SYSTEMD_DISABLE=1 HACK_LAUNCHD_DISABLE=1
bun index.ts daemon start
bun index.ts daemon status
bun index.ts daemon stop
```

Detached start uses the same Bun runtime and entry script, even when another
`hack` is on `PATH`. A compiled `./dist/hack` starts its own executable. Use the
same CLI and `HACK_HOME` to stop it before rebuilding or removing the checkout.
`bun index.ts daemon start --foreground` keeps it attached for debugging.
The service-disable flags keep this development run separate from login services.

Contributor notes for the native runtime, including how a new version of the
VM software it pins is qualified, are in the
[runtime core README](packages/runtime-core/README.md#how-a-provider-pin-bump-is-qualified).

## License

See [LICENSE](./LICENSE).
