# Experimental authored configuration with the native runtime

An explicit `HACK_RUNTIME_BACKEND=native` selection delegates an authored
`.hack/hack.project.json` project to the separate native foreground owner. The
supported commands include whole-project `up` and `restart` in the foreground or background,
owner-mediated `down` and explicit stored-generation `down --recover`, saved-run
`ps`, live service `logs --follow`, finite `logs --no-follow`, terminal or finite service `exec` and one-off
service `run` on macOS with an absolute `HACK_NATIVE_BINARY` and private canonical
`HACK_NATIVE_HOME`. It requires
the caller's separately prepared native home and matching runtime binary. `up` and
the start half of `restart` start that home's VM when it is not running (see
[the VM for a start](#the-vm-for-a-start)); every other command needs it running.
It does not install or select a runtime automatically. Hack defaults to the
[Compose command owner](native-compose-commands.md). The native preview's
`hack-next` launcher selects native by default on Apple Silicon macOS.

A service's `image` is a `name:tag`, a name with a registry host, a
`repository@sha256:manifest-digest` or an immutable `sha256:` image **content ID**.
The bounded native consumer still runs content IDs only and pulls nothing. `up`
resolves every other reference to its content ID before the plan stage, with the
[`runtime ensure-image`](../guides/native-candidate.md#registry-image-acquisition-without-docker)
request a Compose-format start makes, and hands the result to the planner as image
pins (see [Image references](#image-references)). The native planner
(`graph native plan` and `frontend-plan`) still refuses a reference that no pin
resolves with the closed `native_graph_admission` code; `up` no longer reaches that
refusal for an image, because it names the image and the cause first. `config
validate` with the native engine selected accepts the same four forms and refuses
any other by service and reference; without the native engine, validation stays
backend-neutral.

```sh
HACK_RUNTIME_BACKEND=native \
HACK_NATIVE_BINARY=/absolute/candidate/hack-native \
HACK_NATIVE_HOME=/absolute/private/candidate-home \
./dist/hack --path /absolute/project up
```

The native planner admits image workloads, exec readiness, initializer jobs
and dependencies with the ordinary project network and outbound mode. It also
admits one read-only project source mount per selected workload, using the existing
`host-mounted` source mode and root `.`. The provider pool must already contain
the exact explicitly approved unfiltered live project share. That existing
virtiofs share grants the guest writable access to the whole tree; only the
individual workload bind is read-only. This command does not enroll the share or
change pool mounts. Host edits remain visible. A selected
directory allows descendant edits; a selected regular file allows in-place edits
but refuses replacement of its inode. Selected path/ancestor aliases, identity
or permission changes refuse, while exact owned shutdown remains possible after
the host source is moved or deleted and preserves host data.

Writable source mounts, source acquisition and file inputs
remain outside this bounded frontend. Routing is limited to one HTTP route on the
project hostname, published through native HTTPS for a project without hooks; every
other routed project refuses. The existing
closed two-owned-bridge graph capability keeps its separate receipt and refuses
source/storage intersections. Finite typed host lifecycle hooks use the supervised
frontend owner described below. Unsupported intent must
refuse before managed value resolution and provider work. Early typed input
capability refusals retain `E_NATIVE_PROJECT_UNSUPPORTED` without exposing
compiler diagnostics or creating native source/start/run authority. `--detach` for
`restart`, service subsets and unsupported lifecycle operations except
owner-mediated `down` refuse before input acquisition. `--branch` supplies an explicit native namespace; its omission uses
the canonical project namespace without inferring a Git branch. Profile and env
selection keep their compiler contracts. `--env base` bypasses inherited overlays
with an explicit base selection; omitting `--env` retains the authored/local default.

The separate persistent-storage capability requires the runtime's pinned sibling
witness tool and retains its own ownership and recovery checks. It cannot be combined
with the supervised host-process capability below.

## Support matrix

Every slice requires macOS; any other host refuses before input acquisition. Each
row lists the admitted form and the requests that refuse before managed value
resolution, compiler work or provider contact. A refusal names no option value,
path or project detail. The two refusal columns are separate, stable contracts:

- `E_NATIVE_PROJECT_UNSUPPORTED`: a well-formed command that authored projects do
  not support yet. Authored dispatch refuses it.
- `E_USAGE`: a command form that is not valid for any native project, refused by
  the shared option checks before the CLI knows the project is authored. Image and
  Compose-file projects get the same code for the same form; see the
  [native command table](../native/limits.md#commands-on-native). The plain-text
  message is the option error, for example `Option(s) not valid for "ps": --detach`.

| Command | Supported form | `E_NATIVE_PROJECT_UNSUPPORTED` | `E_USAGE` |
| --- | --- | --- | --- |
| `up` | Whole-project foreground or detached (`-d`, `--detach`, or `--json`); `--branch`, `--profile` and `--env` (including `--env base`) keep their compiler contracts. A second detached `up` of a running project exits 0 and reports it as already running, in the same JSON shape as a Compose-file project. With `--env` or `--profile`, that answer needs the selection the run started with, compared as given (an explicit `--env` naming the default overlay does not match a run started without `--env`); a different or unrecorded selection refuses with `E_STARTUP_INCOMPLETE` and names the `down` to run first. A detached start that fails reports the same code, sentences and detail as the foreground `up`, for every outcome: a refusal before anything was started (for example `E_NATIVE_PROJECT_UNSUPPORTED`) and [a failure after the VM is up](#a-failure-after-the-vm-is-up); `Native detached startup was not confirmed` is kept for an owner that ended without reporting anything. An `Owner stderr:` path is printed only when the owner wrote something. `--refresh-images` looks every image tag up again and `--offline` makes no registry request ([image references](#image-references)) | Service subsets (`up SERVICE...`, which Compose-file projects accept) | `--recover`; single-service selection; `--target` and `--progress`; command, workdir, follow, tail and format options |
| `down` | Whole-project owner-mediated stop of a ready generation through its live foreground owner or private no-host endpoint; plain or `--json` ([JSON forms](#json-forms)) | `--profile` and `--env` overrides; `--remove-data`, `--prune-caches`, `--yes` and `--target` | `--detach`; `--timeout`; service subsets, including an empty selection; single-service, command, workdir, follow, tail and format options |
| `down --recover` | Explicit retirement of a complete stored generation whose owners are dead, or of a pending startup intent that never reserved runtime state; plain or `--json`; omit `--profile` | Explicit empty or named `--profile`; `--env` overrides | `--detach`; `--timeout`; service subsets; single-service, command, workdir, follow, tail and format options |
| `ps` | `ps` and `ps --json` for the exact saved project and explicit `--branch`. A project with no saved attempt, including one whose only remaining record is authenticated completed recovery history, reports `not_started` and exits 0 | `--profile` | `--env`; service subsets or a single service; `--recover`, `--detach`, command, workdir, follow, tail and format options |
| `logs` | `logs SERVICE --follow` (the default), or `--no-follow`; `--tail` from 0 through 1000 with follow, 1 through 1000 with no-follow (default 200), plain or `--json`; `--since` and `--timestamps` with follow | Omitted or malformed service selection; out-of-range `--tail`; TTY-configured services in follow mode | More than one service; non-integer `--tail`; pretty format, `--until`, query filters and `--profile` (native logs refuse them for every project); `--env`, `--recover`, `--detach`, command and workdir options |
| `exec` | `exec SERVICE -- COMMAND ARG...`; terminal input/output selects a TTY session, otherwise finite exec with closed stdin; optional absolute `--workdir` | Empty command or empty first argument, NUL bytes, more than 256 arguments, an argument over 16 KiB or 64 KiB in total, relative `--workdir`, `--profile`, `--env` | `--detach` (background commands do not run authored projects yet); `--json` (it requires `--detach`); service subsets, follow, tail and format options, `--recover` |
| `run` | `run SERVICE -- COMMAND ARG...` through a ready foreground owner, closed stdin, no TTY, optional absolute `--workdir`; the service's managed env as `exec` gets it; member must have no mounts other than its own env launcher | The `exec` refusals in this column; source, persistent-data or env-file mounts, and env values that cannot be passed, refuse before the one-off effect | The `exec` refusals in this column |
| `restart` | Stops the whole project and starts it again in its previous foreground or background mode. `--branch`, `--profile` and `--env` select the fresh generation. `--wait` is accepted and changes nothing. `--json` restarts detached through the launcher and prints one JSON result | Service subsets, `--target`, frontend recovery and other unsupported foreground options. An unconfirmed stop prevents startup. With nothing running and nothing retained, `restart` starts the project on the `next` branch. | `--detach` (no backend accepts it), `--recover`, a malformed `--target` or frontend recovery value |

For a native-format project already running in a Direct VM, `up -d` and
`up --json` can confirm the saved run without preparing the shared pool.
This requires a matching installation with the Direct VM helpers. If Hack
cannot confirm a running VM, the usual setup requirements still apply.
To use `--refresh-images`, stop the project first. A running Direct VM
refuses that flag with `E_USAGE`.

Before reporting `alreadyRunning`, Hack checks every HTTPS route.
The project host and any OAuth alias must match the live
service, target port and listener. Adding the first route, removing a route
or changing the listener can return `E_STARTUP_INCOMPLETE`. The running
project keeps its data and configuration. Use the installation that started
it to run `hack down` before applying route changes.

Both backends remain experimental. This table records the refusal boundary of the
current slices; it is not a parity claim against the Compose owner and does not
report installed live acceptance.

On macOS an `E_NATIVE_PROJECT_UNSUPPORTED` refusal of a command form names the
flag or the form that is not supported, and then says that nothing ran:

```text
hack down: --env is not supported for a native-format project on the native engine yet. This request ran no input or runtime operation.
hack up: chosen services are not supported for a native-format project on the native engine yet. Run hack up for the whole project. This request ran no input or runtime operation.
hack logs: it needs one service, as in hack logs <service>. This request ran no input or runtime operation.
```

On any other host the sentence is "hack <command>: a native-format project runs on
the native engine on macOS only." with the same closing sentence.

## JSON forms

A native-format project on the native engine takes `--json` on these commands.
With `--json`, stdout carries only the result; notes and progress go to stderr.

| Command | `--json` | Result on stdout |
| --- | --- | --- |
| `up` | Yes; starts detached, as `up -d` does | The lifecycle result of a start (`action: "up"`) |
| `restart` | Yes; restarts detached | The lifecycle result of a start (`action: "restart"`) |
| `down` | Yes | The lifecycle result of a stop, with `outcome` (below) |
| `down --recover` | Yes | The same result as `down` |
| `ps` | Yes | The saved run and its services |
| `open` | Yes | `{ "url": "<address>" }`; no runtime request (see [`open`](#open)) |
| `logs SERVICE` | Yes, with `--follow` or `--no-follow` | Log lines, or separate stdout and stderr strings with `--no-follow` |
| `exec`, `run` | No | The command's own output. A `--json` after the service name belongs to the command |

`hack down --json` prints the fields a Compose-file project's `down --json` prints,
and one more, `outcome`:

```json
{
  "ok": true,
  "data": {
    "action": "down",
    "project": "example",
    "branch": null,
    "composeProject": "example",
    "services": {
      "started": [],
      "completed": [],
      "stopped": ["db", "web"],
      "failed": []
    },
    "outcome": "stopped",
    "durationMs": 812
  }
}
```

| `outcome` | Meaning | `services.stopped` |
| --- | --- | --- |
| `stopped` | The run's owner stopped the project; data is retained | The services of the run that were not finished jobs |
| `recovered` | A run whose owner was lost was ended by this command; data is retained | The same |
| `start_retired` | A start that never reserved runtime state was retired | Empty |
| `lease_released` | Only a recorded HTTPS lease of an earlier run was left, and it was released | Empty |
| `nothing_retained` | The project was never started or is already stopped; nothing was changed | Empty |

Every outcome exits 0 with `ok: true`, so a teardown step can run
`hack down --json` in every project and parse the result. `services.stopped` is
read from the saved run before the stop; a run without a readable saved record
reports an empty list and the same `outcome`. A stop that fails, or that cannot
be confirmed, prints `{"ok": false, "error": {"code", "message"}}` and exits
non-zero, as every `--json` command does.

## Native run journal

The authored native graph journal records startup observations and cleanup phases;
cleanup advances only after current ownership checks and the corresponding stop
or removal proof.

```mermaid
---
title: Native journal main paths
---
stateDiagram-v2
  direction TB
  [*] --> Preparing
  Preparing --> ReadyObserved: readiness observed
  Preparing --> FailedRetained: startup failure retained
  ReadyObserved --> StopIntent: owned stop admitted
  FailedRetained --> StopIntent: recovery admitted
  StopIntent --> Stopped: terminal state proven
  Stopped --> RemovalIntent: removal admitted
  RemovalIntent --> Removed: resource removal proven
  Removed --> [*]
  class Preparing live
  class ReadyObserved ok
  class FailedRetained fail
  class StopIntent,RemovalIntent wait
  class Stopped,Removed idle
```

These are actual journal phase names, not current health states. Every cleanup
edge assumes the required current owner, boot, source and resource proofs. A failed
or unknown observation retains evidence; an intent alone never proves a stopped
or removed resource. `Removed` concerns compute resources and does not authorize
persistent-data deletion. This view shows the main authored graph paths; cleanup
can also follow an interrupted startup, and retries resume committed cleanup
phases without rewinding them. The recovery sections below describe those checks.
It does not model every Compose-file native publication protocol.

## Foreground `up`

Startup shares one budget across input preparation and native review. The
default is 90 seconds. Set `native.startTimeoutSeconds` to a whole number
from 60 to 300. For one invocation, `HACK_COMPOSE_STARTUP_TIMEOUT_MS`
overrides the project setting and accepts 1,000 to 300,000 milliseconds.
Each startup compiler call is bounded by the time the startup budget has left,
capped at 60 seconds, rather than by a fixed 10-second clock. Compiler calls outside
startup (the down hooks' input check after Ctrl-C or a stop request, and checks after
ready) have no startup budget and take the 60-second cap, so a slow host does not
fail a graceful stop. A start that fails or is cancelled after host
processes began and before its startup intent exists stops those processes, or ends
the launch it had begun through its own session token, before it returns. A
teardown it cannot prove keeps the host process records retained. If the graph fails
before Ready after reserving the startup intent, host teardown additionally requires
the original producer and readers to settle and the original graph group to be
absent. Startup reacquires unchanged host inputs under the hard-stop signal, then
authenticates an exact Removed receipt and absent resource observations before
stopping the owned host session. A live, foreign, unknown or unreserved receipt,
changed input, or hard cancellation keeps this attempt retained.
Startup refusals identify a fixed owning stage and, when available, a closed
compiler or native error code. They omit arbitrary errors, child output, paths and
values. If startup fails before publishing a receipt and the later retirement
inspection also refuses, the captured native startup code takes precedence over
the inspection code. That preserves the failure's owning boundary; it does not
prove cleanup. Retained bindings and recovery requirements stay in force.
These diagnostics do not grant retry or cleanup authority.

A native consumer can refuse after the startup intent is reserved but before it
reserves any runtime journal, for example when its review changes, the engine
cannot be reached or startup is canceled. (A `repository@sha256:` image used to
reach execution this way; `up` now resolves it to its content ID before the plan.) Such a run has no receipt, so the
Removed retirement inspection can never succeed. After the consumer process has
settled, startup asks the native runtime to inspect the exact run. Startup retires
the startup intent and its source envelope only when the runtime refuses
`native_graph_unreserved`: the run's journal directory is exactly absent under
private state directories, and no foreground owner is published for the run. The
failure then reports outcome `unreserved` with the original native code, and `ps`
reports `not_started`. Any other inspection result keeps the attempt retained.
Examples include `native_graph_receipt` for damaged or foreign evidence,
`native_graph_foreground` for a published owner, and a stopped runtime. This
applies only to attempts without lifecycle hooks, host processes or a live-stop
owner. A canceled startup that retains nothing (`not-started`, such as Ctrl-C
during preflight, `unreserved`, or confirmed removal) prints a cancellation note
and exits 130; a canceled start that retained evidence still fails. Ctrl-C reaches
this command and the runtime request it is waiting for together; the start reports
the same cancel whichever of the two sees the signal first.
Readiness requires authenticated current observations and unchanged input before
publication. The foreground owner remains attached until owned shutdown finishes;
Ctrl-C requests that shutdown. Exact durable Removed evidence retires the tagged
native run and startup intent. Unknown, changed or live cleanup retains the attempt
and refuses replay; a missing ready mapping does not authorize a fresh start.

On macOS, `up -d` and `up --detach --json` keep the existing frontend and
Rust graph owners in a background session after readiness and up-after hooks.
The JSON result uses the same lifecycle envelope as Compose `up --json`. The frontend retains lifecycle
processes, down hooks and existing stop/recovery protocols; the launcher does not
become a resource owner. Launcher loss before IPC acceptance requests ordinary
stop; loss afterwards leaves the owner running. Detached mode closes stdin and
suppresses hook output to avoid retaining private values. Service logs remain
available through `logs SERVICE --follow` or `logs SERVICE --no-follow`.
`restart --detach` remains unsupported. See the
[native candidate guide](../guides/native-candidate.md) for ownership and recovery limits.

### The VM for a start

After native review, and before any lifecycle hook, host process or startup intent,
`up` makes sure the VM runs. When the project has an image reference to resolve, it
does this earlier, before the plan stage, because a pull needs the running VM
([Image references](#image-references)); the later check then finds the VM running.
`up` asks the runtime for its read-only status (`runtime status --json`, bounded at
five seconds) and starts the VM when that status proves it is not running:

| Status | What `up` does |
| --- | --- |
| `running` with a live provider | Nothing. |
| Unreadable, or without a phase | Nothing here; the check before the startup intent (below) decides. |
| `uninitialized` (the home has no VM yet) | Creates the VM: `runtime up --profile development`, with `--minimum-bridge-sockets 16 --minimum-dependency-sockets 8` (the capacity a Compose-format project's new VM has, so a later project in this home can publish routes and ports; a VM is never resized), `--project-share <root> --unfiltered-source` when a workload mounts project source and the machine grants source sharing, the machine's approved hosts (`--allow-host`) or else `--internet`, and the machine's prepared-base choice. |
| Any other phase, or a dead provider | Starts the existing VM exactly as its record describes: `runtime up --json`, with no other flag. The runtime does not resize or re-share an existing VM for a start. |
| `process-exited` (the provider exited while its record says running) | Runs `runtime recover --json` first, then starts the VM as above. |

The machine's choices are the ones a Compose-format start uses: `HACK_NATIVE_SHARED_SOURCE`,
`HACK_NATIVE_ALLOW_HOSTS`, `HACK_NATIVE_PREPARED_BASE` and
`HACK_NATIVE_PREPARED_BASE_STORE`, else the same fields of the same machine settings file,
`${XDG_CONFIG_HOME:-$HOME/.config}/hack/native/<project>/settings.json`, kept under the
project's `name`. A file that is present and cannot be used refuses the command before
anything starts. A start that cannot read the project's name cannot look the file up, so
it creates no VM: in a home that has none it fails at stage `runtime-start` and says that
no VM was created, instead of creating one with unrestricted outbound access.
`up` prints one line before the request ("The native runtime has no VM yet; creating
and starting it for this project. The first start takes longer." or "The native
runtime is not running; starting it for this project."). A detached owner reports the
phase to its launcher, which prints `Pool: ready` once the VM is up. The VM's start
does not count against the project's startup budget. Ctrl-C cancels it.

If the VM cannot be started, the start fails at stage `runtime-start` with outcome
`not-started` and the runtime's own code. The CLI reports `E_STARTUP_INCOMPLETE`:
"The native runtime could not be started (<code>), so this project was not started.",
the runtime's fixed sentence when it gave one, and "Run hack doctor for the native
runtime's state, then run this command again." Nothing of the project exists at that
point, so `up -d` and `up --json` report the same code, sentence and detail, and
`ps` keeps reporting `not_started`. A start canceled while the VM was starting exits
130 and says that the native runtime may be running.

When the runtime refused to boot the VM for free disk, available memory or host
state (`admission_rejected`), the message is the one a Compose-format start prints:
"Native start refused (admission_rejected): the native VM was not started. Free disk
is 56.4 GiB. The first pool start needs 58 GiB free (42 GiB for the VM's disks plus
a 16 GiB reserve), and later starts with the VM in place need 16 GiB. Free disk
space, then run the command again." `error.detail.admission.reasons` lists each
reason with its byte counts, and `error.detail.nativeCode` is `admission_rejected`.

Right before it reserves the startup intent, `up` asks for the status again when the
first reply proved nothing or an `up.before` hook ran in between. A stopped runtime
(any phase other than `running`, or a dead runtime process) refuses at stage
`reservation` with native code `runtime_not_running`. The CLI reports
`E_DOCKER_UNAVAILABLE`: "Native runtime is not running; nothing was started. Run this
command again: it starts the native runtime." No intent is retained, so `ps` keeps
reporting `not_started`. An inconclusive status reply does not refuse. The check is
advisory: if the runtime stops after it, the start fails later and, when its intent
was already reserved, keeps that evidence; the CLI then still reports
`E_DOCKER_UNAVAILABLE`, and `ps` reports `pending` until the retained attempt is
inspected.

### Image references

A project whose images are all content IDs skips this step. For any other project,
`up` resolves the images at stage `images`, after its static checks and before the
plan stage:

1. Without any runtime request, it refuses an image workload that sets `pull_policy`
   (`native_image_pull_policy`) and an image that is not one of the four forms
   (`native_image_reference`), by service.
2. It asks the runtime whether it can pull each distinct reference:
   `runtime admit-image --reference R --json` with the machine's image policy. This
   check uses no VM and no registry and is bounded at 10 seconds. A form the runtime
   refuses is `native_image_reference` too.
3. It starts the VM when it is not running ([the VM for a start](#the-vm-for-a-start)).
4. It writes "Resolving N image references." and resolves each distinct reference,
   in the order of its text, with
   `runtime ensure-image --reference R --json --report-download` and the machine's
   image policy. An image that is not in the VM is pulled; one that is there is not
   pulled again. Two spellings of one image (`busybox:1.37.0` and
   `docker.io/library/busybox:1.37.0`) share one request. Each request is bounded at
   10 minutes. The pulls do not count against the project's startup budget.
   `--report-download` is an argument of this request alone. With it the runtime
   writes `hack.image-wait:working <pinned reference>` to stderr just before it
   downloads an image archive from the registry and `hack.image-wait:finished
   <pinned reference>` when that download ends, whatever its result. `up` then
   writes "Image <reference>: not in the native VM; pulling it." once for the
   reference the project names. An image that is loaded in the VM, and one whose
   archive this Mac already holds, is not downloaded and gets no such line.
5. It writes "Image <reference>: ready, resolved to sha256:<id>" for each reference
   (a detached owner hands this line and the pull line to its launcher) and passes
   the map from reference to content ID to the planner as `image_pins`. The review
   is bound to that map (`image_pins_hash`), the lowered workloads run the content
   IDs, and the run's source envelope keeps the map.

**A tag that moved upstream.** `ensure-image` keeps a verified tag resolution for
the tag lifetime: 24 hours, or `HACK_NATIVE_IMAGE_TAG_TTL_SECONDS` (0 to 2592000).
Inside it a later `up` makes no registry request for the tag and runs the image
found last. After it, the next `up` looks the tag up once and pulls the new image if
the tag moved. If that lookup fails and the image found last is loaded, the start
uses it. A `repository@sha256:` reference that is loaded is never looked up again.
`up --refresh-images` looks every tag up now and `up --offline` makes no registry
request (`--image-tag-mode refresh|offline`, as for a Compose-format start). This is
the rule a Compose-format project has on the native engine, so the two formats give
the same image for the same reference. It differs from Docker Compose, which never
looks a present tag up again: see
[mutable image tags](../guides/native-candidate.md#mutable-image-tags).

**Credentials.** `ensure-image` reads the user's Docker configuration read-only
(`DOCKER_CONFIG`, else `~/.docker`) and tries anonymous access first, as for a
Compose-format start. The start handles no credential itself. A registry that refuses
access is a named refusal that says to sign in with `docker login`: the runtime
reports the registry's 401 or 403 as the cause (`registry_http_401`,
`registry_http_403`) whether it had credentials the registry refused or none to
answer with. Docker Hub answers 401 for a repository that does not exist, so a
misspelled Docker Hub name reads as refused access; the line says to check the
name too.

**Refusals.** Each one is a line "Service <name>: image <reference> <reason>
(<code>)." (several services that share the image are listed together), and `--json`
carries the same entries in `error.detail.images`. Nothing of the project is started
and nothing is retained, so `up -d` and `up --json` report the same code and lines.

| Cause | `nativeCode` | CLI code |
| --- | --- | --- |
| A workload sets `pull_policy` | `native_image_pull_policy` | `E_NATIVE_PROJECT_UNSUPPORTED` |
| The reference is not one of the four forms, or the runtime cannot pull that form (a local registry needs `HACK_NATIVE_LOCAL_REGISTRIES`) | `native_image_reference` | `E_NATIVE_PROJECT_UNSUPPORTED` |
| More than 256 distinct references | `native_image_reference_limit` | `E_NATIVE_PROJECT_UNSUPPORTED` |
| An image setting of this machine is invalid (the line names the variable) | `native_image_policy` | `E_STARTUP_INCOMPLETE` |
| The registry does not have the image | `registry_image_not_found` | `E_STARTUP_INCOMPLETE` |
| The registry refused access, limited the rate, could not be reached or failed in another way; the line says which and what to do | `image_tag_offline_missing` for a tag that is not loaded, else the runtime's `registry_…` code | `E_STARTUP_INCOMPLETE` |
| `--offline` was given and the image is not loaded | `image_tag_offline_missing` or `image_archive_offline_missing` | `E_STARTUP_INCOMPLETE` |
| Another start is downloading the same image | `image_tag_download_busy` | `E_STARTUP_INCOMPLETE` |
| The image has no linux/arm64 variant | `native_image_platform` | `E_STARTUP_INCOMPLETE` |
| Any other coded runtime failure | the runtime's code | `E_STARTUP_INCOMPLETE` |

A start canceled while its images are resolved exits 130 and says that no project
service was started, that the native runtime stays as it is, and that an image that
finished downloading is kept.

**Not offered for a native-format project.** `pull_policy` and amd64 emulation: a
native-format project runs linux/arm64 images only. This change adds nothing to
`hack pull`, and a refresh applies when a project starts, so stop a running project
with `hack down` before `hack up --refresh-images`.

### A failure after the VM is up

A start can fail once the native VM runs and its images are resolved: the
runtime's graph owner refuses the run or ends it before it is ready. `up` then
reports what the start left and the cause the owner named:

```text
Native authored startup failed (<code>); stage runtime; <what the start left>. Values omitted.
<cause>
```

What the start left is one of "no native consumer was started", "exact native
cleanup was confirmed", "native runtime state was never reserved; the startup
intent was retired and nothing is retained" and "startup evidence is retained;
inspect owned state before retrying". The cause is one line, built only from the
runtime's fixed sentence, the service it named and, for an image, the reference
in the project configuration:

| Cause | `nativeCode` | Line |
| --- | --- | --- |
| A service's image is named by content ID and is not in the native VM | `graph_image_not_loaded` | "Service web: image sha256:… is not loaded in the native VM, and an image named by its content ID cannot be pulled. Name the image by tag or as name@sha256:<digest> in the project configuration; the start then pulls it." |
| A tag or digest this start resolved left the VM before the run was created | `graph_image_not_loaded` | "Service web: image busybox:1.37.0 (resolved to sha256:…) is no longer loaded in the native VM. Run the command again: a start pulls an image that is not in the native VM." |
| The VM was created without capacity for a route or a published port | `bridge_unavailable` | "Runtime: The pool has no application bridge capacity. The native VM of this home was created without capacity for routes and published ports, and an existing VM is not given more. To start with fresh volumes, …": a new native home, as for a project larger than its pool |
| Every bridge socket is in use by other projects | `bridge_capacity_exhausted` | The runtime's sentence, then "Run hack down in a project using the bridge sockets, then retry this command. Its data is retained." |
| Any other failure the owner named | the runtime's code | "Service <name>: <sentence>" or "Runtime: <sentence>", with the runtime's fixed sentence |

`--json` carries the line as `error.detail.cause`: `{ code, service, image,
reason }`, with `service` and `image` only when they are known. An owner that
named no cause, or whose sentence is not one of the runtime's fixed ones, leaves
the first line alone. A start the user canceled carries no cause, and neither
does a start whose published route did not answer, which has its own line.

`up -d` and `up --json` start through a background owner. That owner sends its
launcher the closed error of a failed start for every outcome, so the detached
output has the same code, lines and detail. Before, only a start that reserved
nothing was sent, and every failure after `Pool: ready` read "Native detached
startup was not confirmed" with no cause. That sentence is now printed only when
the owner ended without reporting anything (it was killed, crashed, or failed
with an error that has no closed report): "Native detached startup was not
confirmed: the start ended without reporting a result. Run hack ps to see what
it left. If hack ps shows a run or retained state of this project, run hack down
first, then start again." It makes no claim about what was kept. A detached
`restart` keeps its own report.

![Owner report state chart](../diagrams/native-owner-report.png)
[SVG](../diagrams/native-owner-report.svg) ·
[Source](../diagrams/native-owner-report.mmd) ·
[Model](../../tests/models/tla/native-owner-report/COVERAGE.md)

A runtime request that is refused before the graph owner starts (the plan, the
review or the reservation) keeps its code in the first line and adds no cause
line.

## `open`

`hack open` and `hack open --json` resolve the address of a native-format project
on the native engine from its configuration and the machine's native HTTPS
selection (the environment, then the machine settings file, then the setup
Caddy). A saved Direct VM run supplies its profiles and environment selection.
The address is `https://<project hostname>` with the native HTTPS port unless
that is 443. With `--branch <name>` the branch has its own address,
`https://<name>.<project>.<domain>`.

`hack open --json` reports the requested `url`, whether the service is
`serving`, and the DNS result. It can report a URL for a stopped project
without starting anything. For a running Direct VM, Hack checks the live
boot, hostname, service, target port and HTTPS lease. If the service is
running but Hack cannot confirm its listener, the reply says
`"serving": false`. If service status is unavailable, it can say
`"serving": "unknown"`.

| Case | Result |
| --- | --- |
| No target, `www`, or the name of the route | The address; exit 0 |
| The project has no `routes.http` entry | `E_NATIVE_PROJECT_UNSUPPORTED`: "This project has no HTTP route, so it has no address to open. Add one under routes.http in the project configuration."; exit 1 |
| A route of another shape, an `open` preference, or a linked worktree's own branch instance without `--branch` | `E_NATIVE_PROJECT_UNSUPPORTED`: "This project has no address on the native engine yet: <reason>.", with the reason `hack up` and `config validate` give; exit 1 |
| The machine has no native HTTPS | The same refusal, with "its route needs native HTTPS, which is not configured on this machine"; exit 1 |
| Any other target, including `logs` and a full URL | `E_NATIVE_PROJECT_UNSUPPORTED`: the target is not the project's route; exit 1 |
| `--prefer alias` | The OAuth alias if configured. Otherwise `E_USAGE`. Use `--prefer dev` for the project host. |
| The configuration does not compile | `E_CONFIG_INVALID`, pointing to `hack config validate`; exit 1 |

`open` does not check host processes or host bindings: a project that has a
route beside them gets its address here, and `hack up` refuses the route and
says so. On the Compose backend a native-format project still opens from its
saved run.

![How hack open finds the address](../diagrams/native-open-address.png)
[SVG](../diagrams/native-open-address.svg) ·
[Source](../diagrams/native-open-address.mmd)

## Saved-run `ps`

For a native-format project running in a Direct VM, `ps` and `status` use
one live service observation. To display an HTTPS address, Hack also
compiles the selected route and verifies the existing listener. A stale
registry hostname, a missing lease or a changed port leaves the service
visible without an HTTPS address. These read-only checks also apply to
the native rows of a mixed project listing in `hack status`.

### Shared pool

`ps` and `ps --json` issue one authenticated `observe` request for the exact
saved project and explicit branch selection. Text output lists service, container,
current state and current health. JSON uses the ordinary result envelope with
`data.backend: "native"`, `data.status`, `data.run`, historical `data.phase`, and
`data.items`; each item includes service, container, state, health and exitCode.
The item of a service whose route the run published also has `address`:
`https://<hostname>` with the machine's native HTTPS port unless that is 443, read
from the saved run's receipt and the machine's HTTPS selection (the environment,
then the machine settings file). It is the address `up -d` prints in its closing
line and a detached `restart` prints with its readiness message. Without a
published route, or when the machine has no readable HTTPS selection, the item has
no `address` and the table says "no address"; `ps` never fails for that reason.
Only fresh runtime observations supply state and health. Stored readiness and phase
do not prove that a service is still live.

Observation takes no provider lease, executes no source checks or storage-witness
helpers, and writes no runtime journal. If the journal changes during the read,
`ps` reports `runtime_busy` with no phase or service rows; retry for a fresh view.
The owner's separate `status` action retains full locked verification for `up`
readiness. An `observed` presentation reply cannot satisfy a `status` request.

A project with no saved attempt reports `not_started`; a retained startup intent
without a Ready mapping reports `pending` with no confirmed service rows. `pending`
covers a start that is still in progress and a failed start whose reserved intent was
retained as evidence; Hack does not guess which, because only the owner's cleanup proof
may retire that intent. When no startup is running, `down --recover` can retire the
attempt if it never reserved runtime state (see below). When a
Ready generation is saved but the native runtime is stopped (native code
`runtime_not_running`, or the authenticated `native_graph_foreground` control code
with that exact cause), `ps` exits 0 and reports `runtime_not_running` with the
saved `data.run`, a null `data.phase` and no items; text output prints
"Native runtime is not running; no services are running." A dead
owner, uncertain recovery, changed selection, or malformed or mismatched reply
refuses with unconfirmed status. The reader holds and rechecks project, private
directories, saved record identities and the selected executable across its single
bounded request. It does not compile or read authored values, resolve env, run
hooks, start workloads, repair state or perform cleanup. Cancellation waits for the
owned request to settle. Profiles, env overrides, service subsets and other `ps`
options are unsupported. Finite one-off `run` and whole-project `restart` are
described below.

## Owner-mediated `down` and `down --recover`

Ordinary whole-project `down` asks the live foreground owner of a ready generation
to stop. A finite-hook generation uses the private per-run capability described
under host lifecycle hooks below. `down` also supports a ready no-host generation, including
persistent-storage plans. Its private no-host endpoint is issued by the original
held startup admission before public Ready. It asks that same foreground owner to
stop; no host declaration, hook permit, new controller or stored-PID signal is
created. Success requires authenticated Removed, the original child and detached
group's settlement, and exact endpoint/start/Ready/source retirement. Compute
shutdown retains persistent data; this command adds no volume deletion authority.
A missing, changed or dead endpoint cannot authorize an owner-mediated stop.
Plain `down` then tries the same independent recovery proof as `down --recover`.
Partial publication or retirement keeps startup evidence blocked unless that
exact proof permits monotonic completion. Legacy no-host version 1 records remain ineligible for dead-owner recovery.
New version 2 records capture the original native child while its foreground
owns it: PID, birth, executable identities, UID, host boot session, process group
and session. Recovery uses two bounded complete process-metadata observations. It refuses
any occupied original PID, including reuse or a zombie, and every live member of
its former group or session. Unknown live membership refuses. Explicit zombie
rows whose identity and state match both observations remain in the result, with
unavailable session membership counted separately. This proves no live members
at the observations; it does not prove the numeric group/session is absent.
It never signals a saved numeric group. The original owner separately publishes
one bound settlement observation only after its captured exit, drain and existing
group-absence check. That observation cannot replace fresh recovery checks.
A live SID lookup race permits an entirely fresh attempt only if a complete
bounded reread positively observes that PID missing. Both earlier observations
and their SID mappings are discarded; two new complete observations must fit the
original monotonic budget, including any further proven disappearance. Disappeared
PIDs remain only as denial facts: any reappearance in a later census or diagnostic
reread refuses. State changes, still-live or unavailable rows, failed rereads and
exhausted budget refuse. No individual row is skipped and no deadline is renewed.

Darwin's [ps state implementation](https://github.com/apple-oss-distributions/adv_cmds/blob/main/ps/print.c)
maps `SZOMB` to `Z`. The [XNU exit path](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/kern_exit.c)
waits active asynchronous I/O and invalidates open files before publishing that
state. Zombie process-group metadata can persist until reap, so unavailable SID
on a stable `Z` row is distinct from unknown live membership. Changed, disappeared
or newly observed zombie identities refuse rather than borrowing stale state.

The existing recovery owner retains its leases and exact Ready/start/source,
native owner and receipt bindings before and after cleanup. It phase-retires only
the admitted endpoint and optional settlement record after authenticated Removed
and null observations. Replaced, malformed, live or unknown evidence stays retained.
Graph4 recovery additionally requires all data enrolled and the exact installed
tool root/helper assertion, matching the native owner; source and topology
families remain separately refused. These source controls do not qualify installed
kill/recover/up or retained SQL behavior.
Portable private-filesystem and stand-in lifecycle controls cover this boundary;
installed Source4 SQL retention through public down/up remains a separate runtime gate.

`down --recover` explicitly selects recovery of a stored native generation whose
foreground publisher and frontend admission owner are both dead on the same host
boot. New version 4 native publications use the kernel boot-session UUID, which
remains independent of calendar clock correction. Ready recovery requires the exact stored Ready,
startup intent and private source envelope, and the original guest incarnation.
The absent-Ready case below has a separate selection. Live owners, older version 2 dead publications, unsettled startup effects, pending writes,
changed files and rebooted guests refuse. Env/profile changes and service subsets
are unsupported for this operation; `--json` prints the result described under
[JSON forms](#json-forms). It neither recompiles authored input
nor acquires managed values or starts a provider.
Omit `--profile` to recover the stored generation; explicit empty or named profile
overrides both refuse.

Repeating `down --recover` after confirmed retirement is a read-only no-op,
including when authenticated completed recovery history remains. It does not
contact the native runtime or acquire recovery locks. Incomplete recovery,
pending writes, retained owner records and changed history still select recovery
or refuse; they do not qualify for the no-op.

When the selection has a retained startup intent but no Ready mapping and no
recovery intent, both `down` and `down --recover` first try retirement of an
incomplete startup that never reserved runtime state. One example is an attempt
retained by an earlier CLI before this retirement existed. The command first
takes a fresh startup admission. A live or interrupted foreground CLI still holds
that admission, so the command refuses as busy in that case. It also requires that
no Ready mapping, lifecycle-hook owner or live-stop owner exists. It then inspects
the exact run. It retires the start intent and the validated source envelope only
when the native runtime refuses `native_graph_unreserved`. It removes the source
first, so an interrupted retirement keeps the start intent blocking. Any receipt,
any other refusal, or a successful inspection retains every file. This path does
not compile input, acquire values, serve a run or touch guest resources. If it
refuses because runtime state was reserved, the command independently attempts
the settled recovery proof below; that refusal grants no authority.
If inspection refuses because an interrupted removal no longer has an intact
network, a read-only recovery selection must validate the exact start-bound
settled journal before choosing recovery. Busy, canceled, unknown and malformed
results still cannot choose cleanup from the inspection refusal alone.

When Ready was never saved, recovery requires the exact start and private source
envelope, repeatedly proves Ready absent, and records a distinct version 3
frontend intent. A live admission refuses. An interrupted admission must name
the exact dead owner; if none exists, recovery holds a fresh admission before
taking recovery and mutation leases and saves its full identity. Every intent
reader blocks new startup until recovery completes. Before releasing a fresh
admission, recovery commits `admission_releasing`; a second pass requires its
absence before completing. A crash retains the exact admission for dead-owner
recovery. A changed lock or unrecorded absence refuses.
If recovery refuses after committing its intent but before recording release,
the exact admission remains held on disk. `up` stays blocked until `down`
finishes that recovery. Older bundles refuse the new runtime v2 and frontend v3
intent versions rather than interpreting them as Ready recovery.

The native original may be `ready-observed`, `failed-retained`, `stop-intent`,
`stopped`, `removal-intent` or `removed`. Containers must be `created`, `started`,
`stopped` or `removed` with their saved IDs, or never-created `reserved` without
an ID. Networks admit `created`, `remove-intent`, `removed`, or never-created
`reserved`. `preparing`, per-container intent/uncertain states and pending files
refuse. A never-created resource is marked removed only after exact name/label
absence checks; recovery never creates or starts it. Original bytes, phase,
boot, incarnation and resource identities remain fixed, and cleanup ranks only
advance. Runtime recovery intents use version 2; legacy version 1 keeps its
Ready-only admission. Frontend versions 1 and 2 likewise keep their Ready proof.
Older readers refuse unknown intent versions.

Pre-Ready host processes and hooks must already have settlement proof and no
live or uncertain owned groups; recovery only observes them before native
cleanup and retires their records after Removed/null observations. A live-stop
record in this absent-Ready path refuses. It never signals a stored PID or
replays startup. Graph2 and fully enrolled Graph4 retain the existing version
restrictions; source and topology recovery remain unsupported. Named refusals
retain evidence and direct the operator to `hack ps`.

A crash after taking admission but before creating any native journal still
refuses: unreserved retirement cannot take that stale admission, and settled
recovery has no native receipt to prove. No services were admitted in this case;
the stale admission and start record remain retained for inspection with `hack ps`.

The closed version 3 publication and version 1 recovery selector remain supported
with their original calendar boot qualifier; clock drift conservatively refuses
that legacy recovery. New version 4 owners use version 2 UUID selectors. Missing,
malformed or unavailable UUIDs refuse; no old record is migrated or given inferred
session authority. PID birth/executable, peer, inode, gate and run-lock checks remain.

Recovery commits a distinct private intent before calling the Rust cleanup owner.
The original raw selectors and resource inventory remain fixed through retries;
current cleanup phases may advance. Before retiring each frontend file, the owner
inspects the exact native receipt and requires all resources Removed with null
observations. A committed retirement phase alone permits the corresponding file's
expected absence. Pending writes and replacements remain retained refusals. The
recovery lease blocks ordinary startup throughout this work. Completed frontend
history is archived under fresh startup admission before a later generation can
start; incomplete history never permits automatic takeover. Persistent data stays
retained, and no recovery operation reboots the guest or allocates new resources.

Dead recovery lease takeover retains its private directory and commits the exact
next owner file before replacing the old owner. A recorded candidate may be pending
or already published after interruption; both forms must match the saved inode and
bytes before a fresh lease is issued. Separate committed release flags authorize
only the corresponding owner/directory absence. An unrecorded pending candidate
and an interrupted completed-history hardlink archive remain retained refusals;
this operation does not repair arbitrary partial lock or file publications.

The native receipt and source paths are distinct from strict Compose v1 artifacts.
Image-only graph receipts remain v2; source-bearing graph receipts use a closed v3
binding, distinct from the existing foreground publication-owner v3. Ready/control
envelopes remain v2. Dead-owner recovery of source-bearing receipts is not admitted
by the separately qualified image-only recovery path. No native hash substitutes
for a normalized Compose hash. Source and fake-driver
checks do not qualify an installed frontend, a live provider, the full authored
corpus, actual dead-owner recovery or resource overhead; those remain separate gates.

## Whole-project `restart`

`restart` with `HACK_RUNTIME_BACKEND=native` stops the current authored generation
and then starts a fresh one. A project started with `up -d` restarts in the
background. A foreground project stays in the foreground unless you pass
`--json`.

The stop follows the same path as a whole-project `down`. Hack asks the
live foreground owner or the private endpoint of a ready no-host generation
to stop. It verifies the `Removed` receipt and confirms retirement of the
matching endpoint, start record, Ready record and source before starting
again. A changed or dead owner, an uncertain
stop or a cancellation during the stop refuses with `E_LIFECYCLE_FAILED`, restarts
nothing and retains the selected state.

On `5.0.0-next.38`, use `up` for the first start or after a clean stop.
On the `next` branch, `restart` can also start a project with nothing running
and nothing retained. The stop owner must have sent no request.
Hack also verifies that the selection has no saved Ready mapping, startup or
recovery intent, owner record or pending HTTPS lease. In the foreground it
prints "Nothing is running for this project, so there is nothing to stop.
Starting it." This covers both a first start and a clean stop. If any evidence
remains or the check fails, run `hack down` first.

Before stopping a run or launching a detached owner, the CLI checks native
setup as it does for `hack up`. Interactive setup asks for download consent.
If setup needs consent, `--json` returns `E_NATIVE_SETUP_REQUIRED` without
launching an owner. A new VM uses the selected project’s machine settings,
including its allowed hosts. Image resolution uses the same policy as `up`.

![What hack restart does when nothing is running](../diagrams/native-restart-nothing-running.svg)

Compute shutdown retains persistent data, and the fresh
generation reuses the same project and `--branch` namespace, so persistent-data
identity is unchanged across the cycle. This command adds no volume deletion,
data migration or dead-owner recovery authority.

The start half follows the same path as `up`. The owner reacquires input and
managed values, performs a fresh native review and stays with the project
until shutdown.
`--profile` and `--env` (including `--env base`) select the fresh generation exactly
as on `up`; the stopped generation's selection is not reused. Because the start
half is `up`, `host.up.before`, `host.up.after` and `host.processes` run again
exactly as on `up`, after the stopped generation's `host.down.before`,
`host.down.after` and process stop completed. Startup refusals keep the `up`
contract: a fixed owning stage, a closed compiler or native code and
`E_STARTUP_INCOMPLETE`, `E_NATIVE_PROJECT_UNSUPPORTED` or, for a runtime that
stopped while the start was under way, `E_DOCKER_UNAVAILABLE`. The start half starts
a VM that is not running, as `up` does. Retained startup evidence
from an incomplete retirement refuses the fresh start without replay. A Ctrl-C that
arrives after the proven stop and before the fresh start returns 130 with nothing
restarted. The stop and start have separate deadlines. The project setting
`native.startTimeoutSeconds` applies only to the start. An explicit
`HACK_COMPOSE_STARTUP_TIMEOUT_MS` sets the budget for each half.

`restart --json` runs the same stop and start as a detached restart through the
launcher, as `up --detach --json` does, and reports one JSON lifecycle result.
Service subsets, `--target` and the frontend recovery options refuse
with `E_NATIVE_PROJECT_UNSUPPORTED` before input acquisition or any stop request.
`--detach` and malformed option values refuse earlier with `E_USAGE`, as on every
backend. Portable stand-in controls cover the stop-then-start ordering,
failed-stop retention and cancellation between the halves; installed live restart
acceptance remains a separate host-serialized gate.

## Followed service logs

![Native log reader and lifecycle ownership](../native/log-follow.svg)

`hack logs SERVICE --follow` reads the saved service's existing container through
the native Engine socket. This command is available under verification; real-VM
acceptance for both authored and adopted projects remains pending.
Follow is the default. `--tail` selects 0 through 1000
initial lines (default 200); `--since` accepts a timestamp or duration such as
`10m`. The default tail still limits that time window to the latest 200 lines;
use `--tail` to select another supported bound, or `--tail 0` for only new lines. `--json` uses the same
`start`, `log` and `end` event envelope as Compose, plus a `notice` event on restart, with `backend: "native"`.
The optional `project` field is present only when `--project` was supplied;
saved-run observation does not reload project configuration to derive a name.
Each log event's `entry` contains `source: "native"`, `service`, `stream`,
`message` and `raw`. Plain output contains the application text, matching the
finite snapshot, and sends both service streams to stdout so pipes receive both.
Hack notices go to stderr. `--timestamps` (follow only) requests Engine timestamps;
they prefix plain lines and populate JSON `entry.timestamp` without using the
64 Ki payload limit. Without it, Engine timestamps are disabled. One service is required. Unsupported
flags are refused by name, and TTY-configured services report
`native_log_tty_unsupported`.

Following starts only after the saved service is ready. A pending startup or
journal refuses with `native_log_selection_changed`; it does not wait for startup.

Following holds no provider mutation lease and does not use the foreground
owner's serial control loop. It cannot reserve the lifecycle lock against `up`,
`down` or `restart`. The selected container ID and start generation stay pinned;
each reader follows only that selection. Ctrl-C stops only the
reader and exits 130. Actual stream EOF plus a confirmed service stop or removal
ends the read with 0, one stderr line saying the service stopped, and JSON
`end.reason: "native_log_service_stopped"`. If the stopped service's transport remains open for five idle
seconds, the follower reports `native_log_stopped_idle` on stderr and in the JSON
`end.reason`, exits 1 and warns that the final tail may be incomplete;
unexplained transport loss reports `native_log_stream_uncertain`, while changed
ownership or generation refuses explicitly. No stream result grants cleanup
authority.

Native follow failures retain their named JSON `end.reason`. When available,
`end.phase` identifies admission, periodic or final inspection, or the decoder
boundary; `end.message` and stderr include only the runtime's bounded, fixed
diagnostic. Malformed mux headers report the invalid field and expected header
layout, never raw bytes: a misframed header may actually contain log payload.
An `engine_protocol` during inspection does not identify a mux-decoder failure.
Inspection failures still end the follow; no retries or identity checks are relaxed.

After a project restart, the frontend attempts a fresh Ready admission for the same
project, branch, namespace and service. A fresh owner is allowed; the previous
selection grants no authority. An advisory restart notice (authored projects) or
the existing restart intent (adopted projects) allows up to 30 seconds of read-only
waiting, without a mutation lease. A normal down does not enter this wait.
Authored restart publishes its notice only after stop admission, before sending the
stop request. Admission refusals create no notice state. After an admitted attempt,
the empty notice directory may remain. Notices expire after the remaining stop budget plus 30 seconds (at most 330 seconds); publishing or retiring one never changes the
lifecycle command result. A recent stale notice can cause a bounded wait, ending with `native_log_restart_unavailable`
and exit 1. Reattachment requires a different container ID; an adopted restore may
retain both its run ID and provider owner. The old reader supplies its admitted
container, and a finite lease-free read selects the replacement. The new reader
rechecks that exact container before requesting logs. A same-container Engine restart
observed by the reader ends with `native_log_container_restarted`. If the reader
already confirmed a stop before that restart, the follow ends as stopped; it never
reattaches to the same container.

Once the replacement Engine transport admits, one plain stderr marker line (or JSON
`notice` with reason `native_log_restarted`) precedes the new container's output.
The replacement requests logs since its pinned `StartedAt` converted to Unix seconds with nanosecond precision,
capped at its latest 1000 lines, then follows; older lines from
that new container may be omitted if startup output exceeded the bound. The initial
`--since` applies only to the first attachment. No old-container lines are replayed.

A closed output pipe stops the reader quietly with 0, including while idle or waiting
for restart. Linux uses a non-writing poll; macOS uses kqueue's write-side EOF.
If the native observation helper cannot load (including libc differences on musl),
closure is detected on the next write. The compiled macOS binary still needs live
acceptance for the kqueue path.
Ordinary JSON endings wait for the consumer; only cancellation retains a 100 ms
best-effort end. Session failures emit a named `end` and a stderr diagnostic, with
no global error envelope appended to stdout. Native argument or dispatch errors before
a session starts report on stderr only; Compose keeps its existing error contract.

The runtime emits at most 4 KiB per envelope and waits for the frontend to consume
output. The frontend retains at most 64 Ki characters per unfinished line per
descriptor. Longer lines retain that prefix and discard bytes up to the next
newline, then emit `[truncated]` and continue. A trailing line without a newline
emits `[partial]`; JSON entries also set `truncated: true` or `partial: true`.
A truncated Engine frame can deliver its validated payload prefix before refusing;
that unfinished application line is marked partial. Neither side accumulates
the stream's history. A lifetime pipe ends even an idle reader when its frontend
dies. A slow output consumer may finish draining after the reader exits; the
pipe-exit timeout bounds stalled child-pipe reads, not consumer writes.
Linux fake-runtime and process tests cover framing and cancellation;
actual Engine EOF and provider behavior require Apple Silicon acceptance.

## Finite service logs

An already running authored foreground owner supports `logs SERVICE --no-follow`
on macOS. `--tail` defaults to 200 and accepts integers from 1 through 1000;
`--json` returns separate stdout/stderr strings and a truncation flag. Plain output
preserves those two streams. Pretty formatting and time/query filters,
profiles, environment overrides and multiple service selections refuse before any
input or runtime operation. This is a finite log-read capability, not full logs parity.

The read uses the existing authenticated native control socket and exact admitted
service/container, guest boot and run receipt. It refuses a dead/wrong owner,
changed authored project/local/source-envelope files, changed frontend mapping,
resource replacement or a container restart during the read. The live owner keeps
value-free input identity/hash pins; it does not reacquire managed values. Source
mounts and persistent-data bindings retain their existing current ownership checks.

Log tails use the Engine's existing limits: at most 1000 lines, a 4 MiB response
transport bound, and 16 KiB of JSON-encoded text per output stream with explicit
truncation. One 15-second observation budget covers the Engine, source and storage
guest checks, within the existing bounded control reply. Cancellation or incomplete
child/output settlement
withholds the result; it never stops the foreground owner or retries a query. Logs
may contain application values and are returned only to the requesting caller;
they are never journaled or included in refusal diagnostics. A stopped candidate
runtime refuses with `E_DOCKER_UNAVAILABLE` ("Native runtime is not running; no
service logs are available.") and exit 1. Offline controls do
not qualify a live provider or application log behavior.

## Finite service exec

`exec SERVICE -- COMMAND ARG...` sends one command to an already running authored
service through its authenticated foreground owner. Arguments are literal, including
empty arguments, spaces and shell characters. `--workdir` selects an absolute guest
directory; the service's user and authored literals remain in force. Without
terminal input and output, stdin is closed and no TTY is allocated. Env/profile overrides,
multiple services and JSON formatting are unsupported. No shell is inserted.

The command gets the same managed env as the service process: env-layer values,
secrets and `env_ref` remaps for that service, resolved now with the env and
profile selection the run started with, under the names startup delivers. Another
service's values are never sent. With format 2, Hack authenticates the
original layer, scope and key before applying any remap. Multiple
destinations for one source count once in the startup fingerprint.
The Rust CLI sends the values in a private request bound to the review,
run and service. For terminal exec
a separate socket carries the frame so the terminal stays available to
the user. The owner delivers the values to the service's env launcher on
private stdin. They never appear in arguments, logs, receipts or errors.
The owner rechecks its selection before each Engine step until the values are
released, so a selection that changes on the way never starts the command. A
service without managed values, or a project without env layers, runs as before.
A ready run with env layers, including eligible local layers in the primary
checkout, whose selection is missing
(startup records it after readiness) refuses with `E_LIFECYCLE_FAILED` before
anything is sent; retry once startup finishes, or run `hack restart`.
If the service started without the env launcher (its env changed after `up`), its
launcher is from another Hack build, or its owner predates this delivery, the exec
refuses before it runs and names `hack down`, then `hack up`.

The owner verifies the admitted service, full resource ownership, guest boot, image,
container start generation and current source/data bindings before each exec
transport and after completion. The current input and hook permit remain pinned.
A changed owner, member, source or container restart withholds the result. This does
not start, restart or recover a project.

One 30-second observation budget includes identity proofs and the Engine's existing
single exec create, attached start and completion inspection. Known completion
preserves the command's exit code and binary stdout/stderr, with up to 1 MiB per
stream and an explicit truncation notice. Cancellation or timeout settles the local
request but cannot prove guest command termination. Unknown guest completion
admits no command output and warns that effects may have occurred. Once a validated
completion is being written, cancellation returns 130 and prevents remaining writes;
already-written bytes cannot be retracted. No request is replayed and the foreground
project is not stopped. Inspect the service before
deciding whether another command is appropriate. Offline controls do not qualify
installed native exec or live application behavior.

## Interactive service exec

When stdin and stdout are terminals and Hack is in the foreground, `hack exec SERVICE -- /bin/sh` opens a
TTY session. `HACK_NO_INTERACTIVE=1` selects the finite path instead. The shell is
explicit: Hack never inserts one. Authored commands get the service's managed env
as the finite exec does; the terminal child writes the values to the session's own
stream before relaying the terminal, so the owner never receives them. The authenticated owner checks the same service and generation,
creates and starts the exec, then hands its connected Engine stream to the native
terminal child. The owner remains available for `down` and `restart`; no mutation
lease is held during the session.

The native home holds at most 1024 **uncertain** sessions across all projects.
A normally closed stream plus a validated Engine exit retires its receipt silently
and returns the command's exit code. Successful commands do not accumulate receipts.
If retirement bookkeeping fails, the validated exit code is preserved and the
remaining receipt is reported for reconciliation.
Use `hack exec-sessions` for a read-only, lock-free listing of service names, run IDs
and session IDs; it retries a changing directory snapshot at most three times,
then names `session_store_changed` instead of claiming corruption. It creates no state and prints no command or environment values.
Use `hack exec-sessions --reconcile` to clear only proven exits, exact container
absence or stopped-boot evidence. It prints the current count and IDs remaining,
including when its bounded reconciliation cannot finish. An intent without an
exec ID needs exact container absence or stopped-boot proof. `hack down` for the
affected project is the fallback. A full home names both listing and reconciliation.

The initial terminal size is supplied before the guest command starts.
If the host reports an unknown (zero) dimension, Hack uses 24 rows or 80 columns
for that dimension until the terminal supplies a size.
Terminal output combines the command's stdout and stderr. Ctrl-C, Ctrl-Z and other
terminal bytes go to the guest PTY; window-size changes are forwarded. Docker's
Ctrl-P Ctrl-Q sequence disconnects the transport. Disconnecting does not prove
that the command or its descendants stopped. The native child restores terminal
attributes on exit or frontend loss; the frontend has a second snapshot for native
child failure. If restoration fails, Hack names `stty sane` as the repair.

Before create, Hack durably records a value-free session UUID bound to the exact
owner, run, boot, container and start generation; it records the exec ID before
start. A known refusal before create dispatch withdraws only its own intent;
uncertain dispatch retains it. Neither operation is replayed. Normal stream
closure and a validated exit for the exact exec, container generation, owner and
boot retire the receipt. EOF alone, a failed inspect, frontend/native process
loss and uncertain create/start outcomes retain evidence. The diagnostic queries
only the attempted session UUID; pre-intent refusals do not list old sessions.
Late errors preserve that UUID, and reports use the current evidence after
reconciliation. A changed boot alone is never proof. Receipt bookkeeping failures
do not block container cleanup; cleanup reports any evidence remaining in the
native home.

Terminal restoration blocks SIGTTOU on the restoring thread so it can finish after
the shell reclaims the foreground. If the shell immediately starts another raw-mode
job, a late restoration can still race that job's termios change.

A malformed or truncated descriptor handoff also retains the receipt and refuses
without replay. The receiver closes only descriptors present in the copied reply.
On macOS, the kernel may install additional descriptors whose numbers were omitted
by truncation; the short-lived native child releases them when it exits.

![Interactive session states](../diagrams/interactive-session.svg)

The [diagram source](../diagrams/interactive-session.mmd) and
[model coverage](../../tests/models/tla/interactive-session/COVERAGE.md) name the
guards and finite proof limits. Retirement is also allowed from any earlier
intent-bearing state once the same exact cleanup proof holds.

The PTY fixtures qualify local input/output, cancellation, private delivery and
restoration boundaries. Real Engine job control, detach keys, macOS descriptor
handoff, down/restart during a session and VM loss require the real-VM acceptance
run described in the [candidate guide](../guides/native-candidate.md#interactive-exec-acceptance).

## Finite one-off service run

`run SERVICE -- COMMAND ARG...` sends one command to the authenticated foreground
owner of a running authored project, which runs it in a fresh one-off container
rather than inside the service's running member. The owner derives the container
from the exact admitted member it inspects: the same immutable image, the member's
effective environment, entrypoint, user and working directory (`--workdir` selects
an absolute guest directory instead), the same dropped capabilities and process
policy, and the member's network namespace, so the command reaches the project's
other services exactly as the member does. The one-off never joins a project
network as its own endpoint, never carries the service alias or canonical member
name, and never registers as the service's member; `ps`, `logs` and `exec`
continue to observe the original member. Arguments are literal, including empty
arguments, spaces and shell characters; no shell is inserted. Stdin is closed and
no TTY is allocated.

The command gets the same managed env as `exec`: env-layer values, secrets and
`env_ref` remaps for that service, resolved now with the env and profile
selection the run started with, under the names startup delivers. Another
service's values are never sent. The owner receives a private request
bound to the review, run and service. The owner runs the one-off behind the member's own env
launcher: its entrypoint is the launcher, then the entrypoint the service
started with, and the command replaces only the service's command, as Compose
`run` does. The one-off mounts only that launcher, read-only, and is created with
a once-only stdin that the owner attaches before the start. After the start and
one more selection check, the owner writes the values to that stdin and closes
it; the launcher reads them and only then starts the command. The values never
appear in the container's configuration (`Config.Env` holds only the member's
own public environment), arguments, logs, receipts, records or errors. The owner
keeps the entrypoint and command each service started with in memory from its
own start, and requires the live member to match them exactly. A service without
managed values, or a project without env layers, runs as before. A ready run
whose project has env layers but whose selection is not recorded refuses with
`E_LIFECYCLE_FAILED` before anything is sent, as `exec` does.

When the values cannot be passed, the one-off refuses before any record or
container with `E_LIFECYCLE_FAILED`, status `not_run`, and says nothing ran:

- `graph_authored_run_environment_unsupported`: the service started with env
  values but none were resolved now; its launcher is from another Hack build;
  it also mounts env files; or its owner predates one-off values (the owner
  refuses the request before accepting it).
  Run `hack down`, then `hack up`; for env files, use `hack exec` instead.
- `graph_service_exec_environment_changed`: the service has env values that it
  did not start with, for example after `hack env set`. Run `hack down`, then
  `hack up`.

The owner verifies the admitted service, full resource ownership, guest boot, image,
container start generation and current source/data bindings before each create,
start, wait, log read and removal transport and after completion. It publishes a
value-free pending record for the one-off before the create effect and discards it
only after the one-off's proven removal. A one-off whose member carries a live
source or persistent data (`graph_authored_run_mounts_unsupported`), or any mount
other than its env launcher, refuses before any effect; its container would
otherwise need its own admitted bindings. An omitted command, `--profile`, `--env`,
service subsets, `--json`, detached execution, TTY or interactive input refuse
before input acquisition or any owner request. This does not start, restart or
recover a project.

One 30-second observation budget covers the identity proofs, the create, start and
completion wait, a bounded log read and the forced removal. Known completion
preserves the command's exit code and binary stdout/stderr, with up to 1 MiB per
stream and an explicit truncation notice. A timed-out, interrupted or unproven step
withholds output and keeps the one-off container and its pending record; the next
whole-project `down`, or `down --recover` for a dead owner, removes every recorded
one-off before it stops the canonical members, and a record whose container is
already absent is discarded without effects. A recorded container whose labels do
not match the exact run, review, owner and token is never removed. Cancellation
settles the local request but cannot prove guest completion; once a validated
completion is being written, cancellation returns 130 and prevents remaining writes.
No request is replayed and the foreground project is not stopped. Portable
stand-in and fake-engine controls cover the derivation, the launcher config, the
order of checks before the values are released, the record lifecycle and reap
ordering; installed native run, the engine's stdin attach and live application
behavior remain separate gates.

## Finite host lifecycle hooks

The experimental foreground frontend admits typed `host.up.before`, `host.up.after`,
`host.down.before` and `host.down.after` commands. Every phase and selected host
environment binding is checked before the first hook. Unsupported workload capabilities still refuse; no intent is
stripped to make the graph acceptable. Normal standalone `graph native plan`, `run`
and `serve` continue to refuse host intent. The frontend alone uses an explicit
version 3 private source envelope and immutable finite-hook permit. Existing graph
receipts and source version 2 keep their meanings.

`up.before` runs after pure native capability review. The frontend then reacquires
input and managed environment selection and performs a fresh native review before
starting workloads. Hook selection, project, source/worktree policy and selected
profiles and authored semantic identity must remain identical. Managed bindings are
reacquired without authorizing a changed workload declaration. `up.after` runs after authenticated native readiness;
current readiness and inputs are checked again before publishing frontend readiness.
The original configured startup budget includes both phases. Commands retain ordered
exec/shell, cwd, environment target, unset and inherited-terminal semantics through
the existing supervised shell owner.

For a ready finite-hook generation, ordinary whole-project `down` contacts the live
foreground owner using a private per-run capability. Ctrl-C makes the same stop
request. `down.before` must succeed before native shutdown starts; a failed phase
leaves the supervisor and runtime live and cannot be replayed. A second interrupt
explicitly cancels the finite hook and requests exact native cleanup. `down.after`
runs only after authenticated native Removed and successful `down.before`. Down
hooks have no new arbitrary duration ceiling; the shell owner supervises cancellation
and process-group settlement. A down client timeout does not replay or cancel the
foreground operation. Detached startup and service subsets remain unsupported;
whole-project `restart` issues this same stop request before its fresh start.
Known nonzero `down.after` completion reports failure after retiring the stopped
generation. Unknown completion keeps the frontend bindings and hook intent together;
it cannot silently make a new generation eligible.

A distinct private hook owner records intent before each phase, captured child groups
and known completion after child exit and group absence. Commands, values and raw
errors are never journalled. Unknown completion blocks a new generation. Explicit
dead-owner recovery performs no hooks or credential acquisition: the existing native
owner first proves exact Removed, and only fully completed, unchanged hook records
may retire. An interrupted host phase, pre-ready hook-only attempt or ambiguous child
retains evidence and requires separate resolution; no automatic hook replay or
inferred completion is supplied.

Portable controls and synthetic runtime acceptance are distinct from live provider
acceptance.

## Supervised host processes

The native foreground frontend also admits normalized `host.processes` with startup
`up` and exit `stop_on_down`, using the same Hack lifecycle mux controller as the
ordinary CLI. Processes start after successful `up.before` and remain owned through
workload readiness. After exact native Removed, the frontend stops its captured
process groups before `down.after` and retires their owner only after known stop.
Startup keeps the configured startup deadline; a running process has no added
duration ceiling. This slice requires tmux because its existing backend supplies
the captured group identity needed for stop. tmux is the only multiplexer in v5.

An explicit private source-version5 permit binds the frontend owner, run, project,
branch, semantic selection and process-owner/ready documents. Ordinary standalone
native graph commands still refuse host intent. Source version3 finite hooks and
native receipt versions2–5 retain their meanings. This capability refuses live-source,
persistent-storage and owned-topology intersections before effects.

Commands, cwd and managed values reach the supervised client through a private
one-use local socket. The mux command contains only the internal client and opaque
socket path; managed values are not placed in argv, mux environment or journals.
Compiler-verified HTTP(S) host-binding references resolve to loopback only for host
context, or to an explicit external hostname. Workload/guest, routed and TCP
references remain unsupported until their delivery owners are integrated.

After the foreground frontend is lost while its graph owner still serves a
hook or host-process project, plain `hack down` takes over that frontend's stop.
It proves the frontend gone, from the exact owner incarnation in
the graph-child record (version 2) or, for a version 1 record, from the
frontend's interrupted admission lock and the owner's authenticated status for
this run and native home. It holds the recovery and mutation locks, reacquires
the run's inputs with the same hook selection and semantic identity, and runs
`down.before` through the same journal records (intent, child groups, known
completion); a Ctrl-C during a hook cancels it, as during the frontend's own
stop. A failed
phase, or one not run because the hook selection or authored identity changed,
vetoes the stop and never runs again; the next `down` then stops without down
hooks. Unknown completion still blocks, as for the frontend. A takeover writes a
private mark before the owner's cleanup; only a marked run resumes from the
removed receipt after an interruption. The mark is written once the owner
answered its cleanup, which it does only after retiring its publication. The owner's own authenticated cleanup,
the token-bound host-process stop and `down.after` follow, and the recovery
retires the frontend's records from the owner's removed reply. `down
--recover` performs no hooks and refuses a live owner, naming plain `down`.

Dead-owner recovery first proves the exact native Removed result, then uses the
saved complete process metadata and current controller token to stop only the
captured groups. A missing session requires those groups already absent; a PID
alone never authorizes a signal. Changed metadata, foreign tokens or an interrupted
launch without a complete ready/state pair retain evidence and cannot replay the
process or hooks. These checks run real child processes; they do not cover
tunnels, guest access or routing.
