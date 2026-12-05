# Hack documentation

Hack runs your whole project from one folder committed with the code: the
services, the settings and encrypted secrets, and the helpers around them.
Branches run side by side, each at its own HTTPS address, and a git worktree on
a branch gets its own running copy by default. The same folder starts the
project on another machine with Docker. Nothing is hosted.

That folder is `.hack/`. One command, `hack up`, starts the project's services,
loads its settings and secrets, and gives it a local web address with working
HTTPS. Teammates, coding agents and other worktrees all run it the same way, and
each gets its own running copy, which these pages call an instance. The public
site is [hack.foo](https://hack.foo).

## Run your first project

1. [Install](versions/v5/install.md) Hack and set up the machine once.
2. [First project](versions/v5/getting-started.md): add Hack to a repository and
   start it with `hack up --detach`.

Hack runs services with Docker Compose. You do not need an account. Already have
a project? Follow [Project setup](guides/init-project.md), or use
[Agent setup](guides/agent-first-setup.md) to let an agent configure it.

Coming from v4? Follow [Upgrade from v4](versions/v5/upgrade.md). Using v4? See
the [v4 docs](versions/v4/index.md).

## Work on a project

- [Core concepts](core.md) — projects, services, instances and local URLs.
- [Environment and secrets](env.md) — committed configuration with encrypted values.
- [Lifecycle](lifecycle.md) — hooks, tunnels and host helpers that start with the project.
- [Sessions](sessions.md) — persistent terminal workspaces per project.
- [Worktrees and watchers](guides/development-runtime-safety.md) — run branches side by side.
- [Side-by-side development](dev.md) — `hack dev` runs a repository's declared dev command.
- [Another machine or a cloud agent](versions/v5/guides/cloud-environments.md) — start the project on another machine with Docker; the page says where that has been run.
- [Managed environments](guides/codex-managed-environments.md) — settings and host commands on another machine, without containers.
- [Agent integrations](integrations.md) — the optional `hack` plugin and the separate MCP server.
- [Recipes](recipes/README.md) — step-by-step setups for other tools and everyday workflows, and [copy-paste config examples](recipes/config-examples.md).

## Find a command or fix setup

- [CLI overview](cli.md) explains which command to use; the [command reference](reference/cli.md) lists every flag.
- [Global settings](guides/global-settings.md) covers machine-wide configuration.
- [macOS connectivity](guides/macos-browser-network.md) and [certificate trust](guides/macos-certificate-trust.md) explain local URL problems.
- [Linux certificate trust](guides/linux-certificate-trust.md) covers the distribution trust store and browsers on Linux.
- [Linux host setup](guides/linux-setup.md) covers DNS, trust and the daemon on Linux.
- [Architecture](architecture.md) explains how the pieces fit together.

If something is wrong, run `hack doctor` and follow the diagnosis. Review what a
repair touches before `hack doctor --fix`.

## Native backend

On Apple Silicon Macs, the bundled native backend is the default engine when no
explicit override is configured: Hack starts its own Linux virtual machine
instead of using a Docker app (falling back to Compose before startup for
unsupported projects when Docker is reachable). Docker Compose stays the
default on Linux and Intel macOS, and remains selectable anywhere via
`runtime.engine`.

- [Try native on Apple Silicon](versions/v5/native/start.md) — prepare, start and switch engines.
- [Overview](native/README.md) — what it is, what it is not, and how it runs.
- [What works and known limits](native/limits.md)
- [Reference](native/reference.md) — the detailed pages, by topic.
- [Preview channel](guides/candidate-install.md) — install, upgrade and remove `hack-next`.

## About 5.0

- [What's new in 5.0](versions/v5/release-notes.md) — the release notes.
- [Breaking changes from v4](versions/v5/guides/breaking-changes.md) — one table, with what to do.
- [Release process](guides/prereleases.md) — how preview releases are published.

## Contribute

Read [AGENTS.md](../AGENTS.md) for contributor workflows and
[Agent guidance](agent-guidance.md) for how generated client guidance is maintained.
The [reference index](reference.md) links to deeper contracts. Public docs describe
supported behavior; internal plans and evidence stay out of the public site.
