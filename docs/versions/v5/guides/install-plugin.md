# Install the Hack plugin

Install Hack first (see [Install](../install.md)) so the intended `hack`
executable is on your agent's `PATH`. The v5 `hack` plugin ships eight skills
and no hooks, rules, or MCP server.

> While v5 lives on the `next` branch, pin `next` in the commands below so the
> client does not install the older v4 plugin from `main`. Once v5 is merged to
> `main`, you can omit the `next` ref.

## Claude Code

One command (Claude Code 2.1.275 or later):

```sh
claude plugin install hack --marketplace hack-dance/hack#next
```

## Codex

Add the marketplace and install the plugin:

```sh
codex plugin marketplace add hack-dance/hack --ref next && codex plugin add hack@hack-dance
```

## Cursor

Register the marketplace from the CLI, then enable `hack` from `/plugins` (or
**Customize -> Plugins** in Cursor):

```sh
cursor-agent plugin marketplace add https://github.com/hack-dance/hack --git-ref next
```

To test a local checkout directly in a single Cursor CLI session:

```sh
cursor-agent --plugin-dir ./plugins/hack
```

## T3 Code

T3 Code has no separate plugin installer. It uses the enabled plugins and skills
from your Claude Code (`CLAUDE_CONFIG_DIR`) and Codex (`CODEX_HOME`)
installations above.

## Optional: `hack-mcp` for clients without a shell

Only add `hack-mcp` when the client cannot run shell commands directly. Do not
combine `hack-mcp` with a separate `hack mcp install` entry in the same client.

```sh
# Claude Code
claude plugin install hack-mcp --marketplace hack-dance/hack#next

# Codex (add the marketplace first if not already added above)
codex plugin marketplace add hack-dance/hack --ref next && codex plugin add hack-mcp@hack-dance
```

For skill descriptions and onboarding workflows, see
[Agent integrations](../integrations.md) and
[Explicit agent setup](agent-first-setup.md).
