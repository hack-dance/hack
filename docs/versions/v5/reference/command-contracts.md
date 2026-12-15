# Command and output contracts

This page adds JSON shapes, exit rules and record formats to the
[generated command reference](../../reference/cli.md), which lists every command,
flag and default. Where they differ, the generated reference wins. Command
registration does not establish backend admission: the native preview accepts a
narrower set (see [native limits](#native-support-limits)).

Retired hosted account/team/Tickets commands, retired agent instruction commands
(`hack setup sync`, `hack agent prime`) and the unsupported remote, gateway, node
and dispatch commands are not covered. See [Agent integrations](../integrations.md).


## Global flags and parsing

Every leaf accepts `--no-interactive`, `--help, -h`, and `--version, -v`. The first also has `HACK_NO_INTERACTIVE=1`; it applies documented defaults or refuses required interaction. Help/version return early with status 0. These are the only inherited flags: parent options are not inherited. Omitted booleans parse false; omitted strings/numbers parse undefined. Handler/config fallbacks are separate. A nonboolean OptionSpec defaultValue supplies a value when the flag is present without its value; it is not an unconditional omitted-flag default.

## Ownership inspection

`project owner show` searches from cwd or `--path`, or selects a registered `--project`; do not combine path/project. Missing project and config parse failures refuse. JSON success is a bare object and exits 0:

| Field | Type and meaning |
| --- | --- |
| `project_root` | string; resolved root |
| `project_slug` | string or null; sanitized configured name, null if blank |
| `ownership.mode` | local/shared |
| `ownership.owner_type` | user/team/organization |
| `ownership.owner_id` | string or null |
| `ownership.managed_by` | local/broker |

Defaults are local/user/null/local. These are retained local metadata, not hosted team/broker support. No owner mutation leaf exists here.

## Env backend strategy

Status reads effective settings for cwd's project when found, global settings otherwise. It takes no project/path/env selectors. Use writes **global** settings and rereads global settings. It does not migrate YAML project-key values or establish cloud-provider qualification.

Backend is required: exactly `keychain`, `encrypted_file` or `cloud`. Provider accepts exactly `aws|gcp|azure|vault` and is required for cloud even if a provider was previously configured. Invalid nonempty backend/provider is a usage error. Inputs are trimmed; empty optional paths/project/prefix are omitted. Store/key paths apply only to encrypted_file; cloud project/prefix apply only with cloud/provider. Omitted settings are retained. Provision-key defaults false and applies only to encrypted_file.

Fresh schema defaults: keychain, allow_env_auth_refs true, store_plaintext_in_backend false; file path `~/.hack/secrets.enc.json`, key path `~/.hack/secrets-file.key`; cloud prefix `hack`, provider/project unspecified. These are config defaults, not flag defaults reapplied on every use. The key environment variable name is `HACK_SECRETS_FILE_KEY`. Providers describe retained compatibility strategies, not qualified cloud onboarding.

Both JSON successes are bare objects and return 0:

| Field | status | use |
| --- | --- | --- |
| `backend` | selected enum | selected enum |
| `allow_env_auth_refs` | boolean | boolean |
| `store_plaintext_in_backend` | boolean | boolean |
| `encrypted_file` | object: string path/keyPath | same |
| `encrypted_file_key_env` | string variable name | same |
| `cloud` | object: optional provider/project strings, string secretPrefix; undefined properties omitted | same |
| `status` | object below | absent |
| `encrypted_file_key_provisioned` | absent | null or {keyPath:string, source:env/file/keychain/generated} |

Status has string storage_mode/trust_model/portability/plaintext_compatibility and classification. Classification has string trust_model/custody/portability and shared_state (local_only/plaintext_compatible/portable_bundle/broker_managed). These descriptive names do not grant remote/team features.

## JSON results and exits

The generated page's universal envelope claim is too broad. Decode by command and backend. The shared helper emits `{ok:true,data:T}` or `{ok:false,error:{code,message,detail?}}`; detail is unknown. Its mapper returns 0/1. Handlers can instead return child exit codes, bare objects, reports or JSON-lines.

Thrown usage errors with an explicit `--json` token become E_USAGE; other thrown errors preserve HackCliError codes or become E_UNEXPECTED, with exit 1. Returning 1 directly does not automatically create an error envelope. Unknown command or namespace paths may print help and exit 1. Help/version return early with status 0, including when JSON was requested. Valid JSON alone proves neither success nor readiness.

| Command | Output contract | Exit / open shape |
| --- | --- | --- |
| up/down/restart, retained Compose owner | shared envelope; data action (up/down/restart), project:string, branch:string/null, composeProject:string, services.{started,completed,stopped,failed}:sorted string arrays, durationMs:number; optional killTimeouts:{service:string,waitMs:number}[] on down/stop (services that waited out the stop grace period before SIGKILL; omitted when empty), cacheVolumesRemoved:string[] and cacheVolumesKept:{name:string,reason:string}[] | JSON up implies detach. Structured startup/lifecycle failures use error envelope. |
| ps, Compose | bare {project,branch,composeProject,items}; branch nullable; items parsed engine records | daemon-assisted JSON may be forwarded; engine rows are open. Compose failure can return child nonzero with stderr and no success object. |
| open | bare {url:string} | JSON reports URL; does not launch browser |
| projects/status | bare listing below | runtime_ok false is report data, not necessarily command failure |
| projects prune | shared envelope, preview/apply variants below | dry-run reports candidates; apply reports removals |
| project owner show | bare ownership object above | success 0 |
| env backend status/use | bare strategy objects above | success 0 |
| env list | bare modern-YAML or legacy report below | raw report may include values |
| env overlay list/add | shared envelope, data.schema hack.env-overlays.v1; project, overlays[] (list) or created plus committed_path_ignored/local_path_ignored (add) | names and paths only; add refuses an existing overlay with E_PATH_CONFLICT |
| data export | shared envelope, data.schema hack.data-export.v1; backup:string path, manifest (schema hack.data-backup.v1, see [Data backup](https://github.com/hack-dance/hack/blob/next/docs/reference/data-backup.md)) | Compose only; refuses running containers with E_PROJECT_RUNNING (detail.running), an existing target with E_PATH_CONFLICT, the native backend with E_NATIVE_PROJECT_UNSUPPORTED; a mount by another container during the copy (detail.mounts) or a volume replaced or changed during it (detail.reason volume_changed/source_changed) also refuses with E_PROJECT_RUNNING; an archive that does not match the source (archive_mismatch) with E_UNEXPECTED; a step past HACK_DATA_STEP_TIMEOUT_MS with E_DOCKER_UNAVAILABLE; a published backup whose parent fsync failed exits 1 with detail {published: true, durable: false}; names volumes by key only |
| data import | shared envelope, data.schema hack.data-import.v1; backup, backupId, sourceProject, sourceBranch, project, branch (Hack names, never the resolved Compose project), volumes[] (key, target created/empty/replaced-partial/verified-complete, outcome restored/verified, entries, excludedSockets, contentDigest; no Docker names), skipped[] (key, reason undeclared/external) | Compose only; an incomplete or altered backup refuses with E_BACKUP_INVALID, another source project or a changed volume name without a matching --from-project with E_USAGE, a target holding data, owned by something else, not a plain local volume, or replaced during the import with E_DATA_TARGET_CONFLICT (detail.conflicts), a concurrent import of the same project with E_LOCKED, running containers or a foreign mount with E_PROJECT_RUNNING, lost event coverage with E_DOCKER_UNAVAILABLE; a digest mismatch after restore exits 1 with E_UNEXPECTED |
| data cleanup | shared envelope, data.schema hack.data-cleanup.v1; nonce:string, label:string, listed:string[], removed:string[] (full container IDs), unconfirmed:string[] | --nonce is the 32-hex io.hack.data-backup.nonce value a data refusal named (E_USAGE otherwise); takes no --env: reads the run's cleanup record ($HACK_HOME/data-cleanup/<nonce>.json) and refuses with E_DATA_CLEANUP_RECORD, with no engine call, when it is missing, unreadable, for another project or instance, or resolves to another engine (endpoint digest); removes only containers whose label equals the nonce, by ID, removal confirmed, never a volume; a listed container it cannot read back or whose removal is unconfirmed exits 1 with E_UNEXPECTED and the same fields in detail; an empty listing is a no-op |
| env apply | forwards restart service --path repo with selected env/JSON flags | returns child restart output and exit code, not an env-list report; native subset limits still apply |
| env explain | bare value-free explanation below | inspect available/scope; no value |
| doctor | shared envelope with checks[], summary:string[], counts.{ok,warn,error}:numbers | can emit ok:true and exit 1 when checks contain errors |
| usage | bare projects[], total nullable, host[], host_total nullable, runtime_ok:boolean, runtime_error nullable; details adds containers[] | failures exit 1; optional error string. No samples exits 0 with warning:no_usage_samples. Watch uses the interactive redraw path even with JSON selected; do not treat watch as a JSON report stream. |
| global status | bare generated_at/caddy/logging/networks/summary (plus a retained `gateway` field that is not part of the contract) | exits 0 even if summary health false; use `--observe` for a read-only report |
| daemon status | bare report below | running returns 0; starting/stale/unavailable may return 1 |
| daemon start/stop/restart/install | shared envelope; data schema `hack.daemon-<command>.v1`, manager (systemd/launchd/none), action (none/started/restarted/reinstalled/stopped/installed), stale:boolean, stale_reasons (content/program-missing/version-mismatch), blocked (null/read-only/other-program/unknown-program/unmanaged/home-binding/inside-service/unproven-owner/rewrite-refused/service-pending/untrusted-unit), fallback (null/direct), cli_version, daemon.{running,pid,version,compatible} | failure is `E_DAEMON_SERVICE` with the same data as detail; access refusals `E_PERMISSION`; `start --foreground --json` is `E_USAGE`; exit codes unchanged |
| host ps | bare {generatedAt,snapshotAvailable,commands,lifecycle} | timestamp string, availability boolean; nested telemetry remains specialized |
| session panes/capture/tail | JSON-lines events below | no shared envelope |
| update | command-owned object with ok:boolean, string error on failure | error is not shared error.{code,message}; success varies by check/install outcome; exit follows ok |

For Compose `down --prune-caches`, detached volumes qualify only with their own
`hack.cache.disposable=true` label and the exact Compose project and volume
labels. The `.next` rule requires current mounts from the target checkout.

Config get has no JSON flag: non-string values serialize as JSON, strings print plainly. Daemon metrics prints retained metrics JSON without a JSON flag; nested internal transport data is not a supported general API. MCP serve speaks MCP; log-pipe formats a stream. Other leaves without JSON do not inherit it.

### Report details

Direct projects/status fields: generated_at, filter, include_global, include_unregistered, include_meta, runtime_ok, runtime_error, runtime_checked_at, runtime_last_ok_at, runtime_reset_at, runtime_reset_count, runtime_reset_summary, runtime_reset_changes, runtime_last_repair_at, runtime_repair_action, runtime_repair_outcome, runtime_next_step, projects[]. Optional detail_level:summary selects summary projection. Project records use summary/full projections with optional meta. Nullable recovery metadata is not liveness proof; nested engine/meta variants remain open.

Prune preview and apply are separate shapes. Apply includes runtimeOk/runtimeError, removedRegistryEntries[] (id/name/repoRoot/projectDir/reason), removedWorktreeRecords[] (id/name/path/reason), removedOrphanedProjects[] (project/workingDir/reason/containerCount), removedContainerCount. Preview includes dryRun:true, runtimeOk, registryCandidates[] (name/projectDir/reason), worktreeCandidates[] (name/path/reason), orphanedProjects[] and candidateContainerCount. A worktree record is listed when its path is gone and its project stays registered. It does not add runtimeError merely because apply has it. Orphan records are typed in the table below.

Doctor checks contain id/status/detail/durationMs; status is ok/warn/error. summary is string[]; counts are numbers. Additional diagnostics depend on version/check and remain specialized shapes.

With Hack's own `--json`, stdout is only Hack's result (one JSON value, or NDJSON lines ending in the envelope with `--progress`). Output from lifecycle hooks, host commands and the Compose client goes to stderr on both backends, so read it there and never parse it from stdout.

Daemon status fields: status, running, api_ok, api_reachable, api_compatible, version (what hackd's API reports, or null), cli_version, process_running, stale, stale_reason, issue, next_step, start_refusal (why `hack daemon start` would be refused, such as a home directory writable by others, with its fix; null when it would start or hackd is running), pid, socket_path, socket_exists, log_path, log_exists, launchd. Launchd is null or {installed,loaded,running,pid,exit_status,plist_path}. Unavailable/nullable observations must not be treated as proof of process absence or authority to signal a PID.

Env explain: key:string, available/secret:boolean, format:project_env_config_v1/legacy_env_contract; environment/effective_scope/source:string|null; requested_scope:string, target:host/compose, delivered_to/precedence:string[]. Managed YAML adds kind:plain/encrypted/external/null (how the winning entry is stored; null when the key is not available) and, for an external secret reference only, external:{provider:string, ref:string}, where ref is the stored reference text. It emits no value.

Env list: project and env_selection (requested/default/effective selections, overlay_path, overlay_exists). Every report adds key_state (ok, missing, unreadable, or not_checked for the legacy contract): whether the project env key can be read, never the key itself, and key_source: the file (kind, origin, path, relative_path) or variable NAME (kind, origin, name) that answered, none, null when a refused file cannot be named, or secret_store for the legacy contract. Modern reports add overlays[] (name, path, exists, local_path, local_exists, inherited_local_path, inherited_local_exists, default). Modern YAML adds format:project_env_config_v1, selected_scope, scopes, files, unknown_scopes, status/storage descriptions, vars[], missing_required. Legacy reports have storage/status, materialization and key projections. Rows in vars[] include key/required/source/services/resolved_from/storage plus has_value, scope and layer metadata. The value field is absent by default for every row, including plaintext entries; --plaintext-values (JSON only) adds it to plaintext rows and never to secret rows. Values and modern materialized contents appear only with explicit --show-values (--show-secrets alias) and interactive stdin/stdout; noninteractive reveal refuses. Otherwise modern reports include materialized_keys. Scope representation differs between modern and legacy formats. Legacy reports additionally contain warnings[] (kind/key/overlay_path/services/message). This prevents accidental output exposure, not reads by local processes: env get KEY is the named noninteractive plaintext read. CLI reports differ from MCP's narrower independently value-free keys projection. Nested modern/legacy variants remain versioned report shapes; application values are not new stable reference keys.

Env protect: without keys, JSON is {operation:inventory, entries:[]}; with keys it is {operation:protect, entries:[]}. Each entry names key, scope, filePath, environment (nullable) and local; no values or ciphertext are returned. Omitted --env covers this checkout's overlays. An unqualified key covers matching scopes; scope.KEY or --service narrows it. Files commit independently; successful retries leave already encrypted entries unchanged. This command requires YAML layers.

## Compose/Loki log records

Logs JSON is newline-delimited events, not an array or envelope. Finite snapshots and follow share vocabulary. Follow is default; no-follow requests finite output. Omitted tail falls back to 200. JSON conflicts with pretty; compose conflicts with explicit Loki selection (loki/services/query/since/until); follow with until refuses.

| Event field | Presence / type |
| --- | --- |
| type | required start/log/heartbeat/error/end |
| ts | required string; ISO generation time or log entry timestamp |
| backend | optional in declared type; builders include compose/loki |
| project/branch | optional strings, omitted without context |
| services | optional string[], start context when supplied |
| follow | optional boolean; start builder includes it |
| since/until | optional strings, start context when supplied |
| entry | optional LogJsonEntry; log includes it |
| message | optional string; error includes it |
| reason | optional string; end includes nonempty reason |

Compose ends with eof or exit:<code>. Loki finite snapshots can end without reason; handled query failure emits error/end(error), follow ends closed/error. Error can precede start. Heartbeat has a builder, but these emitters do not establish periodic delivery. End settles a stream, not a workload.

| Entry field | Type / meaning |
| --- | --- |
| source | required compose/loki |
| message/raw | required strings: parsed message/original line |
| stream | optional stdout/stderr, Compose |
| project/service/instance | optional strings from context/prefix/labels |
| labels | optional string-to-string map, Loki |
| timestamp | optional ISO string |
| timestamp_ns | optional nanosecond timestamp string, not number |
| level | optional debug/info/warn/error after normalization |
| fields | optional string-to-string map of application fields |

Optional fields are omitted, not declared nullable. Map keys are open application data. The TypeScript declaration is not a runtime-validated closed JSON schema. Global logs has no JSON option.

## Session JSON-lines

Panes/capture/tail are tmux inspection surfaces and default to JSON unless pretty is selected. Capture/tail default to active target and 200 lines. Tail defaults interval-ms to 500 and max-ms to 5000. JSON and pretty together refuse. Panes snapshots emit start, log per pane, end(snapshot); capture emits log per captured line and end(snapshot). Tail emits changes and a finite budget ends with timeout. Refusals can precede event creation.

All events have type start/log/error/end, ts:string (ISO), session:string. Pane logs add pane:{target:string,active:boolean,windowIndex:number,windowName:string,paneIndex:number,command:string,path:string|null}. Capture/tail events also have target:string, lines:number, follow:boolean, optional intervalMs/maxMs:number. Log adds line:string; error adds message:string; end may add reason:string. These are separate from project log entry/backend events.

## Native support limits

The native backend (powered by bundled Hack VMM on Apple Silicon macOS) is a preview available today through the separate `hack-next` v5 candidate channel (`v5.0.0-next.38`, where `"$HOME/.hack-next/bin/hack-next"` selects native on Apple Silicon unless overridden with `HACK_RUNTIME_BACKEND=compose` and uses Compose on Linux; published stable `v4.3.1` runs Compose only, and future stable v5 defaults remain conditional on qualification; see [Turn on the native engine](../install.md#turn-on-the-native-engine-preview), [Try native](../native/start.md)). A listed flag is not proof of native admission. Authored native projects need the native backend selected and a prepared native runtime and home. The authored frontend admits whole-project up (foreground, or detached with `-d`, `--detach` or `--json`), whole-project restart (foreground, or detached with `--json`), owner-mediated down and explicit bounded recovery (each plain or with `--json`), saved-run ps, finite service logs with no-follow, noninteractive service exec and one-off run at source level. Restart refuses `--detach`; up and restart refuse service subsets. A detached up of an authored project that is already running and ready exits 0 with the same already-running result as a Compose-file project (JSON `data.alreadyRunning: true`); with `--env` or `--profile` it needs the selection the run started with, and a different or unrecorded selection refuses with `E_STARTUP_INCOMPLETE`. After a completed `down --recover`, ps reports `not_started` and exits 0. Refusals use two codes: a command form no native project accepts is `E_USAGE`, and a well-formed command authored projects do not support yet is `E_NATIVE_PROJECT_UNSUPPORTED`; the authored-command reference lists both per command. Source, storage, routing, network and lifecycle admission is bounded by [Native authored commands](../../reference/native-authored-commands.md). This is preview support, not Compose parity.

Authored native down and down --recover JSON use the shared envelope and the up/down/restart data fields above, with action:down and one more field, outcome: stopped/recovered/start_retired/lease_released/nothing_retained. services.stopped lists the services of the run the command ended (stopped, recovered) and is empty otherwise; started, completed and failed are always empty and the cache-volume fields never appear. Optional killTimeouts lists services that waited out their shutdown grace period before SIGKILL (omitted when empty). Every outcome exits 0: a project that was never started, or is already stopped, reports nothing_retained. A stop that fails or cannot be confirmed prints the error envelope and exits 1. On macOS an `E_NATIVE_PROJECT_UNSUPPORTED` refusal of a command form names the flag or form that is not supported; [Native authored commands](../../reference/native-authored-commands.md) lists which commands take `--json`.

Authored native ps JSON uses the shared envelope: data.backend:native, status:runtime_not_set_up/not_started/pending/runtime_not_running/observed, run/phase:string|null, items[]. Authored items have service/container/state:string, health:string|null, exitCode:number|null. The separate legacy native projection has statuses runtime_not_set_up/not_started/runtime_not_running/observed/owner_unconfirmed/runtime_degraded (runtime_not_set_up: `hack native setup` has not run for this Hack home; ps exits 0 and says to run it) and item fields service:string, container:string|null, phase/state:string, health:string|null, exitCode:number|null. Fresh observations supply health/state; saved readiness/phase is historical. Ownership uncertainty can refuse.

The legacy native graph logs path returns bare {backend:native,run,service,container,stdout,stderr,truncated}; strings except truncated:boolean (container reflects selected owned row). Authored finite logs uses the same top-level names with container:string; neither should be parsed as Compose/Loki events. Authored service grammar is [A-Za-z0-9_.-]{1,128}, and tail is an integer 1–1000, default 200. Only bounded service/no-follow/tail/JSON selection is admitted; profiles, explicit backend overrides, service lists, query/time filters and pretty refuse. The retained legacy native Compose frontend has narrower admissions than authored native: do not borrow authored run/restart support.

### Native custom-domain DNS

The source hint v5.hack.gy is an example suffix, not a fixed literal. Omission uses configured **custom** global default_domain; an unset/built-in default does not silently claim hack.local/hack/hack.gy.

All three `hack global dns` leaves require the native backend selected on macOS. Preview performs inspection, not host writes. Custom preview JSON: {ok:true,data:{domain,status,dnsmasqPath,resolverPath,receiptPath,address,activation}}. Fields are strings except activation:string[]; status available/active describes disk/receipt state, not live DNS proof.

Explicit hack.local preview returns a route report with dnsmasqPath/resolverPath/receiptPath:string, receiptState nullable, status current/repairable/refused. Current adds relayPort and optional command; repairable adds oldLine/newLine/resolverAction/relayPort/command; refused adds reason/detail and optional command. Preview can exit 0 with refused data.status.

Activate has no JSON and refuses hack.local, which uses doctor repair. Making a new custom claim requires interactive confirmation/admin authorization and unchanged inspected inputs; an already active claim is verified. Deactivate has no JSON: it removes only an owned custom claim and verifies fallback resolution, or explicitly rolls back hack.local repair. Changed/unproven inputs refuse. There is no yes/force bypass flag.

### Other report details

Config validate/plan print candidate reports directly, with transport_version/ok and diagnostics or success projections. Transport failure is {transport_version:1,ok:false,error:{code,message}}. Import dry-run and adopt preview print complete/fields reports; completed adoption has its own operation report. These evolving CLI projections do not publish internal compiler transport, plan, journal or guest DTOs.

Listing can add filter_redacted:true. Doctor adds check-dependent supersededRoots/hackLocalRoute/envKey diagnostics; nested variants remain specialized.

Sensitive env-get failures use fixed stderr-only text and status 1, even if unsupported JSON was supplied. This does not add a JSON option.

## Stable shared error codes

`--json` failures use `{ok:false,error:{code,message,detail?}}` with a code from one fixed registry; optional `error.detail` is unknown. Direct-return failures need not use this envelope. The [error-code reference](../../../plugins/hack/skills/hack-diagnose/references/error-codes.md) shipped with the `hack` plugin gives each code's meaning and the first read-only step. Common codes: `E_DOCKER_UNAVAILABLE`, `E_GLOBAL_NOT_READY`, `E_CONFIG_INVALID`, `E_PROJECT_NOT_FOUND`, `E_SERVICE_NOT_FOUND`, `E_COMPOSE_FAILED`, `E_STARTUP_INCOMPLETE`, `E_STARTUP_TIMEOUT`, `E_LIFECYCLE_FAILED`, `E_RECOVERY_REQUIRED`, `E_NATIVE_PROJECT_UNSUPPORTED`, `E_NATIVE_SETUP_REQUIRED`, `E_PERMISSION`, `E_INTERACTIVE_REQUIRED`, `E_USAGE` and `E_UNEXPECTED`.

Update success fields include ok:true, current/latest:string, updateAvailable/installed:boolean, target:{platform:string,arch:string}, binaryPath/assetsDir:string and an optional mutagen provisioning report. Handled failure is {ok:false,error:string}.

DNS relay-report fields: relayPort:number; oldLine/newLine/command/detail:string; resolverAction:keep/create; receiptState is null or the retained repair receipt state. Custom address is a string. Report paths/lines are descriptive and do not grant ownership or repair authority.

## Prune preview field types

The preview uses the shared success envelope. Its data object is:

| Field | Type / meaning |
| --- | --- |
| dryRun | literal true |
| runtimeOk | boolean; whether runtime inventory succeeded |
| registryCandidates | array of {name:string, projectDir:string, reason:string} |
| worktreeCandidates | array of {name:string, path:string, reason:"missing worktree path"} |
| orphanedProjects | array of {project:string, workingDir:string|null, reason:string, containerIds:readonly string[]} |
| candidateContainerCount | number; sum of orphan container IDs |

Preview omits runtimeError. A successful envelope describes a completed preview, not a guarantee that the runtime is healthy. Apply has the distinct removal fields already listed above. Neither form is permission to delete resources.
