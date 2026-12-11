# Machine-readable output

Newer `--json` outputs use one success envelope:

```json
{"ok":true,"data":{"schema":"hack.version.v1","version":"5.0.0"}}
```

The stable schema identifier belongs inside `data`. A payload schema changes
when its incompatible contract changes. Consumers unwrap `data` and validate
its schema before using it. Human diagnostics go to stderr.
The envelope has exactly two top-level keys; additional metadata belongs inside
the schema-tagged payload, not alongside `ok` and `data`.

Failures use a stable error code and a nonzero exit status:

```json
{"ok":false,"error":{"code":"E_USAGE","message":"Use a supported option combination."}}
```

Errors may carry `error.detail`. A refused administrator plan uses
`E_PLAN_REFUSED` (exit 1); an incomplete plan uses `E_PLAN_INCOMPLETE` (exit 3).
Both retain the partial plan, including its schema, at `error.detail.plan`.
If `hack down --service <name> --json` fails after Docker confirms some replica
stops, `E_COMPOSE_FAILED` includes their IDs in `error.detail.stoppedContainerIds`
and the receipt time in `error.detail.stoppedAt`. When inspect identified the
execution before Stop, `error.detail.stoppedContainers` pairs the confirmed ID
with its `startedAt`. Successful service stops include those fields in `data`.
When a native `hack up` fails because a service's own process exited during
startup, `E_SERVICE_EXITED` (exit 1) sets `error.detail.reason` to
`service_exited`, lists `error.detail.services` as `{name, exitCode}` with the
startup failure first, adds `error.detail.alsoFailed` for other failed services
without an exit code, and keeps the runtime's own code in
`error.detail.nativeCode` when it reported one.
When a native detached build fails, `error.detail.stage` is `build`,
`error.detail.service` names the first service on the failed build, and
`error.detail.failedServices` lists the services sharing that build. A sibling
build cancelled after the failure is excluded. For example:

```json
{"stage":"build","service":"api","failedServices":["api","worker"]}
```

The failure message includes the private owner stderr file’s path when Hack
can save it. Only the path appears in the envelope. The next native `up` or
`down` for the project removes the diagnostic directory. Pool, build, image and
service progress goes to stderr.

Unknown/offline state in an observation is still a successful observation;
it is not a claim that the runtime is healthy.

The version, Activity, observe-only project/status and admin-plan outputs
follow this rule. Plain `projects --json` and other older legacy outputs keep
their shapes. A consumer must not use the new observe-only parser for a plain projects
result. Streaming interfaces remain NDJSON and have their own event contracts.

![JSON command boundary](./machine-readable-output.svg)

## Output from what Hack runs

With Hack's own `--json`, stdout carries only Hack's result: one JSON value,
or, with `--progress`, only NDJSON lines ending in the envelope. Everything
Hack runs for the command writes to stderr instead, on both backends:
lifecycle hooks (`before`, `after` and down phases, both their stdout and their
stderr), host commands, the Compose client's own output, and the unsupported
remote lifecycle dispatch (`--target remote`). This holds for every command in the inventory
below, including `up`, `restart`, `down` and `run --detach`. Read stderr for
that output; never parse it from stdout. One exception: `run --detach` captures
the Compose client's output for its own result, so that output appears on
neither stream.

A `--json` that belongs to a child command, as in `hack run web tool --json`,
is the child's: Hack passes its output through unchanged.

For Compose-file projects, `hack up <service> --json` uses `data.action`,
`project`, `branch`, `composeProject`, `services`, and `durationMs` on both
backends. `services` contains the `started`, `completed`, `stopped`, and
`failed` arrays. Native returns this result after its selected services meet
their startup goals.

If Ctrl-C interrupts an append to a running native project, the launcher waits
for the owner's rollback reply within the selected services' stop budget.
Confirmed cancellation exits 130 with `E_CANCELLED` in JSON. If the append
committed, the wait expires, or a second Ctrl-C ends the wait, the command exits
1 with `E_NATIVE_START_OUTCOME_UNKNOWN`.

## Command inventory

This inventory includes every canonical command exposing `--json`, including
retained unsupported command groups. Aliases have the same contract as their
canonical command. “Legacy” records the existing output; it does not recommend
that shape for a new interface. Backend-dependent entries need their existing
command-specific parser. Do not infer a success shape from an error envelope.

Regenerate with `bun scripts/generate-machine-output-reference.ts`. Tests compare
the inventory to the command definitions and exercise every command's shared
usage-error boundary without entering its handler. Every listed command that can
succeed without a runtime, engine or project is also run for real and checked
against its row; legacy objects there pin their top-level keys. The remaining
success behavior stays covered by command-specific suites.

<!-- json-inventory:start -->
| Canonical command / variant | Success shape |
|---|---|
| `hack activity --json` | Envelope; versioned `data.schema`: `hack.activity.v1` |
| `hack autostart add --json` | Envelope; versioned `data.schema`: `hack.autostart.v1` |
| `hack autostart list --json` | Envelope; versioned `data.schema`: `hack.autostart.v1` |
| `hack autostart pause --json` | Envelope; versioned `data.schema`: `hack.autostart.v1` |
| `hack autostart remove --json` | Envelope; versioned `data.schema`: `hack.autostart.v1` |
| `hack autostart resume --json` | Envelope; versioned `data.schema`: `hack.autostart.v1` |
| `hack autostart run --json` | Envelope; versioned `data.schema`: `hack.autostart.v1` |
| `hack commands cancel --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack commands read --json` | NDJSON events / terminal event, not a single envelope |
| `hack commands show --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack config adopt --json` | Legacy bare object (no `data` envelope) |
| `hack config apply --json` | Envelope; versioned `data.schema`: `hack.config.v1` |
| `hack config get --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack config import --json` | Legacy bare object (no `data` envelope) |
| `hack config plan --json` | Native compiler protocol object (`transport_version`, `ok`, result / diagnostics) |
| `hack config set --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack config show --json` | Envelope; versioned `data.schema`: `hack.config.v1` |
| `hack config validate --json` | Envelope with `data.schema: hack.config.v1` for a Compose patch on stdin with `--stdin`. Otherwise a file validation object with `transport_version` |
| `hack daemon install --json` | Envelope; versioned `data.schema`: `hack.daemon-install.v1` |
| `hack daemon restart --json` | Envelope; versioned `data.schema`: `hack.daemon-restart.v1` |
| `hack daemon start --json` | Envelope; versioned `data.schema`: `hack.daemon-start.v1` |
| `hack daemon status --json` | Legacy bare object (no `data` envelope) |
| `hack daemon stop --json` | Envelope; versioned `data.schema`: `hack.daemon-stop.v1` |
| `hack data cleanup --json` | Envelope; versioned `data.schema`: `hack.data-cleanup.v1` |
| `hack data export --json` | Envelope; versioned `data.schema`: `hack.data-export.v1` |
| `hack data import --json` | Envelope; versioned `data.schema`: `hack.data-import.v1` |
| `hack desktop --json` | Envelope; versioned `data.schema`: `hack.desktop.v1` |
| `hack dispatch logs --json` | Legacy bare object (no `data` envelope) |
| `hack dispatch run --json` | Legacy bare object (no `data` envelope) |
| `hack dispatch status --json` | Legacy bare object (no `data` envelope) |
| `hack doctor --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack down --json` | Backend-dependent: envelope or legacy bare object |
| `hack env apply --json` | Legacy bare object (no `data` envelope) |
| `hack env backend status --json` | Legacy bare object (no `data` envelope) |
| `hack env backend use --json` | Legacy bare object (no `data` envelope) |
| `hack env explain --json` | Legacy bare object (no `data` envelope) |
| `hack env fix-perms --json` | Legacy bare object (no `data` envelope) |
| `hack env hydrate --json` | Legacy bare object (no `data` envelope) |
| `hack env list --json` | Legacy bare object (no `data` envelope) |
| `hack env migrate --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack env overlay add --json` | Envelope; versioned `data.schema`: `hack.env-overlays.v1` |
| `hack env overlay list --json` | Envelope; versioned `data.schema`: `hack.env-overlays.v1` |
| `hack env protect --json` | Legacy bare object (no `data` envelope) |
| `hack exec --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack exec-sessions --json` | Legacy bare object (no `data` envelope) |
| `hack files cat --json` | Envelope; versioned `data.schema`: `hack.files.v1` |
| `hack files ls --json` | Envelope; versioned `data.schema`: `hack.files.v1` |
| `hack global dns preview --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack global install --plan --json` | Envelope; versioned `data.schema`: `hack.global-admin-plan.v1` |
| `hack global status --json` | Legacy bare object (no `data` envelope) |
| `hack global trust --plan --json` | Envelope; versioned `data.schema`: `hack.global-admin-plan.v1` |
| `hack global up --json` | Envelope; versioned `data.schema`: `hack.global-up.v1` |
| `hack host ps --json` | Legacy bare object (no `data` envelope) |
| `hack logs --json` | NDJSON logs; finite native modes may return a legacy snapshot object |
| `hack native disk-usage --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack native prepare-share --json` | Envelope; versioned `data.schema`: `hack.native.prepare-share.v1` |
| `hack native recover --json` | Native runtime result passed through unchanged, with no `data` envelope (setup: `status`, `builder`, `files`, `probe`; recover: the runtime status, such as `phase`) |
| `hack native setup --json` | Native runtime result passed through unchanged, with no `data` envelope (setup: `status`, `builder`, `files`, `probe`; recover: the runtime status, such as `phase`) |
| `hack native temp-aliases --json` | Legacy bare object (no `data` envelope) |
| `hack node add --json` | Legacy bare object (no `data` envelope) |
| `hack node devcontainer attach --json` | Legacy bare object (no `data` envelope) |
| `hack node devcontainer down --json` | Legacy bare object (no `data` envelope) |
| `hack node devcontainer up --json` | Legacy bare object (no `data` envelope) |
| `hack node init --json` | Legacy bare object (no `data` envelope) |
| `hack node list --json` | Legacy bare object (no `data` envelope) |
| `hack node pair --json` | Legacy bare object (no `data` envelope) |
| `hack node pair approve --json` | Legacy bare object (no `data` envelope) |
| `hack node pair cancel --json` | Legacy bare object (no `data` envelope) |
| `hack node pair complete --json` | Legacy bare object (no `data` envelope) |
| `hack node pair fulfill --json` | Legacy bare object (no `data` envelope) |
| `hack node pair list --json` | Legacy bare object (no `data` envelope) |
| `hack node pair request --json` | Legacy bare object (no `data` envelope) |
| `hack node pair start --json` | Legacy bare object (no `data` envelope) |
| `hack node pair walkthrough --json` | Legacy bare object (no `data` envelope) |
| `hack node provider railway bootstrap --json` | Legacy bare object (no `data` envelope) |
| `hack node remove --json` | Legacy bare object (no `data` envelope) |
| `hack node routes repair --json` | Legacy bare object (no `data` envelope) |
| `hack node routes status --json` | Legacy bare object (no `data` envelope) |
| `hack node ssh setup --json` | Legacy bare object (no `data` envelope) |
| `hack node status --json` | Legacy bare object (no `data` envelope) |
| `hack node use --json` | Legacy bare object (no `data` envelope) |
| `hack node workspace attach --json` | Legacy bare object (no `data` envelope) |
| `hack node workspace list --json` | Legacy bare object (no `data` envelope) |
| `hack node workspace remove --json` | Legacy bare object (no `data` envelope) |
| `hack node workspace resolve --json` | Legacy bare object (no `data` envelope) |
| `hack open --json` | Legacy bare object (no `data` envelope) |
| `hack project owner show --json` | Legacy bare object (no `data` envelope) |
| `hack project target --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack project task inspect --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack project task list --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack projects --json` | Legacy bare object (no `data` envelope) |
| `hack projects prune --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack ps --json` | Backend-dependent: envelope or legacy bare object |
| `hack pull --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack resources list --json` | Envelope; versioned `data.schema`: `hack.resources.v1` |
| `hack resources remove --json` | Envelope; versioned `data.schema`: `hack.resource-remove.v1` |
| `hack restart --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack run --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack service add --json` | Envelope; versioned `data.schema`: `hack.service-add.v1` |
| `hack session capture --json` | NDJSON events / terminal event, not a single envelope |
| `hack session panes --json` | NDJSON events / terminal event, not a single envelope |
| `hack session tail --json` | NDJSON events / terminal event, not a single envelope |
| `hack setup migrate --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack setup sync --json` | Retired: usage-error envelope, no success payload |
| `hack status --json` | Backend-dependent: envelope or legacy bare object |
| `hack up --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack update --json` | Legacy result (`ok` plus fields, no `data`; error may be a string) |
| `hack upgrade apply --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack upgrade check --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack upgrade review --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack upgrade rollback --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack upgrade snapshot --json` | Envelope (`ok`, `data` / `error`); legacy payload has no required schema |
| `hack usage --json` | Legacy bare object (no `data` envelope) |
| `hack version --json` | Envelope; versioned `data.schema`: `hack.version.v1` |
| `hack projects --json --observe` | Envelope; `data.schema: hack.projects.observe.v1` |
| `hack global status --json --observe` | Envelope; `data.schema: hack.global-status.observe.v1` |
| `hack usage --json --by-service` | Envelope; `data.schema: hack.usage.by-service.v1` |
| `hack update --json --check --observe` | Envelope; `data.schema: hack.update-check.v1` |
| `hack doctor --json --machine` | Envelope; `data.schema: hack.doctor.machine.v1` |
<!-- json-inventory:end -->

### Native resource inventory coverage

`hack resources list --json` sets `data.nativeComplete` to false when
native run discovery, owner attribution, or observation is incomplete.
`data.nativeIssues` lists human-readable reasons. An unattributed volume
has an empty `owners` array.

### Resource removal refusals

`hack resources remove --json` reports a machine-readable `error.detail.reason`
for safety refusals. `confirmation_required` accompanies `E_INTERACTIVE_REQUIRED`.
The remaining reasons below accompany `E_PLAN_REFUSED`. Invalid selectors and
combining `--dry-run` with `--confirm` return `E_USAGE`.

| Reason | Meaning |
| --- | --- |
| `engine_context_unknown`, `engine_unknown`, `engine_changed` | Docker context or engine identity could not be pinned, verified, or stayed inconsistent. |
| `receipt_mismatch` | The resource is absent or does not match a Hack launch receipt on this engine. |
| `container_active`, `project_not_down` | The container or its Compose project has an active or unverified container state. |
| `volume_references_unknown`, `volume_referenced` | Container references could not be checked, or a container references the volume. |
| `checkout_present`, `checkout_unknown` | A launch checkout exists or its absence cannot be verified. |
| `registry_reference`, `run_reference` | A registered checkout or a runtime or lifecycle entry still refers to the Compose project. |
| `registry_unknown`, `state_unknown`, `history_unknown` | The registry, checkout state, or launch history could not be verified. |
| `confirmation_stale`, `resource_changed` | The preview token or final identity check no longer matches. |
| `engine_refused` | Docker declined the non-forced removal. |


## Compose Config patches

`hack config show --json [--path <checkout>] [--branch <branch>] [--env <overlay>]`
reads one Compose checkout and overlay without starting a runtime. Omit
`--env` to use the configured default. Use `--env default` for base layers.
A branch name matching a linked worktree selects that checkout. A branch
instance without its own worktree resolves against the requested checkout.
The `checkout` field reports the canonical path, including when `--path` names
a symlink. Selecting the same checkout through a symlink gives the same layer
revisions. A credential-shaped branch is displayed as `[redacted]`. Credential-bearing
components of the checkout and layer file paths use the same marker. Branch
selection and layer revisions still use the original values.

The payload contains `project`, `services`, `env`, `layers`, `issues` and
`state` (`ready`, `invalid` or `missing`). Every layer has an `id`, path,
kind, ownership, writability and a revision. The base files use IDs `1`
through `6`. Named env overlays use IDs such as `3:qa`, `4:qa` and
`5:qa`. Route `from` and env `winning` fields reference those IDs.
Env rows identify the stored scope. To resolve a service, use layers in
the reported order and apply global before the service within each layer.
Explicit unsets remove earlier values. The host scope applies only to host
commands. Secure entries are emitted as markers. Config also masks JWTs,
personal access tokens, and recognized cloud access key IDs in values, even
under names such as `SESSION`. Source can be redacted
or withheld. A YAML layer with a recognized credential in a node tag or tag
directive returns `source: null`. Use the Env layers grid or the existing
env writer to edit env values.

The default overlay uses the same names as `--env`. Use `default` to select
base layers. `default_overlay` reports the resolved project default, including
legacy keys, independently of the selected `overlay`. It is `"default"` for
base layers and `"[redacted]"` when the authored value contains credentials.
A missing checkout or malformed project settings report `null`. A failure
to read the file returns an `E_PERMISSION` error envelope.
When an existing env layer or legacy dotenv filename was derived from a private
setting, move or rename that file before replacing the setting in Config.
If a legacy encrypted store could still supply the overlay, migrate the env
before replacing the setting.
During implicit migration, affected private overlays use `3:[redacted]` or
`5:[redacted]` in `changed`. Migration diagnostics redact known private overlay
names.
Config honors the env migration journal for the selected checkout and any
inherited layers. On the first env write to a project
with a legacy contract, apply migrates that contract through the same
path as `hack env add`. Validation checks the patch against declared legacy
dotenv inputs and project settings without decrypting the legacy store. Apply
checks the complete migration and records the patch's file revisions in the
migration journal so rollback can restore the original files and remove newly
created layers.

Pass the same checkout and overlay flags to `config validate --json --stdin` and
`config apply --json`. Omit `--file`, `--profile` and `--domain` when validating
a patch. Read revisions from a fresh `show` and send the patch on stdin.
Without `--stdin`, `config validate` checks the on-disk configuration and never
reads stdin, so an inherited open stdin cannot make it wait.
Each revision identifies the resolved checkout, layer file and its
contents or absence. The minimum base includes every edited layer. Additional
revisions can protect inputs the client used to prepare the patch.

```json
{
  "base": { "1": "<revision from config show>" },
  "changes": [
    { "layer": "1", "kind": "project", "path": "internal.dns", "value": true }
  ]
}
```

Changes can set a project field, a simple route (`service`, `sites`,
`port`), a service field (`service`, `field`, `value`), an env entry
(`scope`, `key`, `value`, optional `secret`), or replace editable
`source` (`text`). Use a null env value to unset the entry through the
same writer as `hack env unset`. Secrets submitted by clients must use
`secret: true` and travel on stdin.

Validation returns `valid`, `issues` and safe source `previews`. An issue
has a layer ID, path segments, a one-based line when available, a code and
message. Apply rejects invalid changes and returns `E_CONFLICT` for a stale
revision or `E_LAYER_READ_ONLY` for an inherited or generated layer.
Files are committed individually. If a later write fails after an earlier
one committed, `error.detail.changed` identifies the committed layers.
Reload before retrying. A successful apply reports changed layers and
whether to offer a restart. The caller starts or restarts services separately.

## Additive fields

Additive fields keep a command's row and shape above; consumers ignore keys they do not know.

- Compose `hack ps --json`: each `items[]` entry is a Compose `ps` object. An entry whose image
  architecture differs from the engine's adds `emulated: true`; the key is absent when the
  architectures match or Docker could not report them.
- `hack doctor --json`: the `emulated services`, `polling watchers`, `shared volume
  architectures` and `dev image tags` checks add a `devPerformance` object with a `kind`, the
  services, project-relative files and lines, and architectures. `hack doctor --fix --only
  'polling watchers' --json` adds `data.fix` with `id`, `applied`, `changed`, `confirmed`,
  `removed` and `diff`.
- Compose `hack down --json`: when the overall down cap ends `docker compose down`
  (exit `124`), `error.message` explains the cap and `error.detail` adds `timedOut: true`
  and `capMs`.
