# Documentation

Hack runs your whole project from one folder committed with the code: the
services, the settings and encrypted secrets, and the helpers around them.
Branches run side by side, each at its own HTTPS address. With a Compose file,
a linked Git worktree on a branch gets its own running copy by default.
The same folder starts the project on another machine with Docker. Nothing is hosted.

That folder is `.hack/`. One command, `hack up`, starts the services, loads the
settings and secrets, gives the project its local HTTPS addresses and starts its
helpers. People and coding agents can each run and test their own running copy,
which these pages call an instance. For a native-format project on the native
backend, use `hack up --branch <name>` to [start a branch instance](guides/parallel-work.md).

## Start here

1. [Install](install.md): install the CLI and set up the machine.
2. [First project](getting-started.md): set up, start, open, read logs and stop.

Coming from v4? Follow [Upgrade from v4](upgrade.md). Using v4? See the
[v4 docs](/docs/v4).

[Troubleshooting](troubleshooting.md) maps common Doctor findings to their fixes.
[What's new in 5.0](release-notes.md) summarizes the release.

Hack runs your services with Docker Compose on macOS and Linux. On Apple
Silicon Macs you can opt in to the [native backend preview](native/start.md),
which runs the same project in a Linux VM without a Docker app.

## Understand the project

- [Global settings](../guides/global-settings.md): machine-wide configuration and proxy bind addresses.
- [Core concepts](../core.md): projects, services, instances and local URLs.
- [Environment and secrets](../env.md): committed configuration with encrypted values.
- [Lifecycle](../lifecycle.md): hooks, tunnels and host helpers that start with the project.
- [Sessions](../sessions.md): persistent terminal workspaces per project.
- [Side-by-side development](../dev.md): `hack dev` runs a repository's declared dev command.

## Do a task

- [Run and inspect a project](guides/run-project.md)
- [Run a branch or worktree beside main](guides/parallel-work.md)
- [Share environment and secrets](guides/share-environment.md)
- [Choose where a command runs](guides/run-commands.md)
- [Manage helpers and tunnels](guides/project-helpers.md)
- [Scripts and JSON output](guides/machine-output.md): what `--json` prints, and where hook output goes.
- [Use a cloud agent or another host](guides/cloud-environments.md)
- [My Mac is slow](guides/slow-mac.md): start from the symptom, then let `hack doctor` name the cause.
- [Start projects at login](../always-on-projects.md)
- [Breaking changes from v4](guides/breaking-changes.md): one list, with the reason for each.
- [Set up a Linux host](../guides/linux-setup.md): local DNS, trust and the daemon.
- [Configure Linux certificate trust](../guides/linux-certificate-trust.md): distribution and browser trust stores.
- [Desktop app (preview)](guides/desktop-app.md): open or install with `hack desktop`, use the macOS menu bar helper (`hack desktop --menubar`), and see what it shows and never does.

## Recipes

[Recipes](recipes/overview.md) has complete Compose projects for
[common app configurations](recipes/config-examples.md),
[environment overlays](recipes/environments.md), dependencies, migrations,
tunnels and cleanup. Their footers identify the example source revision, and
each page distinguishes the compatibility audit from its original execution notes.

## Native engine (preview)

An opt-in preview for Apple Silicon Macs powered by bundled **Hack VMM**
(`hack-vmm` with `libkrun`). Published stable (`v4.3.1`) uses Docker Compose.
The separate `v5.0.0-next.38` `hack-next` command
(`"$HOME/.hack-next/bin/hack-next"`, installed under `~/.hack-next` without
editing `PATH`) selects **native on Apple Silicon macOS unless overridden**
with its receipt-owned homes (pass `HACK_RUNTIME_BACKEND=compose` to run the
candidate on Compose, sharing `~/.hack` with stable — stop stable `hackd`
first; on Linux, `hack-next` uses Compose only). Standard v5 builds with
[automatic selection](install.md#check-the-selected-engine) can default to
native on an eligible Apple Silicon Mac. Projects with Compose data stay on
Compose. We make no speed, memory or
battery claim for native.

- [Try native on Apple Silicon](native/start.md): enable, prepare, start, wait for readiness (`--wait`), recover and return to Compose.
- [Overview](native/overview.md): what Hack VMM is, config format vs engine choice, and why to try it.
- [Native preflight](native/preflight.md): list blockers before starting a Compose project on native.
- [Run an existing Compose project on native](native/existing-compose-project.md): the settings file, opt-ins, HTTPS beside the Compose proxy and the native CA.
- [Prepare the runtime](native/setup.md): explicit setup for bundled Hack VMM and pinned dependencies (real-VM acceptance under verification).
- [Follow native service logs](native/log-follow.md): live observation (real-VM acceptance under verification).
- [What works and known limits](native/limits.md)

## Work with an agent

[Agent handoff](agent-handoff.md) gives an agent this version's documentation
exports and a short brief. [Agent integrations](../integrations.md) covers the
optional `hack` plugin, its skills and the separate MCP server.

## Find details or diagnose a problem

Use the [CLI overview](../cli.md) to choose a command, the
[command reference](../reference/cli.md) for flags, the
[reference index](reference/overview.md) for schemas and agent interfaces, and
[Architecture](../architecture.md) for the runtime model. When something looks
wrong, run `hack doctor` on the machine running Hack and follow its diagnosis.

[Repair the shared proxy network](guides/proxy-network-repair.md) when Doctor
finds a proxy container on the wrong network or address.
