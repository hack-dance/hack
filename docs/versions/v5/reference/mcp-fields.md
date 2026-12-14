# MCP fields and results

Exact tool inputs for `hack mcp serve`, read from the server's `tools/list`. Start
with [Agent integrations](../integrations.md) for setup and
[MCP tools](../../reference/mcp-tools.md) for each tool's CLI command, results
and refusals. These are MCP JSON input names, not CLI flag spellings.

Registration does not establish backend compatibility. The native preview has a
narrower admission contract; a Compose tool is not an alternative native
lifecycle API. A successful command result is not application health or readiness.

## Input rules

When you omit all three project selectors, the server checks its working
directory. Most project tools can use an unregistered project there.
`hack.project.instances` always needs a registered project. For a named
project, root or path, use `hack.projects.list` to check the registration.

Schema-optional selectors can still have conditional requirements. `hack.project.init` requires `path` or `repoRoot`. Do not provide conflicting selectors. `service` and `services`, `compose` and `loki`, profiles and runtime selection interact through the command handler. The schema does not promise every combination succeeds.

Run and exec time out after 120000 ms by default. Init uses a 180000 ms child timeout and exposes no timeout input. Log tail collection defaults to 200 events and 5000 ms. These are handler fallbacks, not schema defaults. An omitted log `tail` can be forwarded to the CLI, which has its own default. For work longer than a few minutes, use `hack.project.command.start` and read it with `hack.project.command.read`.

`hack.project.exec` requires a nonempty `cmd` array; run allows `cmd` to be omitted. Ceilings: `tail` and `maxEvents` ≤10000, `maxMs` ≤60000, run/exec `timeoutMs` ≤600000. Identifiers are at most 253 characters and must start with a letter or digit. Env keys match `^[A-Za-z_][A-Za-z0-9_]*$`, which is broader than CLI uppercase keys, so a later CLI refusal is possible. See [MCP tools](../../reference/mcp-tools.md) for typed pre-spawn failures.

Each section gives the tool's title and annotation class (`read-only`, `additive` or `destructive`).

## `hack.projects.list`

List hack projects. Class: read-only.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `filter` | Optional | string | Filter by project name |
| `includeGlobal` | Optional | boolean | Include global infra projects |
| `includeUnregistered` | Optional | boolean | Include unregistered compose projects |


## `hack.project.status`

Project status. Class: read-only.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree name |
| `profiles` | Optional | string[]; each `^[A-Za-z0-9][A-Za-z0-9_.-]*$`, ≤253 | Compose profile names |


## `hack.project.up`

Start project. Class: additive.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree name |
| `profiles` | Optional | string[]; each `^[A-Za-z0-9][A-Za-z0-9_.-]*$`, ≤253 | Compose profile names |


## `hack.project.down`

Stop project. Class: destructive.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree name |
| `profiles` | Optional | string[]; each `^[A-Za-z0-9][A-Za-z0-9_.-]*$`, ≤253 | Compose profile names |


## `hack.project.restart`

Restart project. Class: additive.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree name |
| `profiles` | Optional | string[]; each `^[A-Za-z0-9][A-Za-z0-9_.-]*$`, ≤253 | Compose profile names |


## `hack.project.run`

Run command in service container. Class: destructive.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree name |
| `profiles` | Optional | string[]; each `^[A-Za-z0-9][A-Za-z0-9_.-]*$`, ≤253 | Compose profile names |
| `service` | Required | string; `^[A-Za-z0-9][A-Za-z0-9_.-]*$`; ≤253 | Compose service name |
| `cmd` | Optional | string[] | Command arguments |
| `workdir` | Optional | string | Working directory inside the container (default: the container's own working directory) |
| `timeoutMs` | Optional | integer; >0; ≤600000 | Command timeout in ms (default 120000). When it runs out Hack stops the command and the result has timedOut: true; for anything longer than a few minutes use hack.project.command.start (1-600000) |


## `hack.project.logs.snapshot`

Snapshot logs. Class: read-only.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree name |
| `profiles` | Optional | string[]; each `^[A-Za-z0-9][A-Za-z0-9_.-]*$`, ≤253 | Compose profile names |
| `service` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_.-]*$`; ≤253 | Single service name |
| `services` | Optional | string[]; each `^[A-Za-z0-9][A-Za-z0-9_.-]*$`, ≤253 | Multiple service names |
| `query` | Optional | string | Raw LogQL selector/query |
| `loki` | Optional | boolean | Force Loki backend |
| `compose` | Optional | boolean | Force docker compose backend |
| `tail` | Optional | integer; >0; ≤10000 | Tail last N log lines (1-10000) |
| `since` | Optional | string | Start time (RFC3339 or duration) |
| `until` | Optional | string | End time (RFC3339 or duration) |


## `hack.project.logs.tail`

Tail logs. Class: read-only.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree name |
| `profiles` | Optional | string[]; each `^[A-Za-z0-9][A-Za-z0-9_.-]*$`, ≤253 | Compose profile names |
| `service` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_.-]*$`; ≤253 | Single service name |
| `services` | Optional | string[]; each `^[A-Za-z0-9][A-Za-z0-9_.-]*$`, ≤253 | Multiple service names |
| `query` | Optional | string | Raw LogQL selector/query |
| `loki` | Optional | boolean | Force Loki backend |
| `compose` | Optional | boolean | Force docker compose backend |
| `tail` | Optional | integer; >0; ≤10000 | Tail last N log lines (1-10000) |
| `since` | Optional | string | Start time (RFC3339 or duration) |
| `until` | Optional | string | End time (RFC3339 or duration) |
| `maxEvents` | Optional | integer; >0; ≤10000 | Max type:log events to collect; start, heartbeat, error and end events do not count (1-10000) |
| `maxMs` | Optional | integer; >0; ≤60000 | Max duration in ms (1-60000) |


## `hack.project.open`

Resolve project URL. Class: read-only.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree name |
| `target` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_.-]*$`; ≤253 | Target host or subdomain |


## `hack.project.init`

Initialize project. Class: destructive.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `name` | Optional | string | Project slug |
| `devHost` | Optional | string | DEV_HOST override |
| `oauth` | Optional | boolean | Enable OAuth alias host |
| `oauthTld` | Optional | string | OAuth alias TLD |
| `manual` | Optional | boolean | Skip discovery and generate a minimal compose |
| `noDiscovery` | Optional | boolean | Skip discovery even if available |


## `hack.project.exec`

Exec command in running service. Class: destructive.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree name |
| `profiles` | Optional | string[]; each `^[A-Za-z0-9][A-Za-z0-9_.-]*$`, ≤253 | Compose profile names |
| `service` | Required | string; `^[A-Za-z0-9][A-Za-z0-9_.-]*$`; ≤253 | Running compose service name |
| `cmd` | Required | string[]; at least 1 | Command and arguments (at least one entry) |
| `workdir` | Optional | string | Working directory inside the container (default: the container's own working directory) |
| `timeoutMs` | Optional | integer; >0; ≤600000 | Command timeout in ms (default 120000). When it runs out Hack stops the command and the result has timedOut: true; for anything longer than a few minutes use hack.project.command.start (1-600000) |


## `hack.project.doctor`

Diagnose project setup. Class: read-only.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree name |


## `hack.project.env.explain`

Explain env key. Class: read-only.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `env` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_.-]*$`; ≤253 | Env overlay name; 'base' or 'default' selects base layers only |
| `service` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_.-]*$`; ≤253 | Env scope: 'global' or a compose service name |
| `key` | Required | string; `^[A-Za-z_][A-Za-z0-9_]*$`; ≤253 | Env key name (letters, digits and _) |
| `target` | Optional | "host" or "compose" | Env view: host (default) or compose |


## `hack.project.env.keys`

List env keys. Class: read-only.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `env` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_.-]*$`; ≤253 | Env overlay name; 'base' or 'default' selects base layers only |
| `service` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_.-]*$`; ≤253 | Env scope: 'global' or a compose service name |


## `hack.project.instances`

List project instances. Class: read-only.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |


## `hack.project.target`

Inspect project target. Class: read-only.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string; ≤253 chars | Registered project name (exclusive with path) |
| `path` | Optional | string; ≤4096 chars | Checkout path, absolute or relative (exclusive with projectName) |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree name |
| `service` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_.-]*$`; ≤253 | Compose service to resolve |
| `env` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_.-]*$`; ≤253 | Env overlay name; 'base' or 'default' selects base layers only |
| `expectGeneration` | Optional | string; `^cfg-v0:[0-9a-f]{32}$` | Refuse unless the config generation still equals this id |


## `hack.project.task.list`

List reviewed tasks. Class: read-only.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string; ≤253 chars | Registered project name (exclusive with path) |
| `path` | Optional | string; ≤4096 chars | Checkout path, absolute or relative (exclusive with projectName) |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree name |
| `env` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_.-]*$`; ≤253 | Env overlay name; 'base' or 'default' selects base layers only |
| `expectGeneration` | Optional | string; `^cfg-v0:[0-9a-f]{32}$` | Refuse unless the config generation still equals this id |


## `hack.project.task.inspect`

Inspect a reviewed task. Class: read-only.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `task` | Required | string; `^[a-z0-9][a-z0-9._-]{0,63}$` | Task id from hack.project.task.list |
| `projectName` | Optional | string; ≤253 chars | Registered project name (exclusive with path) |
| `path` | Optional | string; ≤4096 chars | Checkout path, absolute or relative (exclusive with projectName) |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree name |
| `env` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_.-]*$`; ≤253 | Env overlay name; 'base' or 'default' selects base layers only |
| `expectGeneration` | Optional | string; `^cfg-v0:[0-9a-f]{32}$` | Refuse unless the config generation still equals this id |


## `hack.project.command.start`

Start a background command. Class: destructive.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree instance to start the command on |
| `operation` | Required | "exec" or "run" | exec or run |
| `service` | Required | string; `^[A-Za-z0-9][A-Za-z0-9_.-]*$`; ≤253 | Compose service name |
| `cmd` | Required | string[] | Command and arguments (exec needs at least one entry) |
| `workdir` | Optional | string | Working directory inside the container (default: the container's own working directory) |
| `timeoutMs` | Optional | integer; ≥1000; ≤21600000 | Stop the command after this long (default 1800000) |
| `stallAfterMs` | Optional | integer; ≥0; ≤21600000 | Advisory stall after this long without output (default 120000, 0 off) |
| `capture` | Optional | "full" or "metadata" | Store output (full) or only events and outcome (metadata) |
| `requestKey` | Required | string; `^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$` | Caller-chosen idempotency key, scoped to the project: the same key with the same inputs returns the existing command (reused: true) while its result is kept; after the result expires the key is refused (E_RESULT_EXPIRED) for 7 days, then forgotten. The same key with different inputs is refused (E_REQUEST_CONFLICT) |


## `hack.project.command.read`

Read a background command. Class: read-only.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree instance the command was started on |
| `commandId` | Required | string; `^cmd_[a-z0-9]{26}$` | Background command id from hack.project.command.start |
| `after` | Optional | string; ≤128 chars | Cursor from a previous result (default: from the start) |
| `waitMs` | Optional | integer; ≥0; ≤30000 | Longest wait in ms (0-30000) |
| `maxBytes` | Optional | integer; ≥16384; ≤262144 | Output text budget in bytes (16384-262144, default 32768) |


## `hack.project.command.inspect`

Inspect a background command. Class: read-only.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree instance the command was started on |
| `commandId` | Required | string; `^cmd_[a-z0-9]{26}$` | Background command id from hack.project.command.start |


## `hack.project.command.cancel`

Cancel a background command. Class: destructive.

| Input | Presence | Type / validation | Meaning |
| --- | --- | --- | --- |
| `projectName` | Optional | string | Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path. |
| `repoRoot` | Optional | string | Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots. |
| `path` | Optional | string | Path inside a registered project (absolute, or relative to the server's working directory). |
| `branch` | Optional | string; `^[A-Za-z0-9][A-Za-z0-9_./-]*$`; ≤253 | Branch/worktree instance the command was started on |
| `commandId` | Required | string; `^cmd_[a-z0-9]{26}$` | Background command id from hack.project.command.start |

## Prompt arguments

`hack-init` is a prompt, separate from `hack.project.init`. Mode defaults to existing-project. Prompt hints do not become init tool inputs.

A supplied `repoRoot` triggers inventory and replaces the mode/projectName/devHost hints.

| Argument | Presence | Declaration |
| --- | --- | --- |
| `arguments.repoRoot` | Optional | `string` |
| `arguments.mode` | Optional | `string` |
| `arguments.projectName` | Optional | `string` |
| `arguments.devHost` | Optional | `string` |


## Common result

The emitted MCP transport subset is `content[]` with `type`/`text`, `structuredContent`, and `isError` on failure. The table describes the common structured payload, not every SDK extension. When present, the error object contains required string code/reason/message fields. Optional `data` is declared unknown; it is not a machine-validated closed nested schema.

| Field | Type | Presence |
| --- | --- | --- |
| `structuredContent.ok` | `boolean` | Required |
| `structuredContent.outputTruncated` | `boolean` | Optional |
| `structuredContent.command` | `string` | Required |
| `structuredContent.exitCode` | `number` | Required |
| `structuredContent.stdout` | `string` | Required |
| `structuredContent.stderr` | `string` | Required |
| `structuredContent.data` | `unknown` | Optional |
| `structuredContent.spawned` | `literal false` | Optional |
| `structuredContent.error` | `object` | Optional |


Up/down/restart/init do not return a typed data status or readiness object. Open returns `data.url` without launching a browser. Status forwards the selected command JSON; a Compose result has project/branch/composeProject/items, and engine-specific item fields are open. Projects list forwards public CLI inventory JSON; consumers must tolerate version/runtime-specific metadata.

Run returns `data.limits.timeoutMs`; exec additionally reports an 8 MiB shared capture budget through `outputBytes`. Snapshot adds events/count/cutoff/limits.tail. Tail adds stop_reason/duration_ms and limits.maxEvents/maxMs. Omitted tail is echoed as null, not the child CLI default. Cutoff is null or `{bound,limit}` with bound events/bytes/time. A deliberate collection cutoff is distinct from backend failure. Tail counts only type:log events against maxEvents; start/heartbeat/error/end do not spend that counter.

### `McpEnvExplainData`

| Field | Type | Presence |
| --- | --- | --- |
| `key` | `string \\| null` | Required; null only if the type includes null |
| `available` | `boolean \\| null` | Required; null only if the type includes null |
| `secret` | `boolean \\| null` | Required; null only if the type includes null |
| `format` | `string \\| null` | Required; null only if the type includes null |
| `environment` | `string \\| null` | Required; null only if the type includes null |
| `requested_scope` | `string \\| null` | Required; null only if the type includes null |
| `effective_scope` | `string \\| null` | Required; null only if the type includes null |
| `target` | `string \\| null` | Required; null only if the type includes null |
| `delivered_to` | `readonly string[] \\| null` | Required; null only if the type includes null |
| `source` | `string \\| null` | Required; null only if the type includes null |
| `precedence` | `readonly string[] \\| null` | Required; null only if the type includes null |


### `McpEnvKeyEntry`

| Field | Type | Presence |
| --- | --- | --- |
| `key` | `string` | Required; null only if the type includes null |
| `secret` | `boolean` | Required; null only if the type includes null |
| `required` | `boolean \\| null` | Required; null only if the type includes null |
| `source` | `string \\| null` | Required; null only if the type includes null |
| `resolved_from` | `string \\| null` | Required; null only if the type includes null |
| `services` | `readonly string[] \\| null` | Required; null only if the type includes null |


### `McpEnvKeysData`

| Field | Type | Presence |
| --- | --- | --- |
| `format` | `string \\| null` | Required; null only if the type includes null |
| `environment` | `string \\| null` | Required; null only if the type includes null |
| `selected_scope` | `string \\| null` | Required; null only if the type includes null |
| `scopes` | `readonly string[] \\| null` | Required; null only if the type includes null |
| `keys` | `readonly McpEnvKeyEntry[]` | Required; null only if the type includes null |
| `missing_required` | `readonly string[]` | Required; null only if the type includes null |


### `McpInstanceService`

| Field | Type | Presence |
| --- | --- | --- |
| `service` | `string` | Required; null only if the type includes null |
| `containers` | `number` | Required; null only if the type includes null |
| `running` | `number` | Required; null only if the type includes null |


### `McpProjectInstance`

| Field | Type | Presence |
| --- | --- | --- |
| `branch` | `string \\| null` | Required; null only if the type includes null |
| `compose_project` | `string \\| null` | Required; null only if the type includes null |
| `working_dir` | `string \\| null` | Required; null only if the type includes null |
| `services` | `readonly McpInstanceService[]` | Required; null only if the type includes null |


### `McpInstancesData`

| Field | Type | Presence |
| --- | --- | --- |
| `project` | `string` | Required; null only if the type includes null |
| `found` | `boolean` | Required; null only if the type includes null |
| `runtime_ok` | `boolean \\| null` | Required; null only if the type includes null |
| `instances` | `readonly McpProjectInstance[]` | Required; null only if the type includes null |


The env projections withhold values, ciphertext and raw backend output. Projection null is different from a missing key. Instances describe discovered containers, not all configured branches. Doctor can return a nested CLI report under `data.data`; specialized engine and diagnostic subobjects remain open and are not exhaustively typed here.

## Log event fields

These are source types, not a closed validator for every parsed JSON line. Event type is start/log/heartbeat/error/end. Labels and fields are application-owned string maps. Do not enumerate application log keys as Hack API fields.

| Field | Type | Presence |
| --- | --- | --- |
| `data.events[].type` | `LogStreamEventType` | Required in declared source type |
| `data.events[].ts` | `string` | Required in declared source type |
| `data.events[].project` | `string` | Optional |
| `data.events[].backend` | `LogStreamBackend` | Optional |
| `data.events[].branch` | `string` | Optional |
| `data.events[].services` | `readonly string[]` | Optional |
| `data.events[].follow` | `boolean` | Optional |
| `data.events[].since` | `string` | Optional |
| `data.events[].until` | `string` | Optional |
| `data.events[].entry` | `LogJsonEntry` | Optional |
| `data.events[].message` | `string` | Optional |
| `data.events[].reason` | `string` | Optional |
| `data.events[].entry.source` | `"compose" \\| "loki"` | Required in declared source type |
| `data.events[].entry.message` | `string` | Required in declared source type |
| `data.events[].entry.raw` | `string` | Required in declared source type |
| `data.events[].entry.stream` | `"stdout" \\| "stderr"` | Optional |
| `data.events[].entry.project` | `string` | Optional |
| `data.events[].entry.service` | `string` | Optional |
| `data.events[].entry.instance` | `string` | Optional |
| `data.events[].entry.labels` | `Record<string, string>` | Optional |
| `data.events[].entry.timestamp` | `string` | Optional |
| `data.events[].entry.timestamp_ns` | `string` | Optional |
| `data.events[].entry.level` | `LogLevel` | Optional |
| `data.events[].entry.fields` | `Record<string, string>` | Optional |


## Contract boundaries

Nested engine/project/diagnostic variants and arbitrary application data remain open. Do not depend on private daemon/guest/compiler protocols. This field reference is source-reviewed and does not claim client-loading or cloud execution qualification.
