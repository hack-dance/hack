# Configuration fields

For complete project files, start with [Config examples](../recipes/config-examples.md)
or browse [Recipes](../recipes/overview.md). For overlay examples, see
[Environments](../recipes/environments.md).

For Linux host DNS and trust configuration, see
[Linux host setup](../../guides/linux-setup.md) and
[Linux certificate trust](../../guides/linux-certificate-trust.md).

Use [Environment and secrets](../../env.md) and [Lifecycle](../../lifecycle.md) for workflows. Fields below come from the project schema Hack generates (`renderProjectConfigSchemaJson` in [src/templates.ts](../../../src/templates.ts)) and its readers. The [generated command reference](../../reference/cli.md) wins where they differ.

The native preview accepts a narrower authored project model. This JSON/Compose reference does not establish native feature support. Start with [Native configuration import](../../reference/native-config-import.md) and the authored schemas linked from [Reference](overview.md).

The desktop preview's **Configuration** view edits selected project and global
settings through `hack config get` and `hack config set`. It previews the
command, validates supported inputs before saving, and checks the saved value
through the CLI. The project overlay field suggests names from `hack env list`.

## Project JSON

A project groups service definitions and env overlay files, while a routed service
adds host rules; these relationships span files rather than one JSON object.

```mermaid
---
title: Configuration file relationships
---
erDiagram
  PROJECT ||--o{ SERVICE : defines
  PROJECT ||--o{ OVERLAY : groups
  SERVICE ||--o{ ROUTE : exposes
```

This is a conceptual file map, not a database schema or a complete cardinality
contract. Services live in Compose, env overlays in YAML, and routes in Caddy
labels; host-only env scopes are omitted.

The project file is `.hack/hack.config.json`. Requiredness below is relative to the containing schema object or union variant. An optional parent does not become required because a child is required. Repeated paths describe different variants. The schema requires `name` and `dev_host`; the reader has compatibility fallbacks. A schema constraint is not proof the reader validates it. A `default` in the constraints column is a schema default; reader fallbacks are listed below.

| Field | Type | Within this variant | Constraints | Schema location |
| --- | --- | --- | --- | --- |
| `$schema` | `string` | Optional | — | `#/properties/$schema` |
| `min_cli_version` | `string` | Optional | — | `#/properties/min_cli_version` |
| `tools` | `object` | Optional | `{"additionalProperties":"object"}` | `#/properties/tools` |
| `tools.{name}.bins` | `array` | Required | `{"minItems":1}` | `#/properties/tools/additionalProperties/properties/bins` |
| `tools.{name}.version` | `string` | Optional | — | `#/properties/tools/additionalProperties/properties/version` |
| `tools.{name}.install` | `string` | Optional | — | `#/properties/tools/additionalProperties/properties/install` |
| `tools.{name}.optional` | `boolean` | Optional | — | `#/properties/tools/additionalProperties/properties/optional` |
| `tools.{name}.lose` | `string` | Optional | — | `#/properties/tools/additionalProperties/properties/lose` |
| `tools.{name}.always` | `boolean` | Optional | — | `#/properties/tools/additionalProperties/properties/always` |
| `tools.{name}.os` | `object` | Optional | `{"additionalProperties":"object"}` | `#/properties/tools/additionalProperties/properties/os` |
| `tools.{name}.os.{name}.bins` | `array` | Optional | `{"minItems":1}` | `#/properties/tools/additionalProperties/properties/os/additionalProperties/properties/bins` |
| `tools.{name}.os.{name}.version` | `string` | Optional | — | `#/properties/tools/additionalProperties/properties/os/additionalProperties/properties/version` |
| `tools.{name}.os.{name}.install` | `string` | Optional | — | `#/properties/tools/additionalProperties/properties/os/additionalProperties/properties/install` |
| `requires` | `object` | Optional | `{"additionalProperties":"object"}` | `#/properties/requires` |
| `requires.{name}.kind` | `string` | Optional | `{"enum":["aws-sso","gcloud-adc"]}` | `#/properties/requires/additionalProperties/properties/kind` |
| `requires.{name}.profile` | `string` | Optional | — | `#/properties/requires/additionalProperties/properties/profile` |
| `requires.{name}.tools` | `array` | Optional | — | `#/properties/requires/additionalProperties/properties/tools` |
| `requires.{name}.check` | `array` | Optional | `{"minItems":1}` | `#/properties/requires/additionalProperties/properties/check` |
| `requires.{name}.login` | `array` | Optional | `{"minItems":1}` | `#/properties/requires/additionalProperties/properties/login` |
| `name` | `string` | Required | — | `#/properties/name` |
| `dev_host` | `string` | Required | — | `#/properties/dev_host` |
| `defaultEnvConfig` | `string` | Optional | — | `#/properties/defaultEnvConfig` |
| `default_env_config` | `string` | Optional | — | `#/properties/default_env_config` |
| `logs` | `object` | Optional | `{"additionalProperties":true}` | `#/properties/logs` |
| `logs.follow_backend` | `string` | Optional | `{"enum":["compose","loki"]}` | `#/properties/logs/properties/follow_backend` |
| `logs.snapshot_backend` | `string` | Optional | `{"enum":["compose","loki"]}` | `#/properties/logs/properties/snapshot_backend` |
| `logs.clear_on_down` | `boolean` | Optional | — | `#/properties/logs/properties/clear_on_down` |
| `logs.retention_period` | `string` | Optional | — | `#/properties/logs/properties/retention_period` |
| `compose` | `object` | Optional | `{"additionalProperties":true}` | `#/properties/compose` |
| `compose.startupTimeoutMs` | `integer` | Optional | `{"minimum":1000,"maximum":3600000}` | `#/properties/compose/properties/startupTimeoutMs` |
| `compose.startupCeilingMs` | `integer` | Optional | `{"minimum":1000,"maximum":14400000}` | `#/properties/compose/properties/startupCeilingMs` |
| `localDirectories` | `array` | Optional | `{"maxItems":32,"uniqueItems":true}` | `#/properties/localDirectories` |
| `native` | `object` | Optional | `{"additionalProperties":true}` | `#/properties/native` |
| `native.sourceLimitMiB` | `integer` | Optional | `{"minimum":1,"maximum":512}` | `#/properties/native/properties/sourceLimitMiB` |
| `native.startTimeoutSeconds` | `integer` | Optional | `{"minimum":60,"maximum":600}` | `#/properties/native/properties/startTimeoutSeconds` |
| `internal` | `object` | Optional | `{"additionalProperties":true}` | `#/properties/internal` |
| `internal.dns` | `boolean` | Optional | — | `#/properties/internal/properties/dns` |
| `internal.tls` | `boolean` | Optional | — | `#/properties/internal/properties/tls` |
| `internal.extra_hosts` | `object` | Optional | `{"additionalProperties":{"type":"string"}}` | `#/properties/internal/properties/extra_hosts` |
| `oauth` | `object` | Optional | `{"additionalProperties":true}` | `#/properties/oauth` |
| `oauth.enabled` | `boolean` | Optional | — | `#/properties/oauth/properties/enabled` |
| `oauth.tld` | `string` | Optional | — | `#/properties/oauth/properties/tld` |
| `open` | `object` | Optional | `{"additionalProperties":true}` | `#/properties/open` |
| `open.prefer` | `string` | Optional | `{"enum":["auto","alias","dev"]}` | `#/properties/open/properties/prefer` |
| `worktree` | `object` | Optional | `{"additionalProperties":true}` | `#/properties/worktree` |
| `worktree.auto_branch` | `boolean` | Optional | — | `#/properties/worktree/properties/auto_branch` |
| `worktree.inherit_local` | `boolean` | Optional | — | `#/properties/worktree/properties/inherit_local` |
| `sessions` | `object` | Optional | `{"additionalProperties":true}` | `#/properties/sessions` |
| `sessions.mux` | `string` | Optional | `{"enum":["auto","tmux","none"]}` | `#/properties/sessions/properties/mux` |
| `startup` | `array` | Optional | — | `#/properties/startup` |
| `startup[].name` | `string` | Optional | — | `#/properties/startup/items/anyOf/1/properties/name` |
| `startup[].run` | `string` | Optional | — | `#/properties/startup/items/anyOf/1/properties/run` |
| `startup[].command` | `string` | Optional | — | `#/properties/startup/items/anyOf/1/properties/command` |
| `startup[].cwd` | `string` | Optional | — | `#/properties/startup/items/anyOf/1/properties/cwd` |
| `startup[].persistent` | `boolean` | Optional | — | `#/properties/startup/items/anyOf/1/properties/persistent` |
| `startup[].singleton` | `object` | Optional | `{"additionalProperties":false}` | `#/properties/startup/items/anyOf/1/properties/singleton` |
| `startup[].singleton.ports` | `array` | Required | `{"minItems":1,"uniqueItems":true}` | `#/properties/startup/items/anyOf/1/properties/singleton/properties/ports` |
| `startup[].singleton.onConflict` | `string` | Optional | `{"enum":["adopt","fail"]}` | `#/properties/startup/items/anyOf/1/properties/singleton/properties/onConflict` |
| `lifecycle` | `object` | Optional | `{"additionalProperties":false}` | `#/properties/lifecycle` |
| `lifecycle.runner` | `string` | Optional | `{"enum":["mux","supervisor"],"default":"mux"}` | `#/properties/lifecycle/properties/runner` |
| `lifecycle.up` | `object` | Optional | `{"additionalProperties":false}` | `#/properties/lifecycle/properties/up` |
| `lifecycle.up.before` | `array` | Optional | — | `#/properties/lifecycle/properties/up/properties/before` |
| `lifecycle.up.before[].name` | `string` | Optional | — | `#/properties/lifecycle/properties/up/properties/before/items/anyOf/1/properties/name` |
| `lifecycle.up.before[].command` | `string` | Required | — | `#/properties/lifecycle/properties/up/properties/before/items/anyOf/1/properties/command` |
| `lifecycle.up.before[].cwd` | `string` | Optional | — | `#/properties/lifecycle/properties/up/properties/before/items/anyOf/1/properties/cwd` |
| `lifecycle.up.before[].persistent` | `boolean` | Optional | — | `#/properties/lifecycle/properties/up/properties/before/items/anyOf/1/properties/persistent` |
| `lifecycle.up.before[].singleton` | `object` | Optional | `{"additionalProperties":false}` | `#/properties/lifecycle/properties/up/properties/before/items/anyOf/1/properties/singleton` |
| `lifecycle.up.before[].singleton.ports` | `array` | Required | `{"minItems":1,"uniqueItems":true}` | `#/properties/lifecycle/properties/up/properties/before/items/anyOf/1/properties/singleton/properties/ports` |
| `lifecycle.up.before[].singleton.onConflict` | `string` | Optional | `{"enum":["adopt","fail"]}` | `#/properties/lifecycle/properties/up/properties/before/items/anyOf/1/properties/singleton/properties/onConflict` |
| `lifecycle.up.after` | `array` | Optional | — | `#/properties/lifecycle/properties/up/properties/after` |
| `lifecycle.up.after[].name` | `string` | Optional | — | `#/properties/lifecycle/properties/up/properties/after/items/anyOf/1/properties/name` |
| `lifecycle.up.after[].command` | `string` | Required | — | `#/properties/lifecycle/properties/up/properties/after/items/anyOf/1/properties/command` |
| `lifecycle.up.after[].cwd` | `string` | Optional | — | `#/properties/lifecycle/properties/up/properties/after/items/anyOf/1/properties/cwd` |
| `lifecycle.up.after[].persistent` | `boolean` | Optional | — | `#/properties/lifecycle/properties/up/properties/after/items/anyOf/1/properties/persistent` |
| `lifecycle.up.after[].singleton` | `object` | Optional | `{"additionalProperties":false}` | `#/properties/lifecycle/properties/up/properties/after/items/anyOf/1/properties/singleton` |
| `lifecycle.up.after[].singleton.ports` | `array` | Required | `{"minItems":1,"uniqueItems":true}` | `#/properties/lifecycle/properties/up/properties/after/items/anyOf/1/properties/singleton/properties/ports` |
| `lifecycle.up.after[].singleton.onConflict` | `string` | Optional | `{"enum":["adopt","fail"]}` | `#/properties/lifecycle/properties/up/properties/after/items/anyOf/1/properties/singleton/properties/onConflict` |
| `lifecycle.down` | `object` | Optional | `{"additionalProperties":false}` | `#/properties/lifecycle/properties/down` |
| `lifecycle.down.before` | `array` | Optional | — | `#/properties/lifecycle/properties/down/properties/before` |
| `lifecycle.down.before[].name` | `string` | Optional | — | `#/properties/lifecycle/properties/down/properties/before/items/anyOf/1/properties/name` |
| `lifecycle.down.before[].command` | `string` | Required | — | `#/properties/lifecycle/properties/down/properties/before/items/anyOf/1/properties/command` |
| `lifecycle.down.before[].cwd` | `string` | Optional | — | `#/properties/lifecycle/properties/down/properties/before/items/anyOf/1/properties/cwd` |
| `lifecycle.down.before[].persistent` | `boolean` | Optional | — | `#/properties/lifecycle/properties/down/properties/before/items/anyOf/1/properties/persistent` |
| `lifecycle.down.before[].singleton` | `object` | Optional | `{"additionalProperties":false}` | `#/properties/lifecycle/properties/down/properties/before/items/anyOf/1/properties/singleton` |
| `lifecycle.down.before[].singleton.ports` | `array` | Required | `{"minItems":1,"uniqueItems":true}` | `#/properties/lifecycle/properties/down/properties/before/items/anyOf/1/properties/singleton/properties/ports` |
| `lifecycle.down.before[].singleton.onConflict` | `string` | Optional | `{"enum":["adopt","fail"]}` | `#/properties/lifecycle/properties/down/properties/before/items/anyOf/1/properties/singleton/properties/onConflict` |
| `lifecycle.down.after` | `array` | Optional | — | `#/properties/lifecycle/properties/down/properties/after` |
| `lifecycle.down.after[].name` | `string` | Optional | — | `#/properties/lifecycle/properties/down/properties/after/items/anyOf/1/properties/name` |
| `lifecycle.down.after[].command` | `string` | Required | — | `#/properties/lifecycle/properties/down/properties/after/items/anyOf/1/properties/command` |
| `lifecycle.down.after[].cwd` | `string` | Optional | — | `#/properties/lifecycle/properties/down/properties/after/items/anyOf/1/properties/cwd` |
| `lifecycle.down.after[].persistent` | `boolean` | Optional | — | `#/properties/lifecycle/properties/down/properties/after/items/anyOf/1/properties/persistent` |
| `lifecycle.down.after[].singleton` | `object` | Optional | `{"additionalProperties":false}` | `#/properties/lifecycle/properties/down/properties/after/items/anyOf/1/properties/singleton` |
| `lifecycle.down.after[].singleton.ports` | `array` | Required | `{"minItems":1,"uniqueItems":true}` | `#/properties/lifecycle/properties/down/properties/after/items/anyOf/1/properties/singleton/properties/ports` |
| `lifecycle.down.after[].singleton.onConflict` | `string` | Optional | `{"enum":["adopt","fail"]}` | `#/properties/lifecycle/properties/down/properties/after/items/anyOf/1/properties/singleton/properties/onConflict` |
| `lifecycle.processes` | `array` | Optional | — | `#/properties/lifecycle/properties/processes` |
| `lifecycle.processes[].name` | `string` | Required | — | `#/properties/lifecycle/properties/processes/items/properties/name` |
| `lifecycle.processes[].command` | `string` | Required | — | `#/properties/lifecycle/properties/processes/items/properties/command` |
| `lifecycle.processes[].cwd` | `string` | Optional | — | `#/properties/lifecycle/properties/processes/items/properties/cwd` |
| `lifecycle.processes[].singleton` | `object` | Optional | `{"additionalProperties":false}` | `#/properties/lifecycle/properties/processes/items/properties/singleton` |
| `lifecycle.processes[].singleton.ports` | `array` | Required | `{"minItems":1,"uniqueItems":true}` | `#/properties/lifecycle/properties/processes/items/properties/singleton/properties/ports` |
| `lifecycle.processes[].singleton.onConflict` | `string` | Optional | `{"enum":["adopt","fail"]}` | `#/properties/lifecycle/properties/processes/items/properties/singleton/properties/onConflict` |
| `lifecycle.sharedHelpers` | `array` | Optional | — | `#/properties/lifecycle/properties/sharedHelpers` |
| `lifecycle.sharedHelpers[].name` | `string` | Required | `{"pattern":"^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$"}` | `#/properties/lifecycle/properties/sharedHelpers/items/properties/name` |
| `lifecycle.sharedHelpers[].enabled` | `boolean` | Optional | — | `#/properties/lifecycle/properties/sharedHelpers/items/properties/enabled` |
| `lifecycle.sharedHelpers[].command` | `array` | Required | `{"minItems":1}` | `#/properties/lifecycle/properties/sharedHelpers/items/properties/command` |
| `lifecycle.sharedHelpers[].cwd` | `string` | Optional | `{"minLength":1}` | `#/properties/lifecycle/properties/sharedHelpers/items/properties/cwd` |
| `lifecycle.sharedHelpers[].port` | `integer` | Required | `{"minimum":1,"maximum":65535}` | `#/properties/lifecycle/properties/sharedHelpers/items/properties/port` |
| `lifecycle.sharedHelpers[].identityPath` | `string` | Optional | `{"pattern":"^/"}` | `#/properties/lifecycle/properties/sharedHelpers/items/properties/identityPath` |
| `lifecycle.sharedHelpers[].upstream` | `string` | Optional | `{"minLength":1}` | `#/properties/lifecycle/properties/sharedHelpers/items/properties/upstream` |
| `lifecycle.sharedHelpers[].upstreamEnv` | `string` | Optional | `{"pattern":"^[A-Za-z_][A-Za-z0-9_]*$"}` | `#/properties/lifecycle/properties/sharedHelpers/items/properties/upstreamEnv` |
| `lifecycle.sharedHelpers[].env` | `array` | Optional | `{"uniqueItems":true}` | `#/properties/lifecycle/properties/sharedHelpers/items/properties/env` |
| `lifecycle.sharedHelpers[].readyTimeoutMs` | `integer` | Optional | `{"minimum":1,"maximum":600000}` | `#/properties/lifecycle/properties/sharedHelpers/items/properties/readyTimeoutMs` |
| `controlPlane` | `object` | Optional | `{"additionalProperties":true}` | `#/properties/controlPlane` |
| `controlPlane.tui` | `object` | Optional | `{"additionalProperties":true}` | `#/properties/controlPlane/properties/tui` |
| `controlPlane.tui.logs` | `object` | Optional | `{"additionalProperties":true}` | `#/properties/controlPlane/properties/tui/properties/logs` |
| `controlPlane.tui.logs.maxEntries` | `number` | Optional | — | `#/properties/controlPlane/properties/tui/properties/logs/properties/maxEntries` |
| `controlPlane.tui.logs.maxLines` | `number` | Optional | — | `#/properties/controlPlane/properties/tui/properties/logs/properties/maxLines` |
| `controlPlane.tui.logs.historyTailStep` | `number` | Optional | — | `#/properties/controlPlane/properties/tui/properties/logs/properties/historyTailStep` |
| `controlPlane.usage` | `object` | Optional | `{"additionalProperties":true}` | `#/properties/controlPlane/properties/usage` |
| `controlPlane.usage.watchIntervalMs` | `number` | Optional | — | `#/properties/controlPlane/properties/usage/properties/watchIntervalMs` |
| `controlPlane.usage.historySize` | `number` | Optional | — | `#/properties/controlPlane/properties/usage/properties/historySize` |
| `controlPlane.daemon` | `object` | Optional | `{"additionalProperties":true}` | `#/properties/controlPlane/properties/daemon` |
| `controlPlane.daemon.autoStart` | `boolean` | Optional | — | `#/properties/controlPlane/properties/daemon/properties/autoStart` |
| `controlPlane.daemon.autostartEngineWaitMs` | `integer` | Optional | `{"minimum":1,"maximum":3600000,"default":600000}` | `#/properties/controlPlane/properties/daemon/properties/autostartEngineWaitMs` |


### Aliases and selection

Prefer `env.defaultOverlay` for the default overlay. The reader checks `env.defaultOverlay` before `env.default_overlay`; nested env selection precedes legacy `defaultEnvConfig`, which in turn precedes `default_env_config`. These nested fields are read even though the legacy generated schema does not enumerate the `env` object. `worktree.autoBranch` is an alias of `worktree.auto_branch`; a non-null snake_case value is selected before the camelCase alias, then parsed as a boolean. Use one spelling rather than conflicting aliases.

`worktree.inheritLocal` is also read as an alias of `worktree.inherit_local`; the same non-null snake_case precedence applies. It controls eligible local configuration inheritance in the legacy linked-worktree path; it does not make every ignored file or native state inheritable.

### Effective fallbacks

| Field | Fallback | Scope |
| --- | --- | --- |
| `logs.follow_backend` | `"compose"` | consumer fallback, not schema default |
| `logs.snapshot_backend` | `"loki"` | consumer fallback, can fall back or be explicitly forced |
| `startup[].persistent` | `false` | reader/workflow default documented in lifecycle |
| `worktree.auto_branch` | `true` | reader/caller default; linked checkouts only |
| `values.global` | `{}` | parser normalization |
| `environment` | `null` | selected layer environment fallback, not a fixed literal |
| `branchRegistry.branches` | `[]` | missing-file writer default, not proof invalid files are rewritten |


Log preferences are not forced backend selection. Follow mode prefers Compose; snapshots prefer Loki, with consumer-specific fallback. `startup[].persistent` defaults false. Linked-worktree auto-branch selection defaults on in the legacy Compose path; an ordinary checkout remains the base instance. Follow the runtime-specific command guide.

### Hooks and processes

`startup` accepts string shorthand or objects. Startup objects require at least one of `run` or `command`. The reader prefers `run` and drops entries whose selected command is empty. They accept optional `name`/`cwd`, and `persistent` (false by default). `lifecycle.up.before/after` and `lifecycle.down.before/after` are hook arrays; their command-object variants require `command`. Do not transfer the startup-only `run` spelling to every hook. `lifecycle.processes` names long-lived processes and requires `name` and `command`. `singleton.ports` contains unique positive ports; `singleton.onConflict` selects `adopt` or `fail`. Read [Lifecycle](../../lifecycle.md) for working-directory origins, ordering, ownership and failure behavior.

### Scope exclusions

The schema also declares `remotes` and `controlPlane` `gateway`, `cluster`, `nodeId`, `supervisor`, `extensions` and `secrets` fields. They are omitted above: remote, gateway and cluster features are unsupported, and the others are retained internals, not a supported API. `controlPlane.secrets` is the legacy secret-backend strategy (see `hack env backend`), separate from the managed YAML format below. `remotes`, `requires` and `tools` each require `min_cli_version`. Neither permissive unknown keys nor a retained schema field makes a backend qualified. Internal daemon, guest and compiler transport types are not public API specifications.

## Managed environment YAML

Files such as `.hack/hack.env.default.yaml` use `values`, not the older JSON `vars` format. Use `hack env` to manage values and [Share environment and secrets](../guides/share-environment.md) for key handling. Examples must use placeholders, never real secret values.

| Field | Type / requirement |
| --- | --- |
| `version` | literal 1; required |
| `environment` | string; optional; reader falls back to selected file/layer environment |
| `secretsprovider` | literal project_key; required |
| `values` | scope-to-entry map; required object |
| `values.{scope}` | key-to-value map; each scope must be an object; omitted global normalized to {} |
| `values.{scope}.{KEY}` | string \| number \| boolean \| null \| secure object; null accepted by parser and removal during later merge; scalar/secure accepted |
| `values.{scope}.{KEY}.secure` | nonempty string; required for object-valued stored entry; ciphertext format is interpreted elsewhere |


`version: 1`, `secretsprovider: project_key`, and an object `values` are required. Each scope is an object. Scope names match `^[a-z0-9][a-z0-9._-]*$`; keys match `^[A-Z_][A-Z0-9_]*$`. Missing `values.global` becomes an empty object. The environment falls back to the selected layer; an example containing `environment: default` does not establish a universal default. Secure values require a nonempty `secure` string; valid shape alone does not prove decryption or key availability.

This version accepts YAML null as a removal marker.

The parser selects recognized fields; this is not a closed JSON-schema promise. The legacy `hack.env.json` schema describes a different file format.

## Branch registry

`.hack/hack.branches.json` records CLI-managed branch metadata, not live container ownership. Use branch commands rather than hand-editing runtime directories.

| Field | Type | Schema requirement | Constraints |
| --- | --- | --- | --- |
| `$schema` | `string` | Optional | `{}` |
| `version` | `integer` | Required | `{"const":1}` |
| `branches` | `array` | Required | `{}` |
| `branches[].name` | `string` | Required | `{"minLength":1}` |
| `branches[].slug` | `string` | Required | `{"pattern":"^[a-z0-9][a-z0-9-]*$","minLength":1}` |
| `branches[].note` | `string` | Optional | `{}` |
| `branches[].created_at` | `string` | Optional | `{"format":"date-time"}` |
| `branches[].last_used_at` | `string` | Optional | `{"format":"date-time"}` |


`name` is the human/Git branch name; `slug` is its runtime-safe identifier. `note` is an annotation. Usage updates fill a missing `created_at` and refresh `last_used_at`; neither timestamp proves a running instance or permits deleting data. A missing registry starts empty. Invalid JSON is reported. The parser drops invalid entries and narrows recognized fields, so it does not enforce every schema pattern/date format/unknown-key constraint.
