# Try native on Apple Silicon

Start here: [1. Install](../install.md) · [2. First project](../getting-started.md) ·
[3. Upgrade](../upgrade.md) · **4. Try native**.

Native is a preview for Apple Silicon Macs using bundled **Hack VMM**
(`hack-vmm` with `libkrun`). Published stable Hack (`v4.3.1`) uses Docker
Compose only. Today, the native preview ships through the separate `hack-next`
v5 candidate channel (`v5.0.0-next.38`), installed under `~/.hack-next` without
editing `PATH`. On Apple Silicon macOS, invoking
`"$HOME/.hack-next/bin/hack-next"` (abbreviated `hack-next` in prose below)
selects **native unless overridden** with its receipt-owned homes — pass
`HACK_RUNTIME_BACKEND=compose` to run the same candidate on Compose (shares
`~/.hack` with stable; stop stable `hackd` first). On Linux, `hack-next` uses
Compose only. Standard v5 builds with [automatic selection](../install.md#check-the-selected-engine)
can choose native on an eligible Apple Silicon Mac. A project with Compose
data stays on Compose unless you explicitly choose another engine.
Use a disposable project with synthetic data. Native does not
move Compose/Docker volumes or support every Compose feature. Project config
format (`.hack/hack.config.json` vs `.hack/docker-compose.yml`) and
`runtime.engine` (`compose` vs `native`) are separate choices; do not run
`hack config set runtime.engine native` with stable `v4.3.1`. Read
[the limits](limits.md) first.

```mermaid
---
title: Native start and return
---
stateDiagram-v2
  direction TB
  [*] --> Unprepared
  Unprepared --> Prepared: setup with consent
  Prepared --> Review: preflight
  Review --> Blocked: blockers or incomplete
  Blocked --> Review: fix and rerun
  Review --> Running: ready and up succeeds
  Review --> Inspect: up fails
  Running --> Stopped: down
  Inspect --> Stopped: cleanup confirmed
  Stopped --> [*]: choose Compose
```

## Prepare the runtime

Install the `v5.0.0-next.38` candidate first ([Install a Hack prerelease](install.md)).
Because `hack-next-install.sh` does not edit `PATH`, invoke the candidate
launcher directly as `"$HOME/.hack-next/bin/hack-next"` (prose shorthand
`hack-next` below refers to this path). On Apple Silicon macOS, that launcher
selects the native engine unless overridden (`HACK_RUNTIME_BACKEND=compose`)
with its receipt-owned homes, so you do not need to edit `runtime.engine` (and
must not write `runtime.engine` using stable `v4.3.1`).

For a standard v5 build, check `hack config get runtime.engine --json`
in the checkout first. If it selects native, use that build’s `hack` for
setup and for every project command. A candidate home and a standard
runtime home hold separate data.

Prepare the bundled Hack VMM runtime once for this candidate home:

```sh
"$HOME/.hack-next/bin/hack-next" native setup
# Noninteractive downloads need explicit consent:
"$HOME/.hack-next/bin/hack-next" native setup --accept-downloads --json
```

Setup shows file sizes, download hosts, hashes and locations, then asks once for
consent. Check the list for the [pinned build tools](setup.md#the-image-builder).
A matching release can add missing tools to an existing home with
`native setup --accept-downloads`.
A matching install is checked and reused. For the .38 preview, noninteractive
`up` refuses until setup is complete; interactive `up` can offer setup with the
same consent and continue after success. For offline inputs or an interrupted
download, use [setup and recovery details](setup.md).

`hack-next` keeps its receipt-owned home and refuses a differing
`HACK_NATIVE_HOME`. For manual bundles and moving homes, see
[home selection](setup.md#manual-homes).

## Check before starting

Check which project file you have. For a native-format file with
`schema_version` in `.hack/hack.config.json`, run
`"$HOME/.hack-next/bin/hack-next" config validate` in the checkout and follow
[the native-format commands](authored-commands.md). Validation alone cannot
confirm runtime setup or start the VM.

The preflight below is for a project with a Compose file. Run setup first.
`hack upgrade check` reviews configuration but cannot establish runtime readiness.

On `next`, an Apple Silicon build with the matching Direct VM components
can start a new, eligible Compose project without preparing the shared pool.
Grant source access first. A writable share lets services change files in
your checkout, including ignored files. Review the [sharing settings](setup.md#https-routes-and-source-sharing)
and [Direct VM limits](limits.md#direct-vm-projects) before you start.
An existing project keeps the runtime that owns its data.

For a local Dockerfile, put the context inside the project and keep
environment files outside it. A Direct VM build needs the pinned BuildKit
archive. Its `RUN` steps must work offline. After changing the build
inputs, use `hack down` followed by `hack up` to replace the image.
A live `hack restart` reuses the image and refuses changed inputs.
See [Direct VM build limits](limits.md#local-dockerfile-builds).

Use `hack pull` to refresh the images for a Direct VM project while you
have registry access. It caches the selected service images on the host,
then the external base images needed by the selected Dockerfile targets.
It skips inactive profiles and unused stages. A target built only from
`scratch` needs no base image. Use `hack pull --json` to see the verified
archives in `data.images`.

With `HACK_NATIVE_BUILDS=0`, a new project with an active `build` service
uses the shared pool for `hack pull`. A project already using a Direct VM
stays on that engine. Unset the variable to refresh its build bases.

Hack saves each tag after it verifies the corresponding archive. If the
download or verification fails, Hack keeps the previous selection for
that tag. An interrupted pull can leave some tags updated, even if the
command didn't print a result. Run `hack pull` again to finish the refresh.
If the registry rate-limits the pull (HTTP 429), Hack stops without
retrying. Wait before running `hack pull` again.

The pull leaves running services and their profile selection alone. It
does not build images, start a VM or enroll the project. For a new project
with a Dockerfile, prepare the [image builder](setup.md#the-image-builder)
first. You can then use `hack up -d --offline` with the same inputs while
the archives remain cached.

The shared pool needs 58 GiB of free disk and 10 GiB of available memory on first start
([what the native engine needs](../install.md#what-the-native-engine-needs)).
The same disk check can apply after an upgrade, rollback or interrupted
stop. The `native start capacity` check in `hack doctor` covers the shared
pool only. An eligible [Direct VM](limits.md#direct-vm-projects) can start
even when this check warns about free disk space. `hack up` verifies the
pool again before using its smaller 16 GiB reserve.

```sh
"$HOME/.hack-next/bin/hack-next" doctor --native-preflight --path /absolute/project
```

Native `hack up` selects Compose profiles as Compose does: `--profile`, else
`COMPOSE_PROFILES` in the managed env (for example `.hack/hack.env.default.yaml`),
else in the shell (a `COMPOSE_PROFILES` stored as a secret selects nothing).
Preflight selects them the same way, so without `--profile` it reviews the services
a fresh `up` starts. A run that already exists keeps the profiles it started
with. If the environment now selects other profiles, review the saved
selection first. On the shared pool, changing it requires
`hack down --remove-data` (this deletes the data volumes) and `hack up`.
Direct VM projects keep the saved profiles after `hack down` and refuse
`--remove-data`.
Preflight reads the Compose project and lists blockers with fixes. It starts no VM or service. Continue only
when there are no blockers **and** the report says `Runtime review: completed`.
The runtime setup item must also say ready. In JSON, this means `ready: true`
and `runtime_review.status: "completed"`.
An exit of 0 alone is not enough: runtime review can be skipped or unavailable.

If blocked, fix the named field and rerun. For a project that already runs on
Compose, [Run an existing Compose project on native](existing-compose-project.md)
collects the usual fixes. Do not remove a check or delete state
to force a start. Keep the project on Compose if it needs unsupported behavior.
See [Troubleshooting](../troubleshooting.md) and [the preflight reference](preflight.md).

The [environment-file rules](../../native/environment-files.md) explain which
env files native reads, which declarations refuse and how to fix them.

## Start, check and stop

```sh
"$HOME/.hack-next/bin/hack-next" up --detach --path /absolute/project
"$HOME/.hack-next/bin/hack-next" ps --path /absolute/project
"$HOME/.hack-next/bin/hack-next" logs api --no-follow --tail 50 --path /absolute/project
```

Replace `api` with a service in your project. In a terminal you can also run
`"$HOME/.hack-next/bin/hack-next" tui --path /absolute/project` to watch
the services and logs together. Press `?` for the keys. Selecting a service
filters the log view. The start, stop and restart keys act on the project.

Start still checks images, source
sharing, credentials, ownership and readiness. Preflight does not prove these.
If writable source sharing asks for consent, review the exact source roots and
[sharing limits](full-reference.md#explicit-writable-development-source) before
opting in. Check the app and saved data yourself; a running VM is not acceptance.

### Direct VM projects in the Rust CLI

A standard Apple Silicon build with the Direct VMM project runtime can
start eligible Compose files in a dedicated VM. This applies to new Native
projects using supported images and networks. Enable shared source in
Native setup first. The guest runs services without Docker. Existing
projects keep their Compose containers or Native pool data. Choosing
another engine does not copy volumes.

The CLI checks ownership **before** choosing a VM. With automatic engine
selection, Hack may need the selected Docker daemon to identify existing
Compose containers and volumes. Restore access if that check fails. If
you already know which engine owns the checkout, you can select the engine
explicitly. Check the checkout, branch and runtime home before you do.

Run `hack up -d` and check `hack ps --json`. Use `hack logs api --no-follow`
for recent output. Replace `api` with a running service name. With matching
stream support in the Rust CLI, runtime and guest, you can also run these
commands.

| Command | What it does |
| --- | --- |
| `hack exec api --no-interactive -- pwd` | Run a bounded command inside the service. |
| `hack exec api -- /bin/sh` | Open a shell when the image includes it and input and output are terminals. In `hack tui`, select the service and press `i` for the same shell. |
| `hack run api -- pwd` | Run a separate command from the service image with a fresh writable layer. The service’s approved mounts still point to shared data. |

A one-off run inherits the saved environment and profiles. Restarting or
stopping its service ends the one-off. Older builds can refuse an
attachment or a one-off when the guest lacks the required capability.
With the matching builder, a Compose project can also build local images.
See [the image builder](setup.md#the-image-builder) before the first start.

Use `hack restart` to restart services in the running VM. Use `hack down`
to stop the VM. The next start reopens named volumes in the same checkout,
branch and Native home. If startup is interrupted, check `hack ps` before
retrying. Hack will not replay a Direct VM operation in the shared pool.

### Projects using the shared pool

`hack up` starts the native VM itself when it is not running. This holds for a
Compose-format project and for a native-format one (`hack.config.json`). In a
home that has no VM yet, the first `hack up` creates the VM, which takes longer
than a later start. A VM that was stopped is started again as it was created. A
native-format start says which of the two it does, in one line ("The native
runtime has no VM yet; creating and starting it for this project. The first
start takes longer." or "The native runtime is not running; starting it for this
project."), and `up -d` reports `Pool: ready` once the VM is up.

A native-format project's first start in a home without a VM creates the VM
with at least 16 application bridge sockets and eight host dependency sockets
even when the project has no route (see [other limits](limits.md#other-limits)).
It attaches the project's source share only when a service or job mounts
project source and this Mac grants source sharing (unlike a Compose-format
start, which can restart an idle pool to add a missing share; see
[HTTPS routes and source sharing](setup.md#https-routes-and-source-sharing)).
An existing VM is started unchanged for native-format starts; Hack keeps the
existing VM size and shares and does not resize or re-share it for a start. If
the VM cannot be started, nothing of the project is started
and `up` fails with `E_STARTUP_INCOMPLETE`: "The native runtime could not be
started (<code>), so this project was not started.", then the runtime's reason
when it gave one, and `hack doctor` as the next command. `up -d` and
`up --json` report the same line. A Mac short of free disk or memory is refused
in the same words for both formats (see below).

A native-format start can also fail after the VM is up. `up` then says what the
start left behind and, on the next line, the cause the runtime named:

```text
E_STARTUP_INCOMPLETE: Native authored startup failed (graph_image_not_loaded); stage runtime; exact native cleanup was confirmed. Values omitted.
Service web: image sha256:… is not loaded in the native VM, and an image named by its content ID cannot be pulled. Name the image by tag or as name@sha256:<digest> in the project configuration; the start then pulls it.
```

A VM that was created without room for a route or a published port says
"Runtime: The pool has no application bridge capacity." and how to start in a
new native home. `up -d` and `up --json` print the same code and lines, and
`--json` carries the cause in `error.detail.cause`. "Native detached startup
was not confirmed" is left for a background start that ended without reporting
anything: run `hack ps` to see what it left.

A native-format project names each service's image in one of four ways:
`name:tag`, a name with a registry host (`ghcr.io/org/app:1.2`),
`name@sha256:<digest>`, or a `sha256:` image ID. Before `hack up` starts any
service, it looks for each tag or digest in the VM and pulls the ones that are
missing, as a Compose-format project on the native engine does. An image that
is already in the VM is not pulled again. The first start in a new VM pulls
every image, so allow time for it. `up` says "Resolving 2 image references."
When it starts to download an image it says "Image busybox:1.37.0: not in the
native VM; pulling it.", and it gives each image one line when it is in the VM,
"Image busybox:1.37.0: ready, resolved to sha256:…", which shows the exact
image a tag stood for; `up -d` prints the same lines. A start that downloads
nothing prints no "pulling it" line.

A tag can move: the registry can point `app:1.2` at a new image. Hack asks the
registry about a tag at most once in 24 hours. Inside that time `hack up` runs
the image it found last and asks nothing. After it, the next `hack up` asks
once and pulls the new image if the tag moved. If the registry cannot be
reached then and the image is already in the VM, the start uses that image.
`hack up --refresh-images` asks now, and `hack up --offline` asks nothing and
refuses an image that is not in the VM. `HACK_NATIVE_IMAGE_TAG_TTL_SECONDS`
changes the 24 hours (`0` asks on every start; see
[mutable image tags](https://github.com/hack-dance/hack/blob/next/docs/guides/native-candidate.md#mutable-image-tags)).
A `name@sha256:` reference cannot move, so it is not asked about again once it
is in the VM.

For a private registry, sign in with `docker login`. The native engine reads
that sign-in and keeps no credential of its own. If an image cannot be resolved
(not found, no network, access refused, rate limit), nothing of the project is
started and `up` fails with one line per image that names the services, the
image and the cause, for example "Service web: image busybox:9.99 was not found
in its registry; check the name and the tag (registry_image_not_found)."
`hack config validate` and `hack doctor` check the form of each image without
contacting a registry. A service that sets `pull_policy` is refused
(`native_image_pull_policy`): remove the field, because a missing image is
pulled and a present one is used as it is.

If a service's own process exits before the start is ready, for example because
its command names a script that does not exist, `up` stops the failed start and
fails with `E_SERVICE_EXITED`. The message names each service and its exit code
("Service app exited with code 1 during startup"). An exit with code 0 before
readiness is reported the same way. This applies only when the exit is the
start's first failure: if another service failed first (for example a database
that never became healthy) and a dependent service then exited, `up` reports the
first failure and still prints each failed service's last lines.
With `--json`, `error.detail.services` lists
each service's `name` and `exitCode`, and `error.detail.nativeCode` keeps the
runtime's own code. A foreground `up` also prints each failed service's last
output lines with managed values redacted. A detached `up` never carries service
output, so run `hack up` without `-d` in a terminal to see them.

If the Mac lacks the disk space or memory to start the shared pool, `up`
reports the shortfall before booting it. For example, "Free disk is 55.7 GiB.
The first pool start needs 58 GiB free". Free the space or memory in the
message and retry. Keep the VM files and receipts. Hack can still reuse
existing disks even when it asks for the full 58 GiB.
`hack doctor` reports `native start capacity`, and
[What the native engine needs](../install.md#what-the-native-engine-needs)
lists the requirements. With `--json`, `error.detail.nativeCode` is
`admission_rejected` and `error.detail.admission.reasons` lists each reason:
its `kind` (`disk`, `memory`, `memory_pressure`, `thermal`, `swap`, `load` or
`host`) and, for disk and memory, the byte counts (`freeBytes` or
`availableBytes`, `requiredBytes`, and for the full disk check
`existingPoolRequiredBytes`).

For a native project backed by a Compose file, use `hack up redis` or pass
several service names to start that selection and its `depends_on` dependencies.
Hack adds them to the current run if the project is already up. Running services
keep their container IDs and publications, and `hack ps` shows the combined run.
`hack up redis --json` uses the same lifecycle fields as a targeted Compose
start. An unknown service returns `E_SERVICE_NOT_FOUND`.

A later plain `hack up` starts the other active services. An already-owned
stopped service starts again. Running services keep the settings they started
with. Hack reports a warning if a selected running service's Compose declaration
changed. On native, use `hack restart` to apply those changes. An instance started
with `up -d` restarts in the background. For Compose-file projects the command
returns once the containers have started, while HTTPS routes finish warming. Use
`restart --wait` to wait for readiness. A foreground instance restarts in the
terminal. If the owner is
still warming or starting another selection, a second targeted start returns
`E_NATIVE_STILL_STARTING` through the owner. Use `hack ps` to check its progress
and retry.

A targeted start sends the owner a review of the whole Compose file. If that
review no longer matches what the run recorded (for example, a running service's
definition or the source changed since the run started), the owner records its
own review of the combined services instead, and `up` warns that it did. The
start still succeeds. A later restore of this run, after a retaining
`hack down`, has to reconcile that review: it refuses when the run uses live
source sharing, carries a source cache scope or has a pending initializer cache
release.

Adding routes or loopback ports requires enough free bridge sockets in the
running pool. Hack checks capacity before recording or creating the selected
services. Adding host relay bindings still requires a fresh graph start.

On failure, the owner tries to remove the new resources and returns previously
stopped services to a stopped state with their routes and loopback ports closed.
A retry can start and publish those services again. If the owner cannot confirm
rollback, `hack ps` reports a degraded run and shows the service states it can
verify. Restart supervision continues for services outside the failed start.
Ctrl-C asks the owner to cancel the append. `up` prints the number of services it
may need to roll back. Its wait budget covers their stop grace periods in sequence,
plus time for the owner to notice the cancellation and finish cleanup. If the owner
confirms rollback, `up` reports cancellation and exits
130. A second Ctrl-C ends the wait while the owner continues cleanup. If the
append committed or `up` stops waiting without confirmation, it reports
`E_NATIVE_START_OUTCOME_UNKNOWN` and asks you to check `hack ps`.

`hack down` cancels the start and stops the whole run, including any service
created midway. The owner can answer after an in-flight image inspection,
volume preparation or container operation settles. Confirmed
`hack down --remove-data` during a service append also cancels it and stops
the run, then removes its owned volumes once the stop is confirmed.
If the add finished or rolled back while you were confirming, nothing is
removed and the project keeps running; run `hack down`, then
`hack down --remove-data`.
If the owner exited, use
`hack down --recover`. Recovery uses the last committed receipt for cleanup
and keeps interrupted writes as evidence. After a retaining `down`, `ps` shows
`stopped-data-retained`. A later `up` selects services from the current Compose
review and reattaches the named data that those services still use.

Which routes start on each engine: on Compose, every route shape the
configuration allows. On the native engine, a native-format project starts with
one HTTP route on the project hostname, to a plain-HTTP port of one of its
services, and with `oauth.enabled` also on the OAuth alias host the
configuration derives (for example `https://<project>.hack.gy` beside
`https://<project>.hack.local`). Both hosts share one bridge slot and one
HTTPS lease, and `hack down` retires both.

A branch instance (`hack up --branch <name>`) of that project starts on the
native engine too, on its own hosts: the configuration qualifies the project
host and the OAuth alias with the branch, so `--branch feature-one` answers at
`https://feature-one.<project>.<domain>` (and
`https://feature-one.<project>.hack.gy` with `oauth.enabled`). A pinned
`routes.origin` stays pinned. The branch instance runs beside the base instance
with its own run, bridge slot and HTTPS lease; `hack down --branch <name>` stops
only that instance, and `hack open --branch <name>` gives its address. A linked
worktree whose branch instance comes from the worktree itself, without
`--branch`, is not served with a route yet.

Not served on the native engine yet: more than one route, another hostname, an
HTTPS service port, an authored alias (`routes.aliases`, `routes.oauth_alias`),
an `open` preference and a linked worktree's own branch instance. `hack config
validate` names each of these under `native_start`, with one reason per cause.

Which readiness checks run on Compose: only `"kind": "exec"`, a command run
inside the container that exits 0 once the service is ready. The format also
accepts `http` and `tcp` checks; the Compose backend does not run them, and
`hack up` refuses the project with `E_NATIVE_PROJECT_UNSUPPORTED`, naming the
service and `readiness.kind`. On the Compose backend `hack config validate`
names them first, under `compose_start` in `--json`. `hack init` writes no
readiness check.

A native-format project can have lifecycle hooks and its one route together.
`up.before` runs first, and a failed `up.before` publishes nothing. `up.after`
runs once the address answers. On a stop, `down.before` runs, the run is
removed, `down.after` runs, and only then is the HTTPS lease released. If the
runtime process that owns the run is killed, `hack up` ends at once and
`hack down` stops the run without running a down hook. A route beside host
processes or host bindings is still refused.

A routed native-format project holds a lease on the shared native HTTPS owner
while it runs. If that lease cannot be released when the run stops, the run is
still stopped and Hack keeps only a record of the lease. The next `hack up` of
that project releases the recorded lease before it starts, and refuses if it
still cannot. `hack down` with nothing else retained releases it too, also after
the pool boot that held the lease has ended, and reports "Released the native
HTTPS lease an earlier run of this project left recorded". If the release is
refused, `hack down` fails with "The native HTTPS lease an earlier run of this
project left recorded could not be released" and keeps the record. The native
runtime must be running for the release: check it with `hack doctor`, then run
`hack down` again.

A routed native-format project is reported ready once its service has answered
one request made through the route with a status below 500. `hack up` asks at
once, so a project that already serves is not delayed, and then four times a
second for at most 30 seconds, or for what is left of the start's time limit.
If no such answer comes, `hack up` stops the project and fails with "The route
https://<host> did not answer within <N> s", the service's port and what the
last request showed; `hack up -d` and `--json` report the same once the cleanup
is confirmed. [Troubleshooting](../troubleshooting.md) lists the three cases
and what to change. A route with an OAuth alias is ready only once both hosts
answered, and the message names the host that did not.

Once it is ready, `hack up -d` ends with the project's address, for example
"https://app.hack.local:8443  up in 3.2s · native", and `hack ps` shows the
same address in the row of the routed service (`ps --json`: `address` on that
item). The port is the machine's native HTTPS port and is left out when it is
443. A project without a route, or a machine without native HTTPS, shows "no
address". With `oauth.enabled` both show the OAuth alias host, the address
`hack open` gives.

`hack open` opens the same address, and `hack open --json` prints it as `url`.
It reads the address from the project configuration and the machine's native
HTTPS port, so it gives the same answer before the first `hack up`, while the
project runs and after `hack down`; it starts nothing and does not check that
the address answers. `hack open web` (the name of the route) gives the same
address. With `oauth.enabled`, `hack open` and `--prefer alias` give the OAuth
alias host and `--prefer dev` gives the project host; without it, `--prefer
alias` is refused because the project has no alias address. A project without a route has no address: `hack open` says "This
project has no HTTP route, so it has no address to open." and exits 1. A route
the native engine does not serve yet, or a machine without native HTTPS, is
refused with the reason `hack up` gives.

On `5.0.0-next.38`, use `"$HOME/.hack-next/bin/hack-next" up` to start a
native-format project for the first time or after a clean stop. On the
`next` branch, `restart` can also start it in either case, with the same
checks and machine settings as `up`. Hack asks before downloading runtime files. With `--json`, Hack
runs the project in the background and prints one result. If setup still needs
your consent, run `hack native setup` first. When the new start reports a
failure, the JSON result includes the reason. If the background process exits
without a report, run `hack ps` to check the project before trying again.

If Hack can’t verify that the previous run stopped, or an interrupted run left
a pending start or HTTPS lease, `hack restart` refuses to start another copy.
Run `hack down` to finish cleanup.

`hack down` in a native-format project that has nothing running and nothing
retained prints "Nothing to recover: no native project state is retained for
this selection; nothing was changed." and exits 0. That is the answer for a
project that was never started and for one that was already stopped, so a
teardown step can run `hack down` in every project. It is also the answer on a
machine that selected the native engine but has no native home yet (`hack native
setup` never ran), for a project with no native run state; `hack down` does not
create the home. The Rust CLI checks the run directory locally for both
`down` and `down --recover`. If the directory is absent or contains only
its marker, neither command needs to contact the VM. For a running project
without host processes or hooks, `down` can ask the current owner to stop it
directly. Hack confirms both the owner's reply and removal of the selected
run records. A lost reply leaves the outcome unconfirmed. Hack never repeats
a stop request automatically. A saved lease, incomplete startup or unfinished
recovery still goes through the full stop or recovery checks.

On the `next` branch, if `up` or `restart` stops a running startup process
because its deadline expires before Hack confirms readiness, the JSON error can include
`error.detail.cause.code: "native_startup_timeout"`. A specific runtime or
route error takes priority. Check `hack ps` and the reported startup outcome.
For slow starts, check `native.startTimeoutSeconds` (60–300 seconds).
`HACK_COMPOSE_STARTUP_TIMEOUT_MS` overrides this setting for the invocation.
A longer timeout cannot resolve a storage operation whose result is unknown.

If a native pool stop reports `guest_identity_mismatch`, Hack retains the
current stop phase and refuses to stop the provider. Check runtime status
before attempting recovery.

`hack down --json` and `hack down --recover --json` print one result on stdout,
in the shape a Compose-file project's `down --json` has, with one more field:
`data.outcome` is `stopped`, `recovered`, `start_retired`, `lease_released` or
`nothing_retained`. The notes above go to stderr. See
[Scripts and JSON output](../guides/machine-output.md#the-native-down-result).

Older `hack-next` versions cannot read these run receipts. Run `hack down`
before you roll back.

**Build base registry refusal (`registry_image`).** Foreground and detached
starts can report `Image unavailable: could not resolve build base` when the
registry cannot resolve a Dockerfile base. Check the reported reason, restore
registry access, then retry `hack up`. `Already present` lists images Hack
confirmed in the running guest. It does not confirm that the named build base
can be resolved offline.

Use
`hack exec api -- /bin/sh` from a foreground terminal for a live shell.
Terminal stdin and stdout are required; redirects or `HACK_NO_INTERACTIVE=1`
select finite exec, which waits up to 30 seconds; with fresh per-command values, a command that
finished on a busy host still returns its output and exit code. Use the matching runtime, and restart old managed-env
launchers if requested.

To work in your checkout instead, use `hack host shell --scope api`.
It opens a login shell at the project root with the selected environment.
[Choose where a command runs](../guides/run-commands.md) explains the host
and container address settings.

After an uncertain exit, run `hack exec-sessions` in the same native home.
The listing shows the service, run and session IDs and whether the runtime
recorded the exec. It omits command arguments and environment values.
`hack exec-sessions --reconcile` clears only sessions with proof of exit,
container absence or a stopped boot. If reconciliation is incomplete, it
prints the remaining evidence and exits with status 1. Follow the
[recovery instructions](https://github.com/hack-dance/hack/blob/5002cf87bb50686b17ceae8a4c835f524ee1b3a5/docs/guides/native-candidate.md#normal-native-exec).

### Check readiness and retry a failed start

Native `up`, `up --detach` and `up --json` return once every container has started;
the closing line counts the routes still warming, and `--json` says
`readiness: "warming"`. `up --wait` returns once every service is ready, every route answers
and the service behind each published loopback port has accepted a connection. The foreground
"All services ready" line waits for the same checks. A port whose host listener is bound
before the service listens is still warming; if the service never accepts within the start
budget, `--wait` fails and names the port.
`up.after` hooks run at started: a hook that calls a project URL needs `--wait`.
`hack exec` and `hack run` wait for ready on their own; `hack open` does not.

If a service fails after `up` returns, Hack stops the run and retains the data.
`ps` names the service and the cause. `ps --json` lists it in `failed`.

On `5.0.0-next.38`, an immediate retry can return `E_STARTUP_INCOMPLETE`
while the previous start is still stopping. Fix the service error, check
`"$HOME/.hack-next/bin/hack-next" ps` in the same project and branch,
and retry `"$HOME/.hack-next/bin/hack-next" up -d` after the previous run stops.

On the `next` development branch, you can retry a whole Compose project
on native during cleanup. Once `up -d` detects the failure, it waits up to
35 seconds for the previous run to stop. A successful retry reports the
previous failure once. If Hack cannot confirm the stop, check `ps` and
retry in a few seconds.

The detached summary shows the HTTPS route URL while it warms. With no HTTPS route, it shows a published loopback address if available.
It prefers a confirmed port when available. While ports are warming, it shows where the first reviewed port will listen.
During startup, `hack ps` shows verified loopback publications, and
`hack open <service>` can open a service with one verified loopback address.
Other services can still be starting. If the start fails or is cancelled,
the owner retires the ports it has already published. HTTPS requests can succeed once the frontend is ready.
Once HTTPS is ready for a project, starting or stopping another project in the
same native home leaves its routes available.

If `ps` reports `process_identity_unavailable`, it could not verify service status.
Run `"$CANDIDATE" doctor` to inspect the pool. If the VM exited,
`"$CANDIDATE" native recover` recovers the selected home.

If the VM provider exits unexpectedly, run `"$CANDIDATE" up -d` again to recover the
project with its data retained. The new start owns the replacement boot and
keeps its HTTPS routes and loopback ports served after recovery.

During a detached start, stderr reports when the pool and each image are ready,
which builds finished or reused an image, and which services started. These
lines also appear with `--json`. A one-shot service gets one started line;
its completion appears in the final result on stdout. A build
failure names its service and stage. The failure message gives the path to
the last 64 KiB of owner stderr in the failed attempt’s private run directory.
This file can contain environment values. The next native `up` or `down` for the
project retires previous failed attempts, even when there is no live owner to stop.
When starts overlap, Hack keeps at most the three latest failed attempts per project.
See [native command forms and startup limits](https://github.com/hack-dance/hack/blob/next/docs/native/limits.md) for the
separate detached and graph readiness limits. If detached startup times out,
run `down` next. It waits up to two minutes for a pending owner and stops what
the owner published, or reports `E_DOWN_INCOMPLETE` if it cannot prove the stop.
Retry after the stop is confirmed.

Stop with the **same version and native home**:

```sh
hack down --path /absolute/project
```

`hack ps --json` reports `frontend: "lost"` when it can still observe the
services and confirms the graph owner lost its original parent. `hack ps`
prints the same warning after the service table. Neither command stops the
project.

If a foreground `up` is lost (its terminal closed or the process was killed)
while its services run, run `hack down --recover --path /absolute/project`,
then `hack up` to start it again. The graph owner notices that its
frontend went and stops the services on its own, with data retained. `down
--recover` stops an owner that is still running through its own cleanup,
waits for one that is finishing its own stop (within the command's budget,
`HACK_COMPOSE_STARTUP_TIMEOUT_MS`, 90 s by default), accepts the stop the
owner already made, or recovers an owner that died before or after its stop, and
it finishes the lost frontend's shutdown. If the owner is still exiting when
that wait ends, run the same command again once it has exited.


A plain `hack down` takes over such a stop too, in the lost frontend's order:
`down.before`, the stop with data retained, then `down.after`. If `down.after`
fails there, `hack down` exits 1 with `E_LIFECYCLE_FAILED` and "The project is
stopped and its data is kept, but its down.after hook failed". The project is
stopped and nothing is pending, so no `hack down --recover` is needed: fix the
hook before the next stop, and run `hack up` to start the project again.

If a native-authored project's recovery was interrupted and its pool stopped,
`hack ps` reports the stopped pool and pending recovery. In JSON,
`status` is `runtime_not_running`, `recovery_pending` is true, and `items`
is empty. Run the printed `down --recover` command to resume the selected
project and branch. Reading status leaves the pool stopped.

On the `next` branch, if startup stops during a storage check, Hack can release
the pending record when it can verify that the command never started or a read finished, and
that the same run still owns the storage. If Hack cannot confirm the result,
or a write still needs verification, it keeps the record to prevent a second
write. Keep the original project and native home. Do not delete pending
records or edit the storage files.

On `next`, a native-format project can reuse persistent storage after a normal
VM shutdown. Run `hack down` before stopping the VM. Start the project again
with `hack up` from the same checkout, branch and native home. Hack checks the
original disk, the volume and its private marker, and confirms that earlier
runs released it. If a check fails, keep the home and the project records.
A VM stop while a project is still running can leave unfinished work that
this check cannot recover.

If the foreground owner exited during startup, run the same `down --recover`
while the original pool is still running. Recovery retains project data and
requires matching records for this run. If it refuses, run `hack ps --json`:
while the owner is still running or stopping, wait for it to exit and run
`down --recover` again. If it still refuses after the owner exited, the run
cannot be recovered in this boot. A start that failed or never finished, or an
owner that died during its own stop, keeps its data in this home, and the
[explicit dead-owner cleanup](https://github.com/hack-dance/hack/blob/next/docs/guides/native-candidate.md#explicit-cleanup-after-a-dead-foreground-owner)
recovers it across a pool stop. That cleanup does not cover an owner that died
while restoring or restarting a retained run; keep the home and its receipts.
After a recovery that completed, `hack ps` reports `not_started` until
the next `up`.

If stop reports retained or unknown cleanup, follow its inspection instructions
before switching. Keep the home and receipts; use the
[cleanup reference](full-reference.md#manual-candidate-upgrade-and-rollback).

If startup was interrupted just after creating a container, cleanup records
the container it verified before removing it. Once cleanup finishes with data
retained, `hack up` can restore the run with its existing named volumes.
This applies when cleanup records the ID. Runs already stopped with a missing
container ID still refuse restore. Earlier builds cannot read receipts that
contain the new cleanup observation field.

With a manager that supports shared homes, stop the project and pool, then
upgrade normally. The new bundle uses the original home, volumes and run
mapping. On macOS, `hack-next --manager status` reports `native_home`.
[Upgrade the manager](https://github.com/hack-dance/hack/blob/next/docs/guides/candidate-install.md#upgrade-roll-back-and-return-to-stable) before switching
bundles if your manager still creates a home per release.

When switching between independently installed homes, the project may still
record a run in the other home. In that case, `hack up`, `hack ps` and `hack down` from the new version refuse with
`E_NATIVE_RUN_MAPPING_FOREIGN_HOME`. When the old home proves a clean stop, the
message names the exact command that releases the old mapping
(`hack doctor --native-run-mapping release --expect-selection <sha> [--branch <name>]`);
run it, then `hack up` again. The project's data stays in the old home. If the old
run is still live or its stop cannot be proven, stop it with the old version first.

If the old home is no longer at its path (deleted, or on a disk that is not
mounted), its records cannot be read there. The same refusal then names the same
release command: it releases the mapping once no process of this user still names
the old home's path or works inside it, and keeps the mapping in an audit file
beside it. If the home is on a disk that is not mounted (the message names a missing
directory under `/Volumes`, `/mnt` or `/media` when it can tell), mount it and stop
the run there instead; its data is still on that disk. A home that was moved rather
than deleted, and started again from its new path, has processes that name only the
new path, so this check cannot see it; in that case release again from the moved
home afterwards.

## Runtime helper, parallel lifecycle and fast sleep/wake

Native commands automatically reuse a short-lived resident `hack-runtime-service`
helper per native home. It starts on demand during `hack up`, `hack ps`,
`hack exec`, and `hack down`, keeps warm runtime connections ready between
commands, and exits automatically after 15 seconds of idle time. Each request
verifies the helper's build identity, so upgrading or rolling back `hack`
replaces an older resident helper without manual intervention.

Multi-service Compose-format projects start independent services in parallel
dependency waves (respecting `depends_on` ordering) and stop containers in
parallel during `hack down`. After `hack down` stops a project, the native pool
VM stays warm for the next `hack up` while automatically returning freed guest
memory to macOS; to stop the pool VM itself, run the native executor's
`runtime down` command against that native home.

### Opt-in fast project sleep and wake (`HACK_NATIVE_SLEEP=1`)

For Compose-format native projects, set `HACK_NATIVE_SLEEP=1` to pause a
running project instead of stopping and removing its containers:

```sh
HACK_NATIVE_SLEEP=1 "$HOME/.hack-next/bin/hack-next" down --path /absolute/project
HACK_NATIVE_SLEEP=1 "$HOME/.hack-next/bin/hack-next" up --detach --path /absolute/project
```

- `HACK_NATIVE_SLEEP=1 hack down` pauses the project's containers in place
  while keeping its foreground graph owner, container memory, and HTTPS routes
  warm. Down hooks and container teardown do not run during sleep.
- `HACK_NATIVE_SLEEP=1 hack up` unpauses the sleeping containers and verifies
  they are running again without recreating them.
- Plain `hack down` (without `HACK_NATIVE_SLEEP=1`) always thaws any paused
  containers before stopping and removing the project, releasing container
  memory and running normal teardown.

While a project is sleeping, its paused containers remain in guest memory until
you stop it with plain `hack down` or stop the pool VM via the native executor's
`runtime down` command.

## Back to Compose

After `"$HOME/.hack-next/bin/hack-next" down --path /absolute/project` confirms
the native project has stopped, return to Compose with your stable `hack`
install (`hack up --detach --path /absolute/project`), or run the same candidate
on Compose with `HACK_RUNTIME_BACKEND=compose`:

```sh
"$HOME/.hack-next/bin/hack-next" down --path /absolute/project
# Return on stable Hack:
hack up --detach --path /absolute/project
# Or test Compose with the candidate (shares ~/.hack; stop stable hackd first):
HACK_RUNTIME_BACKEND=compose "$HOME/.hack-next/bin/hack-next" up --detach --path /absolute/project
```

Candidate Compose mode uses your ordinary `~/.hack` home rather than the
private native home, so stop stable `hackd` before running `hack-next` on
Compose (see [stop stable hackd before a Compose run](install.md#stop-stable-hackd-before-a-compose-run)).
The .38 launcher sets `HACK_RUNTIME_BACKEND`, so it ignores `runtime.engine`.
With a newer manager and bundle that support [project selection](../install.md),
check the active engine in the checkout with
`"$HOME/.hack-next/bin/hack-next" config get runtime.engine --json`.
On a standard v5 build, choose Compose explicitly with
`hack config set --path /absolute/project runtime.engine compose` and
`hack up --detach --path /absolute/project`.

Native data stays in the native home. Compose uses its own volumes and images.

[The command contract](authored-commands.md) and
[full reference](full-reference.md) cover advanced configuration and recovery.

### Read the startup timeline

Run `hack up --detach --timings` to see the native startup timeline on stderr.
It shows when every container started and when all services met their readiness
conditions. A service with a health check must pass it. A completed one-shot
service must exit successfully. A milestone appears only when this invocation
observed it. A project that is still warming may have a start time without a
readiness time.

Native `hack up --json` includes the same `hack.timings/1` records
in `data.timings`. Add `--timings-file <file>` to save those records as JSONL
in a new file. Times overlap when steps run together, so use `command.total`
for elapsed startup time.

Native `hack down` and `hack ps` accept the same two flags. `--timings` prints
the command's timeline to stderr, so a `--json` result on stdout is unchanged.
`--timings-file <file>` saves the joined `hack.timings/1` records as JSONL.

The bundled VM can start with guest scripts larger than 4 KiB. Each script,
its stdin and the command metadata must fit in a single negotiated frame
with a 64 KiB ceiling. Oversized requests report `guest_command_too_large`.
