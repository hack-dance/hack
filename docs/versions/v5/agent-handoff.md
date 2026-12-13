# Give an agent the right context

Read this version's [LLM index](/v5/llms.txt) or [full corpus](/v5/llms-full.txt).
Every docs page is also served as plain Markdown by appending `.md` to its URL.
They contain only the selected version's public docs:

```text
https://hack.foo/v5/llms.txt
https://hack.foo/docs/v5/guides/cloud-environments.md
https://hack.foo/v5/llms-full.txt
```

A useful brief for your agent:

```text
Read the Hack v5 documentation index and the repository's existing agent policy.
Confirm the Hack executable, version, backend, host, project and intended instance
before changing anything. Inspect running services before starting another
instance. Keep secret values out of chat and command arguments. Verify the
application's own health, not just the CLI exit status. Do not create or modify
agent policy, hooks, rules or skills as a side effect.
```

Keep published stable (`v4.3.1`, installed as `hack`, Docker Compose only)
distinct from the current v5 candidate (`v5.0.0-next.38`, installed separately
as `hack-next`, which bundles Hack VMM on Apple Silicon macOS). Project file
format (native-format `.hack/hack.config.json` vs `.hack/docker-compose.yml`)
and runtime engine (`compose` vs `native`) are separate choices; `hack down`
keeps data on both engines, and neither engine migrates the other's volumes.

Agents with shell access can use the CLI directly. Start stacks detached with
`hack up -d`, then wait for readiness with an explicit timeout (or use
`hack up -d --wait` only when your tool timeout covers the full start; on Compose,
`--wait` requires `-d`): because a cold
first start (image pulls or builds) can itself exceed a short agent tool
timeout, run `hack up -d` in the background or with a longer tool timeout when
starting cold, then poll `hack ps --json` (native engine: `data.phase` reaches
`ready-observed` once startup completes, with live per-item `state`/`health` in
[Command contracts](reference/command-contracts.md); Compose engine: per-service
status/health in `data.services[]` for native-format projects or `items[]` in
[Machine-readable output](guides/machine-output.md)) and verify the long-running service's
own health endpoint on a bounded deadline. Require running/healthy status for
expected long-running services; dependency installers, migrations and other
expected one-shot services must complete successfully with exit code 0.
`hack agent onboard` prints a project
onboarding prompt for an existing Compose repository;
`hack init --compose --with claude|codex` hands first Compose-format setup to an
agent. Neither writes instruction files into your repository.

[Agent integrations](../integrations.md) describes the optional `hack` plugin,
whose skills give Codex, Claude Code and Cursor Hack guidance, and the separate
`hack-mcp` plugin for clients without shell access. A plugin installed on your
laptop does not install anything in a cloud agent; see
[Use a cloud agent or another host](guides/cloud-environments.md).
