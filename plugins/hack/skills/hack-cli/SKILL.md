---
name: hack-cli
description: >
  Use the hack CLI for local runtime orchestration (services on the Compose or native engine,
  DNS/TLS, routed URLs, persistent project workspaces) and agent setup. Trigger when asked to run,
  start or stop services; tail service logs; open a routed app URL; manage lifecycle or workspace
  workflows; or update agent integrations. Use hack-branches for branch instances, hack-env for
  env values, hack-diagnose for a failing project, hack-config for project config files,
  hack-native for the native engine and hack-feedback to draft a report about Hack itself. Prefer
  CLI over MCP when shell access is available.
---

# hack CLI

Use `hack` as the primary interface for local-first development.

## Product boundary

- Supported CLI surface: project init and config, up/down/restart, run/exec, open, logs, env, host exec/shell, sessions, doctor, update/upgrade, and daemon.
- Hack v4 uses Compose only. Compose needs a Docker-compatible engine. Standard v5 builds with automatic selection default to native for new native-format projects on eligible Apple Silicon Macs. Native runs without Docker. Check `hack config get runtime.engine --json` in the v5 checkout before choosing setup steps.
- Hosted auth/account/org/team flows, the web dashboard, and built-in GitHub/Linear integrations are retired.
- Hack Desktop is an optional, unsupported preview for macOS 15 or newer and Linux, published as release assets; it runs the selected `hack` CLI and is not needed to use Hack. The older macOS app in the Hack repository (`apps/macos`) is a different, unsupported app and is not distributed.
- Experimental and unsupported: remote/gateway/node/dispatch commands. They are hidden from default help (list with `hack help --all`) and warn on use; do not use them unless explicitly requested.

## Operating rules

- Prefer `hack` over raw `docker` / `docker compose` for project workflows.
- Do not start or stop a `hack`-managed project's containers from Docker Desktop or another container UI. Projects on the native engine do not use Docker.
- Treat `.hack/.internal` and `.hack/.branch` as hack-managed artifacts; do not hand-edit generated files there.
- Use `--json` for machine-readable output when available; `hack up/down/restart/doctor --json` emit an `{ok, data | error: {code, message}}` envelope with stable E_* error codes.
- When the exit status matters, do not pipe `hack` output through `| tail` or `| grep`: the pipeline reports the filter's status, and filtered text can hide failures. Check the `hack` exit status or `--json` envelope first, and use finite reads such as `hack logs --no-follow --tail 100`.
- Scripted/agent runs: pass `--no-interactive` (or set `HACK_NO_INTERACTIVE=1`) so commands never block on prompts — they apply documented defaults or fail fast with E_INTERACTIVE_REQUIRED.
- Use MCP only when shell access is unavailable.
- Treat `hack logs`, MCP run/exec results and background-command reads as secret-bearing output: applications can print injected values. Do not paste or persist raw output in prompts, replies, logs or reports without reviewing it; redaction is partial and native background output is not redacted.
- Assess output sensitivity before reading it into agent context. JSON is formatting, not redaction. Background metadata stores caller argv even with metadata-only capture; expanded values in arguments are not redacted. Keep sensitive values out of argv.
- A task request authorizes its stated scope, not unrelated service, global config, or production changes. Preserve native credential/trust approvals and destructive-cleanup gates; do not ask again for the same authorized action.
- Cleanup must prove resource ownership. Successful one-shot containers may exit with code 0; adopted external processes must remain running when Hack stops its own services.
- If runtime state looks wrong, inspect with `hack doctor`; apply `hack doctor --fix` only for repairs covered by the request. Warnings do not authorize broader changes.

## Core objects

- Project: a repo with a `.hack/` folder, in one of two formats. Native format (default for `hack init`): one `.hack/hack.config.json` with a top-level `schema_version` key that also declares the services. Compose format (`hack init --compose`, legacy): `.hack/docker-compose.yml` plus a settings-only `.hack/hack.config.json`. A `hack.config.json` without `schema_version` is the legacy settings file and keeps working.
- Service: one workload of the project (e.g. api, web, worker), declared as a Compose service or in the native-format file.
- Engine: what runs the services, `compose` or `native` (setting `runtime.engine`). The file format and the engine are separate choices.
- Instance: a running project; branch instances are separate copies started with `--branch`.

## Config + schema

- Project config: `.hack/hack.config.json`. With a top-level `schema_version` it is the native-format project file (written by `hack init` by default); without one it is the legacy settings file beside `.hack/docker-compose.yml` (`hack init --compose`). `.hack/hack.project.json` is the earlier name of the native-format file and is still read.
- Global config: `~/.hack/hack.config.json`
- Schema URL of a settings file without `schema_version`: `https://schemas.hack.local/hack.config.schema.json` (older projects keep `https://schemas.hack/...`).
- Check either format without starting anything: `hack config validate` (add `--json`).
- Prefer CLI writes: `hack config get <path>`, `hack config set <path> <value>`, `hack config set --global <path> <value>`

## Hostname routing + Caddy labels

- Primary host comes from `dev_host` (new-project default: `<project>.hack.local`); existing configured hosts and legacy `.hack` fallbacks remain supported.
- Subdomain pattern is `<sub>.<dev_host>` (for example: `api.myapp.hack.local`).
- OAuth aliases (when enabled) retain `<project>.hack.gy` and `<sub>.<project>.hack.gy` for the managed `.hack.local` and legacy `.hack` hostnames (default alias tld: `gy`).
- Browser launches automatically prefer a routed OAuth alias when enabled; custom development hosts outside `.hack.local` and legacy `.hack` stay on the primary host. Set `open.prefer` or pass `hack open --prefer <auto|alias|dev>` to override.
- Not every compose service is routable: only services with Caddy labels and on `hack-dev` are exposed.
- Required labels for HTTP services: `caddy`, `caddy.reverse_proxy`, `caddy.tls=internal`.
- Quick checks: `hack open`, `hack open <sub>`, `hack open --json`.

## TLS + valid-hostname constraints

- `hack` uses Caddy internal PKI for HTTPS on routed hosts; trust CA with `hack global trust`.
- Containers get a combined public+local trust bundle (SSL_CERT_FILE etc.) once `hack global trust` has run; public TLS (package registries, external APIs) keeps working alongside local routed-host trust.
- If the combined bundle is missing, only Node gets local routed-host trust (NODE_EXTRA_CA_CERTS); OpenSSL-based tools keep public roots — run `hack global trust` to enable both.
- `.hack.local` is the new-project local development suffix; neither it nor legacy `.hack` is a public suffix.
- Use OAuth alias hosts (for example `*.hack.gy`) when providers require public-suffix-style callback domains.
- Alias hosts are still local-dev routes unless you add an external tunnel/remote ingress path.

## Project files (managed vs generated)

- Source-of-truth files: `.hack/hack.config.json`, `.hack/docker-compose.yml` in a Compose-format project (a native-format project has none), `.hack/hack.env.default.yaml`, and optional `.hack/hack.env.<overlay>.yaml`.
- Worktree-local env override files: `.hack/hack.env.local.yaml` and `.hack/hack.env.<overlay>.local.yaml`.
- Local-only files: `.hack.secret.key`, optional `.hack/.env` compatibility output, `.hack/.env.state.json`, and `.hack/.internal/` (runtime/local machine state; keep gitignored).
- Generated (do not hand-edit or read; use `hack env explain` for env diagnostics): `.hack/.internal/compose.override.yml`, `.hack/.internal/compose.env.override.yml`, `.hack/.internal/compose.runtime.override.yml`, `.hack/.branch/compose.<branch>.override.yml`, `.hack/.branch/compose.<branch>.runtime.override.yml`.
- Use `hack use` to inspect Compose remote selections and save a stopped checkout preference. For projects with remotes, start the whole project with `hack up`.
- Managed via CLI: `.hack/.internal/extra-hosts.json` (use `hack internal extra-hosts ...` commands).
- Lifecycle runtime files: `.hack/.internal/lifecycle/state.json`, `.hack/.internal/lifecycle/*.log`.
- Ignore rules: hack owns a committed `.hack/.gitignore` (created by init; for an existing project without it, `hack doctor` warns and `hack doctor --fix` creates or repairs it; runtime commands never write it and keep `git status` clean via the repo-local `info/exclude`) covering machine-local generated files (`.internal/`, `.branch/`, `.env`, `.env.state.json`, `hack.env*.local.yaml`) plus the retired `tickets/` cache path for upgrade safety; keep it committed, and if generated files leaked into git, `hack doctor --fix` untracks them (files stay on disk).

## Linked git worktrees

- Secret key inherits from the primary checkout automatically through the shared git common dir; set `HACK_ENV_SECRET_KEY` for CI or detached environments.
- With a Compose file, `hack up` in a linked worktree uses the checked-out branch by default. A detached linked worktree needs `--branch <name>`. Set `worktree.auto_branch=false` to use the base instance by default.
- For a native-format project on the native engine, use `hack up --branch <name>` even in a linked worktree. Without `--branch`, Hack selects the base instance and refuses a route that resolves to the worktree branch.
- Before `hack up` or `hack restart` auto-targets a new branch instance, Hack warns when the same worktree already owns a non-terminal instance; pass `--branch <name>` to make the target explicit.
- Implicit `hack down` retargets a uniquely owned same-checkout runtime after a Git branch rename, including Created and stopped containers; when multiple runtimes belong to the checkout, pass `--branch <name>` explicitly.
- `hack doctor` flags divergent secret keys and dev_host collisions across checkouts.

## Advanced networking (extra_hosts + local proxies/tunnels)

- Static host mappings: set `internal.extra_hosts` in `.hack/hack.config.json`.
- Dynamic host mappings: `hack internal extra-hosts set <hostname> <target>` / `unset` / `list`.
- For host-local proxies/tunnels, prefer `host-gateway` as target when possible.
- After mapping changes or proxy IP churn: `hack restart` and then `hack doctor`.

## Standard workflow

- If `.hack/` is missing: `hack init` (writes the native-format `.hack/hack.config.json`; pass `--compose` for the legacy Compose layout)
- Start services: `hack up -d` (or `hack up --detach`), then wait for readiness with an explicit timeout. A cold first start (image pulls or builds) can itself exceed a short agent tool timeout, so run `hack up -d` in the background or with a longer tool timeout when starting cold, then poll readiness on a bounded deadline: check `hack ps --json` (native engine: `data.phase` reaches `ready-observed` on startup — `data.readiness` is also `ready` on Compose-format projects — and per-item `state`/`health` reflects live health; Compose engine: for expected long-running services, `data.services[]` has `status: "running"` and `health: "healthy"` when defined for native-format projects, or top-level `items[]` has `State: "running"` and `Health: "healthy"` when defined for Compose-format projects; expected one-shot services, such as dependency installers or migrations, must complete successfully with exit code 0 instead of remaining running) plus the long-running service's own health endpoint.
- On the native engine, `hack up` returns once every container has started, while health checks and routes are still warming; use `hack up --wait` only when your tool timeout covers the full start (otherwise start with `hack up -d` and use the bounded readiness poll above before calling a project URL). On Compose, `--wait` is passed to `docker compose up --wait` and needs detached mode (`--detach`, or `--json`, which implies it). `hack exec` and `hack run` wait for ready on their own.
- Check status: `hack ps` or `hack status`. `hack ps --wide` adds container, exit code and port details; `hack ps --copies` lists every checkout and branch instance of the project.
- Open app URL: `hack open --json`
- Restart: `hack restart`
- Stop services: `hack down`

## Running things (decision guide)

- One-off command in a fresh service container (deps started as needed): `hack run <service> -- <cmd...>`; the `--` keeps child flags from being parsed as Hack options.
- Command inside an already-running service container: `hack exec <service> -- <cmd...>`.
- Host script that needs managed env: `hack host exec --env <overlay> --scope <service> -- <cmd...>`. Inspect variable names and non-secret config; never expose secret values in prompts, command arguments, logs, or source control.
- Interactive host shell with injected env: `hack host shell --env <overlay> --scope <service>`.
- Long command without holding the shell, in a Compose-format project that was not adopted: `hack run --detach <service> -- <cmd...>` or `hack exec --detach <service> -- <cmd...>` prints a command id at once. Native-format and adopted projects refuse `--detach`; run those commands in the foreground. Read it with `hack commands read <id> --follow`, check its state with `hack commands show <id>`, and stop it with `hack commands cancel <id>`. `--capture metadata` stores events and the outcome without output.
- Look inside a running Compose service: `hack files ls <service> <container-path>` and `hack files cat <service> <container-path>`.
- Browser/host URL: use `hack open <service> --json` (OAuth aliases are preferred when enabled). Container-to-container traffic should use Compose DNS.

## Logs

- Before reading logs, assess whether application output may contain sensitive values. Logs are not redacted; JSON is formatting, not redaction. Do not automatically ingest sensitive output into agent context.
- Fast tail: `hack logs <service>` reads the running engine's own logs. `--pretty`, `--compose` and the Loki flags are Compose-only; the native engine refuses them. Loki history is opt-in.
- Per-service tail: `hack logs <service>`
- Machine snapshot: `hack logs --json --no-follow`
- Loki history/query: `hack logs --loki --since 2h --pretty` or `hack logs --loki --query '{project="<name>"}'`
- Force compose backend: `hack logs --compose`
- Global infra logs: `hack global logs caddy --no-follow --tail 200`

## Lifecycle + startup

- Put host setup in `.hack/hack.config.json` under `startup`/`lifecycle` (not ad-hoc terminal tabs).
- Use `lifecycle.up.before` for pre-start hooks and `lifecycle.processes` for long-running host tasks.
- Lifecycle hooks and processes receive the selected overlay's `global` values plus `host` overrides; service-scoped values remain container-specific unless a host command explicitly selects that scope.
- For fixed-port host helpers such as SSM tunnels or local proxies, set `singleton.ports` and usually `onConflict: "adopt"` so Hack reuses an existing listener instead of starting duplicate tunnel stacks.
- Adopt only checks that every configured singleton port is already occupied; that is not a health, identity, or readiness check, and an unrelated service on the same port is adopted too. Pair adopt with a `lifecycle.up.before` identity check when the wrong listener would matter.
- `singleton` is a listener guard, not process ownership transfer; adopted external processes are left running on `hack down`.
- Inspect lifecycle status via `hack projects --details` and stream via `hack logs <service-or-process>`.
- Lifecycle session recovery is ownership-proven: Hack adopts healthy token-, definition-, and environment-matched sessions, replaces owned stale sessions, and refuses to kill same-name sessions without deterministic ownership proof.
- `hack doctor --fix` reaps an orphan lifecycle session only when mux ownership is proven and its Compose instance is absent; unverified same-name sessions are never modified.
- After `hack up` or `hack restart`, running services and successful one-shot services (`exited` with code 0) count as successful. Hack recognizes dependency installers, `hack.service.one-shot=true`, and services referenced by Compose `condition: service_completed_successfully`; other states return `E_STARTUP_INCOMPLETE`, and `hack doctor` warns about containers stuck in `Created`.
- Detached startup is bounded; a hung Compose operation returns `E_STARTUP_TIMEOUT`, terminates its process group, and `hack doctor --fix` can start exact containers left in `Created`.
- Target only affected services with `hack up <service...> --detach`, `hack restart <service...>`, or `hack env apply --service <service>`; scoped operations skip project lifecycle hooks and implicit dependency startup.
- Use `hack env explain <KEY> --env <overlay> --service <service> --target <host|compose>` for redacted source, precedence, availability, and delivery diagnostics.
- Dependency installer services are detected generically by command or `hack.dependencies.bootstrap=true`; registry env references are preflighted before container mutation. Optional `hack.dependencies.cache-volume`, `hack.dependencies.lockfiles`, and `hack.dependencies.runtime-files` labels enable lockfile/runtime-keyed volumes shared across compatible worktrees.
- `hack up --always` marks the project for machine-local autostart and starts it; review with `hack autostart list` and undo with `hack autostart remove`.
- Native engine only: `hack down --recover` reconciles an interrupted stop and keeps data. `hack down --remove-data` deletes a Compose-format project's owned data volumes after a confirmed stop; it asks first, needs `--yes` in scripted runs, is refused for a native-format project, and is for explicit requests only.
- Compose only: `hack data export` backs up a stopped project's named volumes to verified tar files and `hack data import <backupDir>` restores them; import never overwrites a volume that holds data.
- `hack down --prune-caches` can remove only confirmed Compose-owned named volumes mounted exclusively at `.next` destinations or explicitly labeled `hack.cache.disposable=true`; it is confirmation-gated, requires `--yes` for JSON/scripted runs, and never performs broad volume pruning.

## Workspaces (mux-managed, tmux-first by default)

- Picker: `hack session` for persistent project workspaces.
- Reuse/create: `hack session start <project>`
- Env-scoped workspace: `hack session start <project> --env qa --service api --detach`
- Force isolated agent workspace: `hack session start <project> --new --name agent-1` (`<project>--agent-1`).
- Execute in workspace: `hack session exec <workspace> "<command>"`
- Execute in workspace with injected env: `hack session exec <workspace> --env qa --service api "bun db:migrate"`
- Stop workspace: `hack session stop <workspace>`

## Env composition

- Layer order: `.hack/hack.env.default.yaml`, the selected `.hack/hack.env.<overlay>.yaml`, then worktree-local `.hack/hack.env.local.yaml` and `.hack/hack.env.<overlay>.local.yaml`; service values override `global`, and host commands apply `host` values last.
- `hack.env*.local.yaml` files are local-only, can contain plaintext and must not be committed. Check existing file permissions and Git tracking; ignore rules do not untrack a file already in Git.
- `hack env list` hides every value by default, including plaintext values migrated from a v4 `.hack/.env`; JSON contains metadata without values too. Prefer this inventory or `hack env explain` when checking configuration without exposing values.
- Omit `--env` to use the configured default overlay; `--env base` (or `default`/`none`) selects base layers only, the same on every command. An overlay name grants no production authority and no network or instance isolation.
- Use `hack env explain <KEY> --env <overlay> --service <service>` for provenance without the value; `hack env get <KEY>` and `hack secrets get <name>` print plaintext. Use them only when the value itself is explicitly needed, and treat their output as secret.
- Generated env and override files (such as `.hack/.env` and `.hack/.internal/compose.env.override.yml`) may hold decrypted or runtime values — do not read them; use `hack env explain` instead.
- Store a secret by piping it: `<secret-source> | hack env add <KEY> --service <service> --secret --value-stdin` (or the hidden prompt in a terminal); never pass secret values as command arguments, where shell history and process listings expose them.
- Running containers keep the env they were created with; after an env change, refresh with `hack env apply --service <service>` or `hack restart`.
- Accepted flags, injection timing and refresh path per command: the command and delivery matrix in Hack's env guide, `https://hack.foo/docs/v5/env`.

## Branch instances (parallel envs)

- Use a branch instance when you need two versions running at once (PR review, experiments, migrations) or want to keep a stable environment while testing another branch.
- Target one with `--branch <name>` (for example: `hack up --branch <name> --detach`). It works on up, down, restart, ps, open, logs, run, exec, doctor, `config show`, `data`, `files` and `commands`.
- Use the same `--branch <name>` for later commands. See Linked git worktrees for when Hack can infer the branch.
- Containers in Compose-format and native-format projects, on both engines, receive `HACK_RUNTIME_METADATA` plus `HACK_DEV_URL`, `HACK_ALIAS_URL`, and current-service URL fields derived from effective routes; explicit project env and authored env values win. Use Compose DNS for internal traffic and this metadata for browser-facing links, OAuth callbacks, and webhooks.

## Project targeting

- From repo root, commands use that project automatically.
- Else use `--project <name>` (registry) or `--path <repo-root>`.
- List projects: `hack projects --json`

## Global infra

- Bootstrap once: `hack global install`
- Start/stop/status: `hack global up`, `hack global down`, `hack global status`
- The global logging stack (Loki/Grafana) is opt-in; use `hack global up --logging` before Loki/Grafana queries if it is off.

## Daemon (optional)

- Start for faster JSON status/ps: `hack daemon start`
- Check status: `hack daemon status`

## Hack documentation

- Pages: `https://hack.foo/docs/v5/<page>` (for example `/docs/v5/install`, `/docs/v5/env`, `/docs/v5/reference/cli`). Append `.md` to any page URL for raw Markdown (for example `https://hack.foo/docs/v5/install.md`).
- As plain text: `https://hack.foo/v5/llms.txt` lists every v5 page with `.md` links and `https://hack.foo/v5/llms-full.txt` holds them all in one file.
- `hack <command> --help` is the authority for the installed version's flags.

## Agent integration maintenance

- Hack v5 does not inject project instructions, install session hooks, audit integration freshness or automatically update skills. Existing customized and legacy files are preserved; review and remove obsolete entries manually only with authorization.

## Explicit agent tools

- Agent tools are explicit opt-ins: install the native hack plugin through the selected client, then invoke its skills. The plugin ships skills only, with no automatic hooks, rules or MCP server.
- For an explicitly selected standalone Codex skill, use hack setup codex with the intended scope. MCP is separate: select hack-mcp or hack mcp install with an explicit client and scope; preserve verified executable and candidate bundle selection. MCP installation never injects AGENTS.md or CLAUDE.md.
- Agent-assisted onboarding (Compose format): `hack init --compose --with claude|codex` (new repos) or `hack agent onboard` (existing Compose projects) print/hand off the full setup prompt; the `/hack-init` skill and the `hack-init` MCP prompt return the same content. No-shell clients pass `repoRoot` (the repository root path) to the `hack-init` MCP prompt to include Hack's repo inventory.
- Init prompt: `hack agent init` (use --client cursor|claude|codex to open)
- Init patterns: `hack agent patterns`

## References

- [Pattern catalogue](references/patterns.md): reusable project patterns with what Hack supports today, the missing contract and its owner.
