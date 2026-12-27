# Agent integrations

A coding agent with a shell can use Hack as it is. Hack is a local CLI: the agent
runs the same commands you do, with `--json` for structured results and
`--no-interactive` to avoid prompts. The optional `hack` plugin adds skills for
the agent, and nothing below installs Hack or prepares a backend.

An agent can drive the CLI through shell access or an explicitly installed MCP
server, then inspect the result before choosing its next action.

```mermaid
---
title: Agent tool feedback
---
agentflow-beta TB
  request["Project task"]@{ shape: input }
  flow harness["Agent harness"]
    shell["Shell available?"]@{ shape: decision }
    cli["Hack CLI"]@{ shape: tool }
    mcp["Opt-in MCP"]@{ shape: tool }
    check["Inspect result"]@{ shape: task }
    shell -- yes --> cli
    shell -- no --> mcp
    cli --> check
    mcp --> check
  end
  request --> shell
```

Without shell access or an approved MCP server, report the missing capability;
the diagram does not install one or grant authority to run a command.

Developers, agent harnesses and CI can use the local CLI for project work,
diagnostics and commands when their runner has the required runtime and inputs.

```mermaid
---
title: Local CLI clients
---
usecase-beta
  direction LR
  actor developer("Developer")
  actor agent("Agent harness")
  actor ci("CI")
  systemBoundary "Local CLI"
    operate("Run project")
    inspect("Read diagnostics")
    command("Execute commands")
  end
  developer --> operate
  agent --> inspect
  ci --> command
```

These are example goals, not exclusive permissions or a hosted CI integration.

v5 retired automatic instruction injection. Hack no longer writes `AGENTS.md` or
`CLAUDE.md` sections, Cursor rules, session hooks or global skill copies.
`hack agent prime` prints a retirement notice and exits 0. The retired `hack setup`
subcommands `sync`, `cursor`, `claude` and `agents` return `E_USAGE` and exit 1.
Existing customized files are left alone. Ordinary
commands, `hack update` and `hack doctor --fix` never write agent files.

Also gone: Hack Tickets, the built-in GitHub and Linear integrations, hosted
accounts, organizations and teams, and the web dashboard. Use `git`, `gh` and your
tracker's own tools.

## Optional native plugins

The `hack` plugin (`plugins/hack`) is the default way to give a coding agent Hack guidance. It ships ten
skills and nothing else: no hooks, no rules, no MCP server.

| Skill | Purpose |
| --- | --- |
| `hack-cli` | Everyday workflows: services, URLs, logs, exec and workspaces; routes to the focused skills below |
| `hack-branches` | Parallel branch instances and aliases |
| `hack-env` | Env layers and value-safe configuration changes |
| `hack-diagnose` | Read-first diagnosis and the `--json` error-code reference |
| `hack-config` | Project config files in either format: validate, read, set, plan, import and adopt |
| `hack-native` | The native engine preview: select, set up, preflight and recover |
| `hack-feedback` | Privacy-reviewed feedback drafts about Hack |
| `hack-init` | Project onboarding through the CLI's onboarding prompt |
| `hack-install` | Installation, update, the v4 upgrade, and stable or `hack-next` prerelease selection |
| `hack-remote` | Prepare a project on a fresh dev machine, Codex Cloud or a CI container |

### Install

Codex:

```bash
codex plugin marketplace add hack-dance/hack
codex plugin add hack@hack-dance
```

Claude Code:

```bash
claude plugin marketplace add hack-dance/hack --sparse .claude-plugin plugins/hack plugins/hack-mcp
claude plugin install hack@hack-dance
```

Cursor: open Customize, find Hack in the configured marketplace, and choose the
project or user installation scope. For local development, copy `plugins/hack`
into `~/.cursor/plugins/local/`; Cursor rejects symlinks outside its local-plugin
root. See [Cursor's plugin documentation](https://cursor.com/docs/plugins).

After installing, verify in a fresh session that the ten skills are discoverable.
A successful marketplace registration alone does not prove they loaded. Plugin
updates are managed by the client. The skills run whichever `hack` is on the
client's PATH. They do not call `hack-next`.

The [agent client capability matrix](reference/agent-client-capabilities.md) records
which components have been observed loading in each client.

## The separate `hack-mcp` plugin

Clients without shell access can add `hack-mcp` (`plugins/hack-mcp`). It declares one stdio server,
`hack mcp serve`, and no skills:

```bash
codex plugin add hack-mcp@hack-dance
claude plugin install hack-mcp@hack-dance
```

Alternatively, `hack mcp print --claude --scope project` previews a project MCP
entry and `hack mcp install --claude --scope project` writes it (`--codex` and
`--cursor` likewise). Use `hack mcp print --all --scope project` to preview
all three entries. It writes the snippets to stdout and the suggested file
paths to stderr. It creates no files. Claude Code reads project servers from `.mcp.json` and
user-scoped servers from `~/.claude.json`. Keep one Hack MCP registration per
client: either the plugin or one `hack mcp install` entry, never both. The
`hack` plugin ships no `.mcp.json` so that a repository `.mcp.json` remains the
client's own MCP path.

Clients discover MCP servers by convention. Claude Code loads a `.mcp.json` at a
plugin's root even when the plugin manifest omits `mcpServers`, and treats a project's
root `.mcp.json` as a project-scoped server that needs approval.

The [MCP tool contract](reference/mcp-tools.md) lists every tool with its inputs
and results; the [MCP logs contract](reference/mcp-logs.md) explains finite cutoffs
and cursors.

### One integration path per client

Choose one way to deliver each component to each client. Guidance: the `hack`
plugin, or the standalone `hack setup codex` skill when a client cannot use the
plugin. MCP: the `hack-mcp` plugin, or one `hack mcp install` entry. Never both for
the same client.

### Migrate standalone files to the plugin

`hack setup migrate` moves one scope at a time from standalone Hack skill and rule
files to the plugin. The default run is a read-only preview; `--apply` backs up and
removes only Hack-owned files whose plugin replacement is verified, and
`--rollback-manifest <manifest>` restores them. Customized or unrecognized files
are preserved. Check that the plugin loads in a fresh session before applying.

### Upgrading from a plugin that bundled MCP

Earlier `hack` plugin releases also declared `hack mcp serve`. The plugin is now
skills-only, so an existing install loses that server on update. Add `hack-mcp`, or
keep an existing `hack mcp install` entry, if you used it.

## Onboarding a project

`hack agent onboard` prints an onboarding prompt for an existing Compose repository, and
`hack init --compose --with claude|codex` hands a new Compose-format project's setup to the selected agent.
Both describe the work to do; neither installs skills or edits client
configuration. The plugin's `hack-init` skill asks the CLI for the same prompt. See
[Agent-first setup](guides/agent-first-setup.md).

## Remaining explicit opt-ins

`hack setup codex` installs the standalone Codex skill for a client that cannot use
the plugin, and `hack setup mcp` writes MCP configuration for a no-shell client.
`hack setup tmux` installs the recommended tmux binding for `hack session`. These
write only files Hack owns and are never run as a side effect.

## Contributors

Shared guidance lives in `src/agents/instruction-source.ts`. Change it there, then
run `bun run generate:agent-plugins`, which writes both plugin packages and refuses a
`hack` manifest that declares MCP. See [Maintaining agent guidance](agent-guidance.md).
