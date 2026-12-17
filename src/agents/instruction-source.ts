/**
 * Single source of truth for hack CLI agent instructions.
 *
 * Every generated agent-facing instruction surface (AGENTS.md/CLAUDE.md
 * snippet, Codex skill, Cursor rules, session primer) renders from the
 * sections defined here. Surface-specific framing (frontmatter, markers,
 * top-level headings) stays in each renderer; the canonical section titles
 * and bullets live here so content can never drift between surfaces.
 */

import pkg from "../../package.json";

export type InstructionSurface = "docs" | "skill" | "rules" | "primer";

export type InstructionHeadingStyle = "markdown" | "plain";

export type InstructionSection = {
  readonly id: string;
  readonly title: string;
  readonly bullets: readonly string[];
  readonly surfaces: readonly InstructionSurface[];
};

const ALL_SURFACES = ["docs", "skill", "rules", "primer"] as const;
export const HACK_AGENT_INTEGRATION_CLI_VERSION = (
  pkg as { readonly version: string }
).version;

/**
 * Canonical instruction sections in render order.
 *
 * The `surfaces` tags select which rendered outputs include a section:
 * - `docs`: AGENTS.md / CLAUDE.md marker-wrapped snippet (full content).
 * - `skill`: Codex SKILL.md (full content).
 * - `rules`: Cursor `.mdc` rules (lean operational subset).
 * - `primer`: `hack agent prime` session primer (concise subset).
 *
 * A section with no surface tags renders only where a focused plugin skill
 * names its id (see `src/agents/focused-skills.ts`); the broad surfaces never
 * include it, but it still counts toward the content revision.
 */
export const INSTRUCTION_SECTIONS: readonly InstructionSection[] = [
  {
    id: "product-boundary",
    title: "Product boundary",
    surfaces: ALL_SURFACES,
    bullets: [
      "Supported CLI surface: project init and config, up/down/restart, run/exec, open, logs, env, host exec/shell, sessions, doctor, update/upgrade, and daemon.",
      "Hack v4 uses Compose only. Compose needs a Docker-compatible engine. Standard v5 builds with automatic selection default to native for new native-format projects on eligible Apple Silicon Macs. Native runs without Docker. Check `hack config get runtime.engine --json` in the v5 checkout before choosing setup steps.",
      "Hosted auth/account/org/team flows, the web dashboard, and built-in GitHub/Linear integrations are retired.",
      "Hack Desktop is an optional, unsupported preview for macOS 15 or newer and Linux, published as release assets; it runs the selected `hack` CLI and is not needed to use Hack. The older macOS app in the Hack repository (`apps/macos`) is a different, unsupported app and is not distributed.",
      "Experimental and unsupported: remote/gateway/node/dispatch commands. They are hidden from default help (list with `hack help --all`) and warn on use; do not use them unless explicitly requested.",
    ],
  },
  {
    id: "operating-rules",
    title: "Operating rules",
    surfaces: ALL_SURFACES,
    bullets: [
      "Prefer `hack` over raw `docker` / `docker compose` for project workflows.",
      "Do not start or stop a `hack`-managed project's containers from Docker Desktop or another container UI. Projects on the native engine do not use Docker.",
      "Treat `.hack/.internal` and `.hack/.branch` as hack-managed artifacts; do not hand-edit generated files there.",
      "Use `--json` for machine-readable output when available; `hack up/down/restart/doctor --json` emit an `{ok, data | error: {code, message}}` envelope with stable E_* error codes.",
      "When the exit status matters, do not pipe `hack` output through `| tail` or `| grep`: the pipeline reports the filter's status, and filtered text can hide failures. Check the `hack` exit status or `--json` envelope first, and use finite reads such as `hack logs --no-follow --tail 100`.",
      "Scripted/agent runs: pass `--no-interactive` (or set `HACK_NO_INTERACTIVE=1`) so commands never block on prompts — they apply documented defaults or fail fast with E_INTERACTIVE_REQUIRED.",
      "Use MCP only when shell access is unavailable.",
      "Treat `hack logs`, MCP run/exec results and background-command reads as secret-bearing output: applications can print injected values. Do not paste or persist raw output in prompts, replies, logs or reports without reviewing it; redaction is partial and native background output is not redacted.",
      "Assess output sensitivity before reading it into agent context. JSON is formatting, not redaction. Background metadata stores caller argv even with metadata-only capture; expanded values in arguments are not redacted. Keep sensitive values out of argv.",
      "A task request authorizes its stated scope, not unrelated service, global config, or production changes. Preserve native credential/trust approvals and destructive-cleanup gates; do not ask again for the same authorized action.",
      "Cleanup must prove resource ownership. Successful one-shot containers may exit with code 0; adopted external processes must remain running when Hack stops its own services.",
      "If runtime state looks wrong, inspect with `hack doctor`; apply `hack doctor --fix` only for repairs covered by the request. Warnings do not authorize broader changes.",
    ],
  },
  {
    id: "core-objects",
    title: "Core objects",
    surfaces: ["docs", "skill"],
    bullets: [
      "Project: a repo with a `.hack/` folder, in one of two formats. Native format (default for `hack init`): one `.hack/hack.config.json` with a top-level `schema_version` key that also declares the services. Compose format (`hack init --compose`, legacy): `.hack/docker-compose.yml` plus a settings-only `.hack/hack.config.json`. A `hack.config.json` without `schema_version` is the legacy settings file and keeps working.",
      "Service: one workload of the project (e.g. api, web, worker), declared as a Compose service or in the native-format file.",
      "Engine: what runs the services, `compose` or `native` (setting `runtime.engine`). The file format and the engine are separate choices.",
      "Instance: a running project; branch instances are separate copies started with `--branch`.",
    ],
  },
  {
    id: "config",
    title: "Config + schema",
    surfaces: ["docs", "skill", "primer"],
    bullets: [
      "Project config: `.hack/hack.config.json`. With a top-level `schema_version` it is the native-format project file (written by `hack init` by default); without one it is the legacy settings file beside `.hack/docker-compose.yml` (`hack init --compose`). `.hack/hack.project.json` is the earlier name of the native-format file and is still read.",
      "Global config: `~/.hack/hack.config.json`",
      "Schema URL of a settings file without `schema_version`: `https://schemas.hack.local/hack.config.schema.json` (older projects keep `https://schemas.hack/...`).",
      "Check either format without starting anything: `hack config validate` (add `--json`).",
      "Prefer CLI writes: `hack config get <path>`, `hack config set <path> <value>`, `hack config set --global <path> <value>`",
    ],
  },
  {
    id: "config-formats",
    title: "Project file formats",
    surfaces: [],
    bullets: [
      "A project is in one of two formats. Native format (default for `hack init`): one `.hack/hack.config.json` declares services, routes and settings. Compose format (`hack init --compose`, legacy): `.hack/docker-compose.yml` declares the services and `.hack/hack.config.json` holds settings only.",
      "Tell them apart by the top-level `schema_version` key in `.hack/hack.config.json`: present means native format; absent means the legacy settings file, which keeps working. `.hack/hack.project.json` is the earlier name of the native-format file and is still read.",
      "The format is not the engine. Either engine (`runtime.engine`: `compose` or `native`) can be selected for either format, but not every project starts on both; `hack config validate` checks either format, and `hack doctor --native-preflight` says what stops a Compose-format project from starting on the native engine.",
      "A native-format file stands alone. Hack refuses project commands with `E_NATIVE_PROJECT_CONFLICT` when it sits beside an authored `docker-compose.yml`, a second native file, or a legacy config.",
      "Check which format a project uses before editing it. Do not convert a project between formats, or hand-write a `schema_version`, unless the request asks for it.",
    ],
  },
  {
    id: "config-commands",
    title: "Config commands",
    surfaces: [],
    bullets: [
      "`hack config validate` checks the project's configuration in either format without decrypting env secrets, writing state or starting anything; add `--json` for a machine-readable result, whose `kind` is `compose` for a Compose-format project. Run it after every config edit.",
      "`hack config validate --file <path>` validates one native-format document alone, without discovery or local overrides. `hack config validate --stdin --json` checks a Compose config patch read from stdin.",
      "`hack config get <key>` and `hack config set <key> <value>` read and write single settings of a Compose-format project; add `--global` for `~/.hack/hack.config.json`. In a native-format project they work for `runtime.engine` only: edit other fields in the file and run `hack config validate`. `hack config get runtime.engine --json` reports the configured and active engine.",
      "`hack config show --json` reports a Compose-format project's config, layers, routes and env provenance; `--branch <name>` and `--env <overlay>` select the instance and overlay.",
      "`hack config plan --json` reports, for a native-format project, which managed env names each service or job still lacks (`missing_env_references`, names only). It exits nonzero when a required reference is unresolved, never decrypts values, and does not establish that the project can start. A Compose-format project is refused with `E_NATIVE_PROJECT_UNSUPPORTED`.",
      "`hack config import --dry-run --json` previews converting a Compose-format project (`hack.config.json` plus `docker-compose.yml`) to the native format, with field mappings and refusals. It requires `--dry-run` and writes nothing.",
      "`hack config adopt --dry-run --json` previews switching a stopped, verified Compose instance to the native format with its existing data volumes. Without `--dry-run` it changes the project's files, so run it only on an explicit request; `--rollback` restores the held originals and `--recover` repairs an interrupted adoption. It needs the Compose engine.",
      "`hack config apply --json` applies a Compose config patch from stdin (it requires `--json`); check the same patch first with `hack config validate --stdin --json`.",
    ],
  },
  {
    id: "native-engine",
    title: "Native engine (preview)",
    surfaces: [],
    bullets: [
      "The native engine is a preview on Apple Silicon macOS powered by Hack's bundled Hack VMM (`hack-vmm` with `libkrun`). It runs services in a Linux VM without Docker. Hack v4 stable releases run Compose only. Native is unavailable on Linux and Intel macOS.",
      "Standard v5 builds with automatic selection default to native for new native-format projects on Apple Silicon when the matching bundle is installed and macOS supports virtualization. Verified Compose data keeps the instance on Compose. If Hack cannot verify ownership or finds both engines' data, check the checkout, branch and Docker context before retrying. Hack never retries a failed start on the other engine.",
      'Run the separate `hack-next` candidate (`5.0.0-next.N`) via `"$HOME/.hack-next/bin/hack-next"` because installation does not edit `PATH`. Linux candidates use Compose only. Stop stable `hackd` before testing a project that might use Compose. Compose shares `~/.hack` with stable by default. Native uses the private homes recorded by the manager.',
      "On Apple Silicon, older candidate launchers set `HACK_RUNTIME_BACKEND` and default to native. When both manager and bundle support project selection, the environment overrides `runtime.engine` in the project, which overrides the global setting. Without a setting, a new native-format project uses native. A saved Compose launch, matching container (even stopped) or retained project volume keeps the instance on Compose. If Hack cannot verify ownership, check the Docker context, checkout and branch before retrying.",
      "Check the configured and active engine in the checkout with `hack-next config get runtime.engine --json`. For one command, set `HACK_RUNTIME_BACKEND=compose` or `HACK_RUNTIME_BACKEND=native`. On v5 builds that use `runtime.engine`, run `hack config get runtime.engine --json` to check it and `hack config set runtime.engine native` or `hack config set runtime.engine compose` to choose it. Add `--global` for the machine default. Do not write `runtime.engine` with Hack v4 stable.",
      "Stop a running project on its current engine before changing the setting. Native and Compose keep separate volumes and images; switching moves no data.",
      "`hack native setup` prepares the pinned runtime once per machine home and starts no VM. It shows the downloads and asks for consent; a non-interactive run needs `--accept-downloads`, which is the user's consent to give.",
      "Before the first start of a Compose-format project, run `hack doctor --native-preflight --path <project-root> --json`. It is read-only and lists every blocker with a fix. Continue only when it reports `ready: true` and `runtime_review.status` is `completed`; exit 0 alone is not enough. Preflight refuses a native-format project; check that one with `hack config validate`.",
      "Then use the ordinary commands: `hack up -d` (plus a bounded readiness poll until `hack ps --json` reports `data.phase` as `ready-observed`, or `hack up --wait` when your tool timeout covers the full start), `hack ps`, `hack logs`, `hack open`, `hack down`.",
      "A native-format project on the native engine takes `--json` on `hack up` and `hack restart` (both then run detached), `hack down`, `hack down --recover`, `hack ps`, `hack open` and `hack logs <service>`; `hack exec` and `hack run` do not take it. `hack down --json` prints the same envelope as on Compose plus `data.outcome` (`stopped`, `recovered`, `start_retired`, `lease_released` or `nothing_retained`) and exits 0 for a project that was never started or is already stopped. A refused form names the flag or form that is not supported.",
      "After an interrupted or failed start, `hack native recover` proves what was left behind and records the stopped state; after an interrupted stop, `hack down --recover`. Both keep data and never adopt or delete what they cannot prove.",
      "To run a second Compose-format project folder on the same native pool, run `hack native prepare-share` from that folder once, before starting the projects together. It adds the folder's source share for the pool's next boot and stops a running pool only when it is idle, so stop the projects that use the pool first.",
      "`hack native disk-usage --json` and `hack doctor --disk` report host disk use for the native home without starting it.",
      "On the native engine, `hack down --remove-data` deletes a Compose-format project's owned data volumes after confirmation; a native-format project does not accept the flag. Use it only on an explicit request.",
      "The preview does not support every Compose feature. If preflight names unsupported behavior, keep the project on Compose; do not remove a check or delete state to force a start.",
    ],
  },
  {
    id: "routing",
    title: "Hostname routing + Caddy labels",
    surfaces: ["docs", "skill", "primer"],
    bullets: [
      "Primary host comes from `dev_host` (new-project default: `<project>.hack.local`); existing configured hosts and legacy `.hack` fallbacks remain supported.",
      "Subdomain pattern is `<sub>.<dev_host>` (for example: `api.myapp.hack.local`).",
      "OAuth aliases (when enabled) retain `<project>.hack.gy` and `<sub>.<project>.hack.gy` for the managed `.hack.local` and legacy `.hack` hostnames (default alias tld: `gy`).",
      "Browser launches automatically prefer a routed OAuth alias when enabled; custom development hosts outside `.hack.local` and legacy `.hack` stay on the primary host. Set `open.prefer` or pass `hack open --prefer <auto|alias|dev>` to override.",
      "Not every compose service is routable: only services with Caddy labels and on `hack-dev` are exposed.",
      "Required labels for HTTP services: `caddy`, `caddy.reverse_proxy`, `caddy.tls=internal`.",
      "Quick checks: `hack open`, `hack open <sub>`, `hack open --json`.",
    ],
  },
  {
    id: "tls",
    title: "TLS + valid-hostname constraints",
    surfaces: ["docs", "skill", "primer"],
    bullets: [
      "`hack` uses Caddy internal PKI for HTTPS on routed hosts; trust CA with `hack global trust`.",
      "Containers get a combined public+local trust bundle (SSL_CERT_FILE etc.) once `hack global trust` has run; public TLS (package registries, external APIs) keeps working alongside local routed-host trust.",
      "If the combined bundle is missing, only Node gets local routed-host trust (NODE_EXTRA_CA_CERTS); OpenSSL-based tools keep public roots — run `hack global trust` to enable both.",
      "`.hack.local` is the new-project local development suffix; neither it nor legacy `.hack` is a public suffix.",
      "Use OAuth alias hosts (for example `*.hack.gy`) when providers require public-suffix-style callback domains.",
      "Alias hosts are still local-dev routes unless you add an external tunnel/remote ingress path.",
    ],
  },
  {
    id: "managed-files",
    title: "Project files (managed vs generated)",
    surfaces: ["docs", "skill", "rules"],
    bullets: [
      "Source-of-truth files: `.hack/hack.config.json`, `.hack/docker-compose.yml` in a Compose-format project (a native-format project has none), `.hack/hack.env.default.yaml`, and optional `.hack/hack.env.<overlay>.yaml`.",
      "Worktree-local env override files: `.hack/hack.env.local.yaml` and `.hack/hack.env.<overlay>.local.yaml`.",
      "Local-only files: `.hack.secret.key`, optional `.hack/.env` compatibility output, `.hack/.env.state.json`, and `.hack/.internal/` (runtime/local machine state; keep gitignored).",
      "Generated (do not hand-edit or read; use `hack env explain` for env diagnostics): `.hack/.internal/compose.override.yml`, `.hack/.internal/compose.env.override.yml`, `.hack/.internal/compose.runtime.override.yml`, `.hack/.branch/compose.<branch>.override.yml`, `.hack/.branch/compose.<branch>.runtime.override.yml`.",
      "Use `hack use` to inspect Compose remote selections and save a stopped checkout preference. For projects with remotes, start the whole project with `hack up`.",
      "Managed via CLI: `.hack/.internal/extra-hosts.json` (use `hack internal extra-hosts ...` commands).",
      "Lifecycle runtime files: `.hack/.internal/lifecycle/state.json`, `.hack/.internal/lifecycle/*.log`.",
      "Ignore rules: hack owns a committed `.hack/.gitignore` (created by init; for an existing project without it, `hack doctor` warns and `hack doctor --fix` creates or repairs it; runtime commands never write it and keep `git status` clean via the repo-local `info/exclude`) covering machine-local generated files (`.internal/`, `.branch/`, `.env`, `.env.state.json`, `hack.env*.local.yaml`) plus the retired `tickets/` cache path for upgrade safety; keep it committed, and if generated files leaked into git, `hack doctor --fix` untracks them (files stay on disk).",
    ],
  },
  {
    id: "worktrees",
    title: "Linked git worktrees",
    surfaces: ALL_SURFACES,
    bullets: [
      "Secret key inherits from the primary checkout automatically through the shared git common dir; set `HACK_ENV_SECRET_KEY` for CI or detached environments.",
      "With a Compose file, `hack up` in a linked worktree uses the checked-out branch by default. A detached linked worktree needs `--branch <name>`. Set `worktree.auto_branch=false` to use the base instance by default.",
      "For a native-format project on the native engine, use `hack up --branch <name>` even in a linked worktree. Without `--branch`, Hack selects the base instance and refuses a route that resolves to the worktree branch.",
      "Before `hack up` or `hack restart` auto-targets a new branch instance, Hack warns when the same worktree already owns a non-terminal instance; pass `--branch <name>` to make the target explicit.",
      "Implicit `hack down` retargets a uniquely owned same-checkout runtime after a Git branch rename, including Created and stopped containers; when multiple runtimes belong to the checkout, pass `--branch <name>` explicitly.",
      "`hack doctor` flags divergent secret keys and dev_host collisions across checkouts.",
    ],
  },
  {
    id: "networking",
    title: "Advanced networking (extra_hosts + local proxies/tunnels)",
    surfaces: ["docs", "skill"],
    bullets: [
      "Static host mappings: set `internal.extra_hosts` in `.hack/hack.config.json`.",
      "Dynamic host mappings: `hack internal extra-hosts set <hostname> <target>` / `unset` / `list`.",
      "For host-local proxies/tunnels, prefer `host-gateway` as target when possible.",
      "After mapping changes or proxy IP churn: `hack restart` and then `hack doctor`.",
    ],
  },
  {
    id: "workflow",
    title: "Standard workflow",
    surfaces: ALL_SURFACES,
    bullets: [
      "If `.hack/` is missing: `hack init` (writes the native-format `.hack/hack.config.json`; pass `--compose` for the legacy Compose layout)",
      'Start services: `hack up -d` (or `hack up --detach`), then wait for readiness with an explicit timeout. A cold first start (image pulls or builds) can itself exceed a short agent tool timeout, so run `hack up -d` in the background or with a longer tool timeout when starting cold, then poll readiness on a bounded deadline: check `hack ps --json` (native engine: `data.phase` reaches `ready-observed` on startup — `data.readiness` is also `ready` on Compose-format projects — and per-item `state`/`health` reflects live health; Compose engine: for expected long-running services, `data.services[]` has `status: "running"` and `health: "healthy"` when defined for native-format projects, or top-level `items[]` has `State: "running"` and `Health: "healthy"` when defined for Compose-format projects; expected one-shot services, such as dependency installers or migrations, must complete successfully with exit code 0 instead of remaining running) plus the long-running service\'s own health endpoint.',
      "On the native engine, `hack up` returns once every container has started, while health checks and routes are still warming; use `hack up --wait` only when your tool timeout covers the full start (otherwise start with `hack up -d` and use the bounded readiness poll above before calling a project URL). On Compose, `--wait` is passed to `docker compose up --wait` and needs detached mode (`--detach`, or `--json`, which implies it). `hack exec` and `hack run` wait for ready on their own.",
      "Check status: `hack ps` or `hack status`. `hack ps --wide` adds container, exit code and port details; `hack ps --copies` lists every checkout and branch instance of the project.",
      "Open app URL: `hack open --json`",
      "Restart: `hack restart`",
      "Stop services: `hack down`",
    ],
  },
  {
    id: "running-things",
    title: "Running things (decision guide)",
    surfaces: ALL_SURFACES,
    bullets: [
      "One-off command in a fresh service container (deps started as needed): `hack run <service> -- <cmd...>`; the `--` keeps child flags from being parsed as Hack options.",
      "Command inside an already-running service container: `hack exec <service> -- <cmd...>`.",
      "Host script that needs managed env: `hack host exec --env <overlay> --scope <service> -- <cmd...>`. Inspect variable names and non-secret config; never expose secret values in prompts, command arguments, logs, or source control.",
      "Interactive host shell with injected env: `hack host shell --env <overlay> --scope <service>`.",
      "Long command without holding the shell, in a Compose-format project that was not adopted: `hack run --detach <service> -- <cmd...>` or `hack exec --detach <service> -- <cmd...>` prints a command id at once. Native-format and adopted projects refuse `--detach`; run those commands in the foreground. Read it with `hack commands read <id> --follow`, check its state with `hack commands show <id>`, and stop it with `hack commands cancel <id>`. `--capture metadata` stores events and the outcome without output.",
      "Look inside a running Compose service: `hack files ls <service> <container-path>` and `hack files cat <service> <container-path>`.",
      "Browser/host URL: use `hack open <service> --json` (OAuth aliases are preferred when enabled). Container-to-container traffic should use Compose DNS.",
    ],
  },
  {
    id: "logs",
    title: "Logs",
    surfaces: ["docs", "skill", "primer"],
    bullets: [
      "Before reading logs, assess whether application output may contain sensitive values. Logs are not redacted; JSON is formatting, not redaction. Do not automatically ingest sensitive output into agent context.",
      "Fast tail: `hack logs <service>` reads the running engine's own logs. `--pretty`, `--compose` and the Loki flags are Compose-only; the native engine refuses them. Loki history is opt-in.",
      "Per-service tail: `hack logs <service>`",
      "Machine snapshot: `hack logs --json --no-follow`",
      "Loki history/query: `hack logs --loki --since 2h --pretty` or `hack logs --loki --query '{project=\"<name>\"}'`",
      "Force compose backend: `hack logs --compose`",
      "Global infra logs: `hack global logs caddy --no-follow --tail 200`",
    ],
  },
  {
    id: "diagnose",
    title: "Read-first diagnosis",
    surfaces: [],
    bullets: [
      "Read before changing anything, in this order, and stop once the cause is clear:",
      "Step 1, `hack ps --json`: which services exist and their state.",
      "Step 2, `hack doctor --json`: findings and stable E_* codes.",
      "Before Step 3, assess whether logs may contain injected values or credentials. Logs are not redacted; JSON is formatting, not redaction. Do not automatically ingest sensitive output into agent context. When only env names or presence are needed, prefer `hack env explain` or the value-free MCP env key inventory.",
      "Step 3, `hack logs --json --no-follow --tail 200`: a finite snapshot; add a service name to narrow it.",
      "Step 4, `hack env explain <key> --service <service>`: only when a value is suspect; it reports provenance without the value.",
      "Step 5, `hack global status`: shared proxy, DNS and logging infrastructure.",
      "Branch on `error.code`, not on message text; the code is the stable contract and the message may change.",
      "Report what each read showed before proposing a repair.",
    ],
  },
  {
    id: "lifecycle",
    title: "Lifecycle + startup",
    surfaces: ["docs", "skill"],
    bullets: [
      "Put host setup in `.hack/hack.config.json` under `startup`/`lifecycle` (not ad-hoc terminal tabs).",
      "Use `lifecycle.up.before` for pre-start hooks and `lifecycle.processes` for long-running host tasks.",
      "Lifecycle hooks and processes receive the selected overlay's `global` values plus `host` overrides; service-scoped values remain container-specific unless a host command explicitly selects that scope.",
      'For fixed-port host helpers such as SSM tunnels or local proxies, set `singleton.ports` and usually `onConflict: "adopt"` so Hack reuses an existing listener instead of starting duplicate tunnel stacks.',
      "Adopt only checks that every configured singleton port is already occupied; that is not a health, identity, or readiness check, and an unrelated service on the same port is adopted too. Pair adopt with a `lifecycle.up.before` identity check when the wrong listener would matter.",
      "`singleton` is a listener guard, not process ownership transfer; adopted external processes are left running on `hack down`.",
      "Inspect lifecycle status via `hack projects --details` and stream via `hack logs <service-or-process>`.",
      "Lifecycle session recovery is ownership-proven: Hack adopts healthy token-, definition-, and environment-matched sessions, replaces owned stale sessions, and refuses to kill same-name sessions without deterministic ownership proof.",
      "`hack doctor --fix` reaps an orphan lifecycle session only when mux ownership is proven and its Compose instance is absent; unverified same-name sessions are never modified.",
      "After `hack up` or `hack restart`, running services and successful one-shot services (`exited` with code 0) count as successful. Hack recognizes dependency installers, `hack.service.one-shot=true`, and services referenced by Compose `condition: service_completed_successfully`; other states return `E_STARTUP_INCOMPLETE`, and `hack doctor` warns about containers stuck in `Created`.",
      "Detached startup is bounded; a hung Compose operation returns `E_STARTUP_TIMEOUT`, terminates its process group, and `hack doctor --fix` can start exact containers left in `Created`.",
      "Target only affected services with `hack up <service...> --detach`, `hack restart <service...>`, or `hack env apply --service <service>`; scoped operations skip project lifecycle hooks and implicit dependency startup.",
      "Use `hack env explain <KEY> --env <overlay> --service <service> --target <host|compose>` for redacted source, precedence, availability, and delivery diagnostics.",
      "Dependency installer services are detected generically by command or `hack.dependencies.bootstrap=true`; registry env references are preflighted before container mutation. Optional `hack.dependencies.cache-volume`, `hack.dependencies.lockfiles`, and `hack.dependencies.runtime-files` labels enable lockfile/runtime-keyed volumes shared across compatible worktrees.",
      "`hack up --always` marks the project for machine-local autostart and starts it; review with `hack autostart list` and undo with `hack autostart remove`.",
      "Native engine only: `hack down --recover` reconciles an interrupted stop and keeps data. `hack down --remove-data` deletes a Compose-format project's owned data volumes after a confirmed stop; it asks first, needs `--yes` in scripted runs, is refused for a native-format project, and is for explicit requests only.",
      "Compose only: `hack data export` backs up a stopped project's named volumes to verified tar files and `hack data import <backupDir>` restores them; import never overwrites a volume that holds data.",
      "`hack down --prune-caches` can remove only confirmed Compose-owned named volumes mounted exclusively at `.next` destinations or explicitly labeled `hack.cache.disposable=true`; it is confirmation-gated, requires `--yes` for JSON/scripted runs, and never performs broad volume pruning.",
    ],
  },
  {
    id: "workspaces",
    title: "Workspaces (mux-managed, tmux-first by default)",
    surfaces: ["docs", "skill"],
    bullets: [
      "Picker: `hack session` for persistent project workspaces.",
      "Reuse/create: `hack session start <project>`",
      "Env-scoped workspace: `hack session start <project> --env qa --service api --detach`",
      "Force isolated agent workspace: `hack session start <project> --new --name agent-1` (`<project>--agent-1`).",
      'Execute in workspace: `hack session exec <workspace> "<command>"`',
      'Execute in workspace with injected env: `hack session exec <workspace> --env qa --service api "bun db:migrate"`',
      "Stop workspace: `hack session stop <workspace>`",
    ],
  },
  {
    id: "env-composition",
    title: "Env composition",
    surfaces: ALL_SURFACES,
    bullets: [
      "Layer order: `.hack/hack.env.default.yaml`, the selected `.hack/hack.env.<overlay>.yaml`, then worktree-local `.hack/hack.env.local.yaml` and `.hack/hack.env.<overlay>.local.yaml`; service values override `global`, and host commands apply `host` values last.",
      "`hack.env*.local.yaml` files are local-only, can contain plaintext and must not be committed. Check existing file permissions and Git tracking; ignore rules do not untrack a file already in Git.",
      "`hack env list` hides every value by default, including plaintext values migrated from a v4 `.hack/.env`; JSON contains metadata without values too. Prefer this inventory or `hack env explain` when checking configuration without exposing values.",
      "Omit `--env` to use the configured default overlay; `--env base` (or `default`/`none`) selects base layers only, the same on every command. An overlay name grants no production authority and no network or instance isolation.",
      "Use `hack env explain <KEY> --env <overlay> --service <service>` for provenance without the value; `hack env get <KEY>` and `hack secrets get <name>` print plaintext. Use them only when the value itself is explicitly needed, and treat their output as secret.",
      "Generated env and override files (such as `.hack/.env` and `.hack/.internal/compose.env.override.yml`) may hold decrypted or runtime values — do not read them; use `hack env explain` instead.",
      "Store a secret by piping it: `<secret-source> | hack env add <KEY> --service <service> --secret --value-stdin` (or the hidden prompt in a terminal); never pass secret values as command arguments, where shell history and process listings expose them.",
      "Running containers keep the env they were created with; after an env change, refresh with `hack env apply --service <service>` or `hack restart`.",
      "Accepted flags, injection timing and refresh path per command: the command and delivery matrix in Hack's env guide, `https://hack.foo/docs/v5/env`.",
    ],
  },
  {
    id: "env-commands",
    title: "Env commands",
    surfaces: [],
    bullets: [
      "`hack env list --env <overlay> --service <service>` shows names, scope, source layer and set/unset state without values; add `--json` for metadata. Plaintext values are hidden too, including migrated entries. Modern metadata inspection does not require the decryption key.",
      "`hack env set <key> <value> --local` writes a non-secret value to the worktree-local override file for the selected overlay; drop `--local` only when the request covers the shared, committed overlay.",
      "`hack env exec --env <overlay> --service <service> -- <cmd...>` runs one host command with the resolved env injected; use `hack env exec --env <overlay> --shell '<command>'` when `$VAR` must expand inside the child shell, and add `--timeout <seconds>` to bound a non-TTY job.",
      "`hack env apply --env <overlay> --service <service>` recreates that one service so it picks up changed values.",
    ],
  },
  {
    id: "env-safety",
    title: "Env safety",
    surfaces: [],
    bullets: [
      "A secret value never goes in command arguments or agent prompts. Store one with `hack env set <key> --secret` and no value, which the user runs in their own terminal and answers at its hidden prompt.",
      "Generated env and override files (such as `.hack/.env` and `.hack/.internal/compose.env.override.yml`) may hold decrypted or runtime values — do not read them; use `hack env explain` instead.",
      "`hack env protect` lists plaintext key names without values; `hack env protect KEY...` encrypts matching entries in their existing scopes and overlays. It does not move values or remove legacy compatibility copies. `--env` and `scope.KEY` narrow the conversion. `hack env add KEY --secret` and `hack env set KEY --secret` refuse positional values; use `--value-stdin` or the hidden prompt. Never use the unsafe `--allow-secret-argv` compatibility flag for real secrets. `hack env get`, `hack secrets get` and interactive `hack env list --show-values` are plaintext sinks: run them only when the user asks for the value itself, never to check that a key exists, and do not repeat their output in replies, logs or files.",
    ],
  },
  {
    id: "env-keys",
    title: "Project env key",
    surfaces: [],
    bullets: [
      "The first `--secret` value in a project creates its key file, `.hack.secret.key`. Never print, commit or copy the key into chat; `hack doctor` reports its state and format without the key.",
      "A project started on v5 gets a key that begins with `hack-env-key-v2:`. Its secrets are stored as `v2:...` values, and an env file that holds one has `version: 2` and an `id` line. Keep both lines.",
      "A `v2:` secret opens only in the layer file, scope and variable name it was written for. Copy the whole env file, never a single encrypted value, and re-enter a secret with `hack env set <key> --secret` to move it.",
      "Hack v4 cannot read a `version: 2` env file, so everyone who shares that project needs v5. An existing project keeps its legacy key and its `v1:...` secrets, which v4 still reads; nothing converts them.",
      "`hack doctor` names the format in its env key check: `key format: v2`, `key format: legacy` or `key format: legacy text`. A v2 key and a legacy key do not open each other's values.",
      "If the key is missing, copy the original from a checkout that has it; a new key cannot decrypt existing values.",
      "Use another key for one run with `--key-file <path>` or `--key-env <NAME>` on `hack env list`, `get`, `add` and `set`. Pass a path or a variable name, never the key itself.",
    ],
  },

  {
    id: "branch-instances",
    title: "Branch instances (parallel envs)",
    surfaces: ["docs", "skill", "primer"],
    bullets: [
      "Use a branch instance when you need two versions running at once (PR review, experiments, migrations) or want to keep a stable environment while testing another branch.",
      "Target one with `--branch <name>` (for example: `hack up --branch <name> --detach`). It works on up, down, restart, ps, open, logs, run, exec, doctor, `config show`, `data`, `files` and `commands`.",
      "Use the same `--branch <name>` for later commands. See Linked git worktrees for when Hack can infer the branch.",
      "Containers in Compose-format and native-format projects, on both engines, receive `HACK_RUNTIME_METADATA` plus `HACK_DEV_URL`, `HACK_ALIAS_URL`, and current-service URL fields derived from effective routes; explicit project env and authored env values win. Use Compose DNS for internal traffic and this metadata for browser-facing links, OAuth callbacks, and webhooks.",
    ],
  },
  {
    id: "branch-aliases",
    title: "Branch aliases",
    surfaces: [],
    bullets: [
      "Aliases are entries in `.hack/hack.branches.json`; `hack up --branch <name>` records or refreshes its entry automatically.",
      "`hack branch add <name> --note <text>` registers one ahead of time, and `hack branch list` shows each alias with its note and last use.",
      "`hack branch open <name>` opens that branch's routed host; `hack branch open <name> --prefer <auto|alias|dev>` selects which host.",
      "`hack branch remove <name>` deletes only the alias entry and leaves any running instance alone; stop the instance with `hack down --branch <name>`.",
    ],
  },

  {
    id: "targeting",
    title: "Project targeting",
    surfaces: ["docs", "skill", "primer"],
    bullets: [
      "From repo root, commands use that project automatically.",
      "Else use `--project <name>` (registry) or `--path <repo-root>`.",
      "List projects: `hack projects --json`",
    ],
  },
  {
    id: "global-infra",
    title: "Global infra",
    surfaces: ["docs", "skill"],
    bullets: [
      "Bootstrap once: `hack global install`",
      "Start/stop/status: `hack global up`, `hack global down`, `hack global status`",
      "The global logging stack (Loki/Grafana) is opt-in; use `hack global up --logging` before Loki/Grafana queries if it is off.",
    ],
  },
  {
    id: "daemon",
    title: "Daemon (optional)",
    surfaces: ["docs", "skill"],
    bullets: [
      "Start for faster JSON status/ps: `hack daemon start`",
      "Check status: `hack daemon status`",
    ],
  },
  {
    id: "docs",
    title: "Hack documentation",
    surfaces: ["docs", "skill"],
    bullets: [
      "Pages: `https://hack.foo/docs/v5/<page>` (for example `/docs/v5/install`, `/docs/v5/env`, `/docs/v5/reference/cli`). Append `.md` to any page URL for raw Markdown (for example `https://hack.foo/docs/v5/install.md`).",
      "As plain text: `https://hack.foo/v5/llms.txt` lists every v5 page with `.md` links and `https://hack.foo/v5/llms-full.txt` holds them all in one file.",
      "`hack <command> --help` is the authority for the installed version's flags.",
    ],
  },

  {
    id: "maintenance",
    title: "Agent integration maintenance",
    surfaces: ALL_SURFACES,
    bullets: [
      "Hack v5 does not inject project instructions, install session hooks, audit integration freshness or automatically update skills. Existing customized and legacy files are preserved; review and remove obsolete entries manually only with authorization.",
    ],
  },
  {
    id: "agent-setup",
    title: "Explicit agent tools",
    surfaces: ["docs", "skill", "primer"],
    bullets: [
      "Agent tools are explicit opt-ins: install the native hack plugin through the selected client, then invoke its skills. The plugin ships skills only, with no automatic hooks, rules or MCP server.",
      "For an explicitly selected standalone Codex skill, use hack setup codex with the intended scope. MCP is separate: select hack-mcp or hack mcp install with an explicit client and scope; preserve verified executable and candidate bundle selection. MCP installation never injects AGENTS.md or CLAUDE.md.",
      "Agent-assisted onboarding (Compose format): `hack init --compose --with claude|codex` (new repos) or `hack agent onboard` (existing Compose projects) print/hand off the full setup prompt; the `/hack-init` skill and the `hack-init` MCP prompt return the same content. No-shell clients pass `repoRoot` (the repository root path) to the `hack-init` MCP prompt to include Hack's repo inventory.",
      "Init prompt: `hack agent init` (use --client cursor|claude|codex to open)",
      "Init patterns: `hack agent patterns`",
    ],
  },
];

/**
 * Select the canonical sections tagged for a rendered surface, in order.
 */
export function sectionsForSurface(opts: {
  readonly surface: InstructionSurface;
}): readonly InstructionSection[] {
  return INSTRUCTION_SECTIONS.filter((section) =>
    section.surfaces.includes(opts.surface)
  );
}

/**
 * Render the canonical sections for a surface as a markdown-ish block.
 *
 * @param opts.surface - Which surface's tagged sections to include.
 * @param opts.headingStyle - `markdown` renders `## Title` headings;
 *   `plain` renders compact `Title:` label lines (used by the embedded
 *   docs snippet and the primer).
 * @returns Joined section blocks separated by blank lines, no trailing newline.
 */
export function renderInstructionSections(opts: {
  readonly surface: InstructionSurface;
  readonly headingStyle: InstructionHeadingStyle;
}): string {
  const blocks = sectionsForSurface({ surface: opts.surface }).map((section) =>
    renderInstructionSection({ section, headingStyle: opts.headingStyle })
  );
  return blocks.join("\n\n");
}

/**
 * Normalize generated instruction text for drift comparison: unify line
 * endings, drop trailing whitespace, collapse repeated blank lines, and trim.
 */
export function normalizeInstructionText(opts: {
  readonly text: string;
}): string {
  return opts.text
    .replace(/\r\n/g, "\n")
    .split("\n")
    .map((line) => line.trimEnd())
    .join("\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

/** Render one canonical section for explicitly requested guidance. */
export function renderInstructionSection(opts: {
  readonly section: InstructionSection;
  readonly headingStyle: InstructionHeadingStyle;
}): string {
  const bullets = opts.section.bullets.map((bullet) => `- ${bullet}`);
  if (opts.headingStyle === "markdown") {
    return [`## ${opts.section.title}`, "", ...bullets].join("\n");
  }
  return [`${opts.section.title}:`, ...bullets].join("\n");
}
