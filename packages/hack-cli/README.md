# Hack CLI

The user-facing `hack` program is a Rust binary. It uses clap for command
selection and arguments, Ratatui and Crossterm for `hack tui`, and the
shared config compiler and runtime libraries for project operations.

## Standard release engine selection

The release builder passes the same installation identity to both entry
points on Apple Silicon. A standard build without an embedded Native bundle
uses an empty identity. Ordinary Cargo builds use the developer default.
A runtime environment variable cannot enable the standard policy.

The Native VM backend is `hack-vmm`. Leaving `HACK_NATIVE_VMM` empty
or setting it to `hack-vmm` gives the same choice. Automatic selection
rejects `smolvm`, misspellings and component path overrides before probing
either engine. An explicit Compose selection does not consult the Native
backend selector. Existing state directory names do not select a VMM.

A candidate now checks for both saved Compose launches and existing
container or volume data before selecting an engine for a Compose
project. It stops if the inventory changes, Docker cannot confirm the
result, or both stores may contain data. Explicit engine settings still
take precedence.

The engine override (`HACK_RUNTIME_BACKEND`) takes priority over the
project setting, which takes priority over the global setting. This order
also applies to `files ls`, `files cat`, `use` and the three `data`
commands. These commands need a legacy Compose project. If Native wins,
Hack stops before trying a file read, changing a remote or opening a
backup. Selecting Compose for a checkout keeps its existing data
accessible even if the global default is Native. When a candidate checks
for existing data it activates its managed homes only after selecting
Native.

For a candidate, `config get runtime.engine` and `config set runtime.engine`
use the caller's settings. The engine selects the installation. Other keys
use that installation's settings and project registry. An unpinned legacy
project checks for existing Compose data before reporting a default.
If the inventory is inconclusive, the command reports the error without
starting either engine. A config path inside a directory that doesn't exist
yet can select its enclosing project. A write rechecks the destination.

When a preview selects Native, `hack doctor` and `hack doctor --machine`
check the preview's project registry, the same one used by
`hack projects prune --dry-run`. A separate installation can still list
projects in its own registry. Switching installations keeps both intact.
Outside a Native preview, an explicit `HACK_GLOBAL_CONFIG_PATH` selects
the registry next to that file, even before the config file exists.

A standard `hack dev` runs the declared command on the host. A candidate
selects the engine first so the command inherits the right home. A
Compose selection keeps the caller's home and drops the candidate's
Native paths. A candidate resolves `branch` and `service add` names in its
own registry. An unrelated checkout with the same name gets a warning
on branch operations. A verified Git worktree can share the project's
registration while keeping its own branch file. A detached worktree is
listed without a branch name.

The Rust selector checks explicit engine settings first. For automatic
selection it checks the complete installation, the pinned witness and guest
metadata, virtualization support, the selected home, and existing project
data. A matching owned container or labeled volume keeps the checkout on
Compose. An empty inventory requires the same daemon before and after the
read. Ambiguous ownership, a changed daemon or conflicting stores stop the
request. An authored Native owner uses the selected executable and home,
and a detached owner repeats selection before accepting work.

After `hack down`, a Compose project can have no containers, named volumes
or saved launch. Automatic selection keeps it on Compose when Hack can
reproduce the retained runtime metadata for this checkout and branch.
The selector checks generated environment references, branch labels and
internal routing inputs before and after checking Docker. It does not
start a VM, fetch secrets or refresh DNS to make this decision. A file
name alone is insufficient. A changed daemon, an unrecognized override,
an unlabelled volume with a conflicting name or an ambiguous owner stops
automatic selection. A branch checks the main copy's retained metadata
under its own project name. If services, routes, host names or certificate
mounts changed after a stop and Hack cannot reproduce the old inputs,
it leaves both stores alone and asks for an explicit engine.

When the preview chooses Compose for `up`, `down` or `restart`, it uses
the caller's Compose registry for the always-on setting, locks and shared
helpers. The Native preview registry stays separate. Check existing
always-on entries in both homes after an upgrade. An older preview may
have written an entry in the other home. Hack does not copy or remove
those entries. If an older preview cannot select a **known Compose**
checkout after a stop, run `HACK_RUNTIME_BACKEND=compose hack up` there.
Check the engine and data location before using this override. Never use
it to resolve a conflict between two stores.

An automatic Native selection stays with that project type for the whole
command. A named project must still have its original registration ID after
the inventory check. A later activity timestamp can safely change.

Before calling Docker, automatic selection checks the project settings,
including version and tool requirements, ownership, overlay names, local
directory overlaps and the lifecycle runner. It never runs login or tool
commands during inventory.

Without `--env`, a saved Compose launch can identify its owner by the recorded
name even if the YAML now contains a variable. A shell override of
`COMPOSE_PROJECT_NAME` skips the latest launch. For a base checkout without
an explicit overlay, only a pin on the configured name can establish ownership
from the saved state in that case.

With `--env`, including `--env default`, selection resolves the current name
before relying on a saved launch. A launch for another name cannot supply this
identity, even when it is newer. For an explicit Compose selection with a
literal name, `up`, `restart` and `down` leave the other launch in place.
`exec` refuses an overlay that differs from the selected running service.
`run` can use that overlay for a separate job without changing the saved launch.

A base project called `demo--qa` and the
`qa` branch of `demo` share a label. A conflicting claim on that label
stops automatic selection, including a claim made during the Docker probe.
Updates to unrelated labels can proceed.

If resolving the name requires a Compose plugin to read project values,
inventory leaves the name unresolved. Automatic selection stops with `E_COMPOSE_FAILED` before calling
the plugin. Choose the intended engine explicitly to resolve the ambiguity.

For authored projects, automatic selection checks the adoption journal and
the saved Compose receipt before opening managed values. A start without
an eligible Native installation also checks the Docker identity and Compose
version. Hack rechecks the project and saved state before dispatch. In a
linked checkout, both checks verify the connection to the primary Git
directory and refuse an unresolved adoption in either checkout. A failed
probe stops the command. An explicit backend skips automatic selection.
A text start explains why it chose Compose. JSON output stays machine readable.

To test a standard release without a Native bundle, give both executables
the same empty bundle identity. The regular development build uses a
different engine default. Run this comparison from the repository root.
It uses a scripted Docker endpoint and a simulated external runtime.

```sh
(
  set -eu
  bun run build:config-compiler
  reference=$(mktemp -d "${TMPDIR:-/tmp}/hack-standard.XXXXXXXX")
  trap 'rm -r -- "$reference"' EXIT
  cp dist/hack-config-compiler "$reference/"
  bun build index.ts --compile --define '__HACK_STANDARD_NATIVE__=""' \
    --no-compile-autoload-dotenv --no-compile-autoload-bunfig \
    --no-compile-autoload-tsconfig --no-compile-autoload-package-json \
    --bytecode --format=esm --outfile "$reference/hack"
  HACK_CLI_STANDARD_NATIVE="" HACK_CLI_REFERENCE="$reference/hack" \
    cargo test --locked --manifest-path packages/hack-cli/Cargo.toml \
      --test standard_release -- --include-ignored
)
```

Run the [startup comparison](../../tests/e2e/rust-cli-native-start.sh) with
`HACK_TEST_STANDARD_RELEASE=1` and pass the two standard executables
and the local fixture image in the usual order. This mode checks cold and
saved starts, restart, engine notices, overrides and probe failures in
separate containers. Omit the variable to test the ordinary Cargo build.

For a Native project defined in `hack.project.json`, `hack status` reads
the same startup receipt as `hack ps`. It also shows the engine source,
autostart policy and reachable routes. If the project definition changes
during a request, refresh the status before acting on it.

## Direct VM projects

On Apple Silicon a Native installation with the matching project runtime can
start eligible projects in a dedicated VM. The guest runs
the services directly. It does not need a Docker daemon or the Native pool
disk. This choice happens **after** engine selection. A legacy Compose file
can still need a host Docker inventory to rule out existing data. If that
check fails, automatic selection stops before creating a VM. Explicit Compose stays
on Compose. Existing pool projects keep their owner and data. Starting an
empty checkout does not migrate a volume from another backend.

On Native, the services generated by `hack init --auto` mount the checkout
read-only. The mount includes ignored files. Review the service image and
command before sharing. If you trust the service, you can grant access for
one start with `HACK_NATIVE_SHARED_SOURCE=1 hack up --detach`. Repeat the
grant for a restart or configure the project in Native setup. Running
`hack init` alone grants no access. Use `hack open` to check a configured
route through the Native HTTPS frontend.

With a matching runtime, an inferred HTTP route accepts a complete set of
response headers with status 200–499 on `GET /`. This lets an API serve
only named endpoints. An explicit `healthcheck.x-hack-http` requires 2xx
at the selected path. Startup and in-place restart check the same policy.
After changing the probe definition, stop the project before starting it again.

A matching runtime honors Compose `stop_grace_period` (up to 30 seconds) and
authored `shutdown.grace` (up to 60 seconds) on Direct VM restart, shutdown
and startup rollback. The remaining operation deadline can shorten this wait.
The default is three seconds. Stop a running project before changing this policy.

The unmodified official Redis server uses the image's non-root `redis`
account when it has no mounts, user or process overrides. This lets Redis
save a snapshot in `/data` during restart. The writable image layer lasts
until `down`. To retain data across `down` and a later `up`, use a named
volume at `/data`. Existing volume ownership stays in effect. Private
volumes with an explicit user need a common non-root numeric identity.

A Compose service can use a published image or a local Dockerfile.
For [local builds](../../docs/versions/v5/native/setup.md#the-image-builder),
the CLI replaces only selected builds with a placeholder for static review.
The first read-only check omits the build map so earlier runtimes can
decline. A runtime with the pinned builder then checks the project-relative
build definitions. A request with a placeholder alone cannot authorize
startup. Enrollment, start and restart carry the same build map over the
private request. The runtime resolves each real image before running it.

The CLI rechecks the original Compose digest, selected profiles and build
definitions. Keep environment files outside each build context, including
optional files and those belonging to other profiles. A live restart
requires the matching build receipt. After editing the source, stop the
project and start it again to build the new image.

An authored service can select a Dockerfile under a named subdirectory
of the project with a matching Direct VM runtime and builder. The first
path component must use ASCII and cannot start with a dot. Keep the project
root, Hack state and managed inputs outside the build context. The runtime
reads the selected context, Dockerfile and target from the checked project.
The CLI supplies only the cache policy for those builds. Use `hack pull`
with the same profiles to cache their base images before an offline start.
An inactive service needs no build files. A running project keeps its
original image until you stop it.

For bind mounts, make sure the user running the service in the guest can
traverse the mounted directories and read the files it needs. Files copied
with owner-only permissions can prevent startup. Check the service logs and
adjust access only for the intended inputs. Hack does not change the host
file permissions.

For a Compose file, start the project with `hack up` before using
`hack restart`. Without an existing run, restart leaves the project and
VM storage alone. An authored project can also use `hack restart` for its
first start. An unused branch can report `nothing_retained` on `down`
or start on `restart` while another branch has a verified idle or running
Direct VM record. A pending operation or an unknown record still needs
its original owner. For an empty Compose-format project the JSON error
`E_STARTUP_INCOMPLETE` carries the reason directly. A missing source grant
returns `E_PERMISSION` for both commands. These checks happen before a
detached owner starts, so they have no owner log to report.

A project that already uses the shared pool keeps that backend. If the
runtime refuses to boot the pool, an authored start reports
`E_STARTUP_INCOMPLETE` with the stage `runtime-start`. Checked admission
reasons can include available and required disk or memory. That budget
applies to the shared pool. It does not measure an individual Direct VM.
The CLI reports a clean refusal only after releasing the attempt and
checking the worker's reply. For a missing or uncertain reply, inspect
`hack ps` before retrying.

Use the project runtime and CLI from the same build. Enable shared source
through Native setup before starting. Use a supported Compose network and
a project directory readable by the service user. The runtime checks the
plan before claiming a new project. Partial starts, cloud providers,
mounted managed files and custom adapters can still require the
compatibility implementation. Direct VM reads its own live log buffers.
You can keep Compose or Loki log preferences in the project. Only Compose
uses `logs.clear_on_down` and `logs.retention_period` to manage Loki history
after shutdown.

A Compose-format project can keep its default overlay, browser preference,
session mux and Compose timeouts. Older templates can also specify local
ownership, an empty `localDirectories` list and disabled `internal.dns`,
`internal.tls` and `oauth.enabled`. These settings alone leave the project
eligible for Direct VM. The Rust `projects` reader also accepts those inactive
settings when listing a recorded or running project. Local `controlPlane.tui`,
`controlPlane.usage` and `controlPlane.daemon.autoStart` preferences do
not select a different engine. Migration can retain an `encrypted_file`
pointer for later cleanup. For an image project with a selected managed
YAML layer, Direct VM reads that layer and leaves the old store alone.
Services can mount a declared, project-owned local volume by its literal
name. For example, `data:/data` with `volumes: {data: {}}` keeps its contents
across shutdown. This also works with a long-form volume mount. External
volumes, driver options, bind mounts, builds, `env_file` and `.hack/.env`
are outside this path. Hack checks these inputs before preparing a Native
home and again when acquiring the environment. If Hack cannot verify that
these inputs stay in the guest, it refuses the launch or pull without
trying a second engine. Even a disabled profile
can declare a host path that overlaps the old store. Missing layers and
active legacy contracts still need their environment handler.
Custom host entries and active OAuth aliases still need their
own handlers. Direct VM uses `native.startTimeoutSeconds`
for startup. A whole-number `native.sourceLimitMiB` from 1 through 512
also keeps the project eligible. The limit bounds captured source archives.
Shared directories stay mounted directly. Hack checks the minimum CLI version and validates tool and
prerequisite declarations. Without a selected remote, it does not run a
remote's checks or login commands.

### Local directories on Direct VM

For a legacy Compose project, set `"localDirectories": ["src/node_modules"]`
in `.hack/hack.config.json` and share `../src:/app` in
`.hack/docker-compose.yml`. With shared source enabled, Hack keeps the
rest of `src` visible and mounts a
project volume at `/app/node_modules`. This hides the host contents there.
The volume uses the same name as the TypeScript CLI and inherits the bind's
read-only flag. A permitted bind of the exact directory becomes a volume
at that target. The original source checks still apply.

Rust handles literal relative directory binds within the checkout. Every
entry must be covered. If only `node_modules` is missing, an admitted start
can create it with mode `0700` under the verified `src` directory. A pull
leaves the path untouched. Hack refuses a directory that appeared since
planning or changed identity. Missing parents, aliases, competing mounts,
custom bind options and volume name collisions need another path. A
checkout change after review cancels the request. The branch record in
`.internal/native-local-directories.json` only supplies change notices.
Listing projects validates the declarations without opening or creating
those directories. Stopping a saved Direct VM does not require them.

### Projects defined in `hack.project.json`

A CLI built with the authored Direct VM runtime can start a project from
its published images. Enable shared source first. Use the project directory
or a registered name. The first start resolves the selected profiles and
overlay, then checks the same selection again before enrolling the project.
An existing Native pool record keeps that project on the pool. Keep the
pool and its disks until those projects have a migration path.

For these projects, the launcher checks `HACK_NATIVE_ADMISSION_REUSE_SECONDS`,
`HACK_NATIVE_HOT_RELOAD` and `HACK_NATIVE_HOT_RELOAD_SKIP` before a restart.
The worker verifies the same settings before booting. Only `runtime up`
receives them. Set reuse to `0` for a new host sample on every pool start.
The setting accepts one to six decimal digits in the range 0 to 600. A
Direct VM does not use pool samples. It applies explicit watcher modes and
skip rules to its own boot, so they do not select the pool.

The guest page cache reclaim experiment is off by default. Set
`HACK_NATIVE_POST_START_RECLAIM=1` to opt in for Native runtime and graph
requests, including foreground owners. Setup validates the setting during
inspection. Its installer receives only system variables, the candidate
home and the noninteractive flag. An empty value leaves reclaim off.
Any other value fails before a restart can stop the project. Direct VM
commands never receive this setting. Enabling it keeps eligible projects
on Direct VM.

`HACK_NATIVE_PREPARED_BASE=prefer` or `require` selects a base when
creating a pool. `off` or an empty value disables that selection.
`HACK_NATIVE_PREPARED_BASE_STORE` must be an absolute path when provided
and needs an enabled mode. These settings never replace an existing disk
or select a pool for an eligible Direct VM project.

An explicit host allowlist needs the pool. Direct VM checks the effective
settings before pulling and around each registry request. If a restriction
appears during a pull, the command fails without replaying it. The machine
report shows where the host and base settings came from and omits values.

A supported minimum CLI version and valid `tools` or `requires` declarations
can stay on Direct VM. As with other Native starts, the compiler checks
those declarations. Compose owns host tool checks and remote logins.
An unsatisfied minimum keeps the existing startup path. Native checks
file delivery intent before normalization. Even empty `configs` or
`secrets` objects and mounts on inactive workloads exclude a Direct
VM start.

A matching runtime can run finite commands in `host.up.before`,
`host.up.after`, `host.down.before` and `host.down.after`. Hack checks all four
phases first. It runs the first pair around a fresh boot and readiness.
Repeating `up` or restarting the running services skips the startup hooks.
The second pair runs around shutdown. If Hack cannot confirm whether a
hook finished, inspect the project before trying again.

The CLI holds the branch lock and checks the selected files before each
command. A hook with a workload target can use that workload's managed
values. The host layer takes precedence when the project has no service
named `host`. A detached worker receives only the selected shutdown values
it cannot reopen. It never receives the project key. A separate `down`
command needs its own access to encrypted hook values.

With a matching process-aware runtime, an authored image project can
start `host.processes` between the before hooks and VM startup. Each
process receives the arguments, working directory and environment for
its own target. Managed values travel in the private command frame and
stay out of the tmux session environment and the saved owner record.

Hack checks the process record for this checkout, branch and start attempt
before starting the VM. A repeat start or restart checks the live processes
again. If a singleton adopts existing listeners, Hack checks the declared
ports and leaves those listeners running on shutdown. After a failed launch,
only the matching controller can retire processes. Use the same Rust CLI
to stop the project. Older readers may reject this run record.

With a matching Direct VM runtime, the project can also publish one HTTPS
route to a guest service and keep its data on named storage. The route
uses the selected branch. The host process cannot claim it.
With the shared-source grant, a service can mount a read-only project
directory while a different service uses named storage. For example,
a web service can read the current checkout while a database stores data
in its own volume. Keep the mounts on separate services. A missing grant
or replacement of the reviewed source directory stops launch. Custom
networks still require a different path when the project uses host processes.

The matching guest runtime can supply a service URL to another service
or job. For example, an HTTP endpoint for the selected service `api` on
port 8091 resolves to `http://api:8091` inside the VM. Service names must
be distinct guest hostnames. Before launching services that use these
URLs, the VM checks that the guest can install the required aliases.
Numeric addresses, TCP endpoints, host
bindings and route URLs cannot be used for this delivery.

Hooks and processes can use an HTTP or HTTPS host binding. A host target
resolves to loopback.
An external target keeps its declared hostname. Both include the port.
Hack checks the binding again before launch. A guest reference, a routed
endpoint or a TCP binding cannot supply a URL to a host command.
For local builds, use the [supported project subdirectory](#direct-vm-projects) and matching builder.

A linked Git worktree can inherit the primary checkout's local settings
and managed values. The CLI checks both checkouts against Git's worktree
list. The runtime checks the return link and shared Git directory before
using the primary's `hack.local.json`. A value set in the linked checkout
takes precedence. Set `worktree.inherit_local` to `false` to use only the
current checkout. CI, slim and Codex execution modes skip inheritance.

For an authored project that serves a route, use the same explicit
`--branch` on each command or set `worktree.auto_branch` to `false`.
Hack refuses to serve a branch hostname from the base instance.

For a running authored Direct VM project, `ps --json` and
`status --project <name> --json` include the web service's `address`
only while the saved boot owns the selected HTTPS listener. Hack uses
the saved profiles and environment when checking the current route.
Changing the port, hostname, service or target removes the address
from the next observation. The service rows remain visible.

The HTTPS owner also verifies the installed runtime path. Run both CLI
clients from the same installation when comparing a live route. A second
copy of the runtime at a different path can report `serving: false` even
when a request to the original listener succeeds. Stop routed projects
before moving the installation and check their routes after reopening.

The two Native implementations use the same branch lock and saved project
directory. A Direct VM record also identifies its owner and boot. An
unreadable record, a changed checkout or an uncertain start stops the
operation. Repeating `up` uses the recorded profiles and overlay, even
when the project default has changed. An in-place restart rechecks those
inputs and refreshes managed values. After `down`, a new start reuses the
saved data and can use cached images with `--offline`.

Managed plaintext travels to the runtime in a private request. A binding
such as `DEST` reading `SOURCE` is tracked under `SOURCE` even if several
destinations read it. The local record contains salted fingerprints.
Changing the input affects the next `exec` and raises a warning until the
service restarts. Check `ps --json` for stale services. If a winning value
is an external reference, Native exec and one-off runs report the source key
and provider. The CLI does not call the provider or submit the command,
and the error omits the reference path.

A live project listing checks the saved checkout, branch and Native home. An offline
branch listing reports saved information only. `open` checks that the VM
serves the selected hostname on the expected service and upstream port.

### Host commands in Compose projects

On a fresh start, Hack runs `lifecycle.up.before` and legacy `startup` steps
in order under the project operation lock. It starts persistent steps and
named `lifecycle.processes` on the host using the configured supervisor or
tmux runner. They receive the global environment and any dedicated host
overrides. A service named `host` keeps its values in the service. Keep
generated files outside the source inventory. Changing a reviewed input
can interrupt startup. After the VM and its routes are ready, Hack runs
`lifecycle.up.after` and verifies the same boot and services before reporting
success. On failure it checks the owner and requests shutdown for this
attempt. It retires the host processes it started after the guest stops.
A hook that exits 80 requires human action. Rust reports the
action hint and retry guidance without saving a worker stderr file. The
older detached worker can append a path to private diagnostics to the
error message. When a readiness hook fails and Rust confirms shutdown,
it reports `E_LIFECYCLE_FAILED` in both foreground and detached mode. The
older detached launcher can report `E_STARTUP_INCOMPLETE` for the same
failure. Check the project with `hack ps` before retrying an uncertain start.

Repeating `up` on an active project or restarting it in place skips startup
hooks and keeps the host processes running. A new start after `down` runs
the commands again. The launcher and its detached worker compare the
process record before the VM starts. A fresh start cannot take over a
previous session. Check the lifecycle log and the configured runner if Hack
cannot confirm the process.

A [singleton command](#shared-host-helpers) can adopt an external listener.
Hack checks the ports without connecting. An adopted listener remains outside
the session and stays up on shutdown. For shared helpers, Direct VM runs the
before steps first, claims the helpers and then starts the named processes.
The worker checks the same claims and session before accepting the handoff.
A cancellation at this point withdraws the attempt before closing the
channel. After startup the helpers stay available through an in-place restart.
Shutdown rechecks the claims before releasing them. A replaced session or
a changed shutdown generation prevents release by the previous owner.

If the VM stops but a helper cannot be released, inspect the failure and
retry `hack down`. Hack checks the stopped run, the original owner's
acknowledgement, the process journal and the ordered list of acquired
helpers. A retry can release those helpers only. It never signals a
replacement session or runs shutdown hooks. In particular, if the first
attempt stopped before an after hook, check whether you still need to
perform that step.

If startup was interrupted before a frontend took ownership, `down`
stops the guest first. The saved run stays in `starting` until the
remaining host processes and helper claims have been retired. Retry
`down` to finish the same shutdown. It checks the recorded generation,
session and helper list before continuing. A mismatch leaves the record
intact. No shutdown hooks run for an unfinished start.

The candidate launcher can look up a name in the caller's registry. After
selecting Native it uses the candidate's CLI home for managed environment
checks, lifecycle commands and shared helpers. The detached owner uses the
same home. Explicit Compose keeps the caller's settings.

An external `down` runs the before hook, stops the VM and retires the host
processes before the after hook. With an older launcher, the original
owner can finish retiring the processes first. Rust waits for that
owner's acknowledgement and checks the private lifecycle journal. If
it cannot verify the result, it leaves any replacement session alone.

When the project declares finite shutdown hooks, the foreground owner
and `hack down` share the same private journal. The journal stores a run
ID, a generation ID and a phase. An explicit stop runs `down.before` with
the saved environment selection. A failed command leaves the VM running.
After a successful stop, `down.after` runs once. If shutdown loses its reply,
a retry skips a completed before phase. If the CLI exited during a hook
and its outcome is unknown, inspect the project before taking further
action. A new start cannot replay an unfinished hook. Ctrl-C in the
foreground asks Hack to stop its own VM even if a before hook fails.

Detached shutdown hooks receive the same host target. If the project key
came from the launching environment, the CLI opens only the selected host
values for shutdown and sends them to its own worker over a private socket.
The key stays in the launcher. Service values stay out of this exchange.
The worker checks the host selection, checkout, selected files and hook
settings before accepting the values and checks for changes before each
step. A separate `hack down` invocation uses its own access to the project
key. If it cannot open an encrypted host value, shutdown fails before
the first hook and leaves the VM running. Retry with the key available.
Service-only secrets do not require a key for these host hooks. Automatic
engine selection still needs access to the managed Compose environment
before checking inventory. If it cannot read that environment, it returns
`E_COMPOSE_FAILED` without changing engines or running a hook.

### Compare worktrees

Use `hack ps --copies` or `hack ps --copies --json` to see the primary checkout,
linked worktrees and their branch instances. To select a different project,
add `--project NAME` or `--path DIR`. Omit `--wide`, `--branch` and `--profile`.

The command uses one backend for the report. Compose reads one inventory
and matches both the checkout and project name. Native checks up to four
owners at a time. Neither path starts a service or changes registrations.
An unavailable owner leaves its row at `unknown`. A missing engine or timeout
also sets `data.observation.ok` to false in the JSON result. The command
can still exit successfully with that partial report.

### Direct VM commands

```sh
hack up -d --timings
hack ps --json
hack logs --no-follow --tail 100
hack exec web --no-interactive -- pwd
hack restart
hack down
```

* Plain `up` runs in the foreground. `-d` and `--json` detach. Startup checks
  the selected checkout, branch, profiles and environment again before it
  sends the plan. A repeated start observes the existing boot. Use
  `restart` on an active project to restart its services. Use `down` to
  stop the VM and retain its named data for the next start.
  Use `down --recover` for an interrupted launch. Direct VM stops the
  whole project. It keeps all volumes even with `--remove-data --yes`
  and returns an error for that request.
  The startup timeout defaults to 300 seconds. `native.startTimeoutSeconds`
  accepts 60 to 600 whole seconds in Compose projects and 60 to 300 in
  `hack.project.json`. `HACK_NATIVE_START_TIMEOUT_SECONDS` takes precedence
  for Direct VM launches. In-place restart caps the request at 300 seconds.
* `hack pull` refreshes the selected project images in the host cache.
  It uses the requested environment and profiles. It can run before the
  first start, without enrolling the project or launching a VM. With a
  compatible builder installed, it checks selected services first, then
  external images the selected Dockerfile targets depend on. It skips
  unused stages and duplicate images. Setting `HACK_NATIVE_BUILDS=0`
  leaves an image-only profile on Direct VM even if another profile has
  a build. With a selected build, a new project can use the pool. An
  existing Direct VM project stays on Direct and reports the refusal.
  A target based only on `scratch` needs no download. Pulling does not
  build the image. A new project must pass the launch checks, including
  the build context size limit. On a saved Direct VM project, `pull`
  can still inspect the bases of a larger context. It checks the saved
  namespace and the current file, services and routes. A removed profile
  adds no services. Values scoped to a removed service do not apply to
  any other service. The saved run keeps its original selectors. Startup
  and restart still check that the graph can run.
  If the selected bases change during a pull, the command stops before
  the next lookup.
  If the registry rate-limits a refresh, `pull` reports HTTP 429 without
  printing the registry response. It stops before the next image. Wait
  before retrying. Earlier verified images can already be in the cache.
  The CLI checks the platform and digest before reporting each image.
  For tagged images, the runtime saves the verified digest and platform
  for the first offline start. The JSON phase `archive-verified` describes
  the cached archive. Loading a guest image happens at startup. Offline
  builds still need the builder, its inputs and any other dependencies
  the Dockerfile uses. When `--path` names the checkout root, a parent
  directory may be a symbolic link. The same applies to the parent of
  `HACK_NATIVE_HOME`. A pull rechecks both locations during the refresh.
  Point directly at the checkout and Native home. A final symbolic link
  is unsupported even with a trailing slash or `/.`. The standard build
  checks for retained Compose data before refusing a linked checkout on
  Native. A linked Native home cannot establish automatic ownership.
* Once the project is claimed, a lost reply or an interrupted start cannot
  send the operation to the pool. Cleanup waits for any provisional boot to
  finish rolling back, then checks the saved owner, run and boot. Use `ps`
  to inspect the state before retrying. Ctrl-C during startup returns 130.
  If startup hasn't reported success yet, the JSON error is `E_CANCELLED`.
* `hack projects --observe --json` lists saved Native branches even after
  shutdown. For authored projects it checks the primary checkout and each
  registered worktree, in registry order. The `worktrees` field retains
  the last Git branch and timestamp even if a checkout is gone. Each
  `native_branch_runtime` record names its own checkout and saved instance.
  Add `--project NAME --branch BRANCH --runtime` to check a selected VM.
  Authored instance names are case-sensitive. For example, `--branch QA/web`
  displays the filter `qa-web` but reads only the saved `QA/web` instance.
  The first exact match wins, starting with the primary checkout. A live
  worktree lookup also verifies its Git relationship and run identity.
  `hack projects --json` reads linked authored records directly, even if
  the primary has no saved run. Running it inside an authored checkout
  leaves that registration and its last-seen time alone.
  Compose-format checkouts use the normalized branch name. A filter
  such as `--branch Feature/Two` selects the saved `feature-two` run.
  For this format, Hack checks the primary first, then current registered
  worktrees and finally other worktrees that Git verifies.
  A saved mapping alone says nothing about whether a service is running.
  An unavailable observation must not be treated as evidence that the
  instance stopped.
* With `ps`, `restart` and `down`, `--timings` writes the command timeline
  to stderr even with `--json`. Use `--timings-file PATH` to create a new
  JSONL file. An existing file is preserved.
* `hack exec` uses the running service's environment selection, profiles
  and working directory. Use `--workdir` to override the working directory.
  Passing `--env` or `--profile` to exec is a usage error. A bounded exec
  returns up to 30,207 bytes per stream and warns on truncation.
* With matching stream support in the CLI, runtime and guest, `hack exec`
  attaches a terminal when both stdin and stdout are terminals. The guest
  receives keystrokes and window changes. Use `--no-interactive` for a
  bounded command. A missing capability, changed boot or stale service
  prevents the attachment. The CLI never retries an uncertain submission.
* In an authored project without a run, `hack restart` checks for a
  pending startup, retained owner or journal before starting the project.
  An empty checkout gets one fresh start and keeps its saved autostart
  policy. Plain text stays attached. Use `--json` for a detached start.
  A live Direct VM can restart in place.
* A saved Direct VM runs the project as a unit. For example, `hack up web`
  and `hack up -d web` refuse to start a single service, even after
  `hack down`. Use `hack up` to start the project again. The refusal keeps
  the saved run and its data and does not start a Docker pool.
* In `hack tui`, select a running Direct VM service and press `i` to open
  `/bin/sh` in that service. Use `exit` to return to the dashboard. The
  image must include the shell. The CLI checks the selected run, boot and
  service process before opening it. If they changed, refresh the dashboard
  and select the service again. Compose lifecycle sessions use tmux.
* With the same guest support, `hack run` starts a separate command from a
  running service's image with a fresh writable layer and the service's
  approved mounts, working directory and user. Mounted data persists.
  Stopping or restarting the original service also ends a running one-off.
  The command accepts piped input and returns separate output streams.
  Omit `--env` and `--profile` to inherit the saved selection. Explicit
  values must match that selection. For the base environment, `--env base`,
  `--env default` and `--env none` are equivalent. An empty selector is a
  usage error. An idle project must be started first.
  Earlier Direct VM builds refuse one-off runs. Existing pool and Compose
  projects keep their own run paths.
* HTTPS routes use the same local Caddy owner across compatible projects.
  Each project holds its own lease. Stopping one project releases its routes
  and leaves the other projects reachable. `hack open --json` reports the
  selected HTTPS port, serving status and DNS information. A direct loopback
  hint needs a matching published port. With a running VM, `ps` and
  `status` show HTTPS routes only when the host, service and upstream
  match the boot and this project holds a lease on the selected listener.
  A released lease stops advertising the route even if its old file
  remains. After a Direct VM has run, a stopped or unverified boot
  contributes no routes. Before the first run a configured site can
  appear as stopped.
  If the port changes, `open --json` keeps the requested URL and reports
  `serving: false` without suggesting a loopback address.
  A repeated `up` or an in-place `restart` can use a lease held by the
  TypeScript CLI when both clients use the same installed Native runtime.
  Rust checks the original executable, lease, listener and HTTPS settings
  before sending the request. Before reporting readiness, Rust verifies
  the same listener and every route, including aliases, the service and
  its guest port. A different runtime or listener port requires a clean
  shutdown using the original settings first.
* Compose interpolation reads the project dotenv file. A variable there
  enters the service only when requested. Service `env_file` entries,
  explicit environment entries and managed plaintext use the selected
  project and overlay. Direct VM startup, restart, pull and exec use only
  scopes for services in the current project. Removing a service leaves
  its settings on disk. Other services never inherit those settings.
  Exec delivers the effective environment over a private request. If a
  nearer project appears under the selected path while resolving values,
  the CLI stops before sending the command to either project.
  Check `ps` for stale managed values after a change.
  Bounded exec, interactive exec and one-off runs check the same environment
  migration record in the CLI home, even with a separate Native data directory.
  An unreadable record prevents execution. Automatic selection can report
  this as an inconclusive Compose inventory before it probes Docker.
  Keep service environment files outside both directories.
  Adding `build:` to a running service does not trigger an image build on
  exec. The command still targets the live service and checks its current
  environment. A fresh start with that file needs a backend that can build it.
* `hack status --json` reports the engine selection, autostart settings,
  routes and project state. A fresh checkout can report `runtime_not_set_up`
  or `not_started` without creating a runtime or enrolling the project.
  Use `hack ps --wide` to see the resolved image tags in the host cache.
  Cached images alone do not establish that a service is running.
* A log snapshot checks the boot and service processes around each read
  and reports truncation. Use a whole number from 1 to 1000 lines.
  For example, `--tail 1e2` and `--tail 100` both request 100 lines.
  A fractional count fails before Hack reads the log buffer.
* `hack logs --follow` and the TUI read the live Direct VM buffers. Use
  `--tail 0` for new lines only. The VM exposes recent text without a
  byte offset. If the buffer rolls over or the previous text no longer
  matches, the reader stops and reports a gap. Following all services uses
  one stream. Hack checks every service before printing new lines and stops
  on a change to the service list. When a container restarts, Hack follows
  the replacement and waits for its final output before closing the stream.
  Use `--no-follow` to see the remaining history.
  Historical time filters require a timestamped
  log source. Direct VM follow rejects `--since` and `--timestamps` on
  an existing run. In JSON mode a refused follow writes its diagnostic
  to stderr and leaves stdout for stream records.

### Installed checks

The [installed example tests](tests/direct_project/examples.rs) exercise
`pull` with a multistage Dockerfile and an inactive service. They check
image order and host receipts without a build, enrollment or guest.
Run `authored::installed_authored_pull_profiles` without a Caddy override
to check a registered project and a path from outside the checkout. It
changes profiles between pulls and checks that autostart stays paused.
Another test limits access to the disposable web project’s sources during
the first startup so dependency installation fails while PostgreSQL starts.
It checks the initialization files after shutdown, restores only the copied
source permissions and retries on the same volume. It verifies HTTPS and
SQL, then checks that the SQL marker survives another offline boot.

The [installed terminal test](tests/direct_project.rs) starts its own image
project, follows both streams, restarts it from the TUI and interrupts the
foreground owner. It checks hook order, cancellation, human-action failures,
shutdown on readiness failure, encrypted shutdown values and reuse without
replay. Its [helper fixture](tests/direct_project/helpers.rs) starts a
loopback listener in an isolated home, checks the variables it receives
and verifies release after the last client stops. It also interrupts
helper cleanup and repeats `down` to check that completed work is skipped.
With a reference executable it hands a live project from Rust to TypeScript and back
for shutdown. Use a disposable copy for the Rust CLI. Set
`HACK_TEST_DIRECT_CLI` to its Rust executable. Keep the TypeScript executable
in a second copy with matching Native assets and set
`HACK_TEST_DIRECT_REFERENCE` to its path.

* For an installation, use `bin/hack` without `bin/hack-cli-compat` and
  keep `assets` beside `bin`.
* For an extracted archive, use `hack-rust` without its sibling `hack` and
  keep `assets` beside `hack-rust`.

Set `HACK_TEST_DIRECT_ROOT` to a short, empty private directory. The fixture
downloads an application image and leaves the stopped project there.
It interrupts startup both as soon as the provisional boot appears and
250 ms later on a separate launch. Each interruption must restore the
terminal, retire the VM and leave an idle project that accepts `down`.
Its [authored fixture](tests/direct_project/authored.rs) checks saved
selectors, service listings, environment changes, restart, offline reopen
and persistent data in a separate project and Native home. To exercise a
profile-specific HTTP route, set `HACK_TEST_CADDY` to a verified Caddy binary
and `HACK_TEST_DIRECT_CADDY_SHA256` to its expected digest. The test checks
a real HTTPS response before and after reopen and checks that switching
the HTTPS port does not report the original service as available. On the
linked checkout it disables automatic branch naming for this base route.
The separate routed worktree test checks a refusal before VM setup and
serves the branch hostname using an explicit `--branch`.
`linked::installed_linked_runtime` compares both clients against a linked
Compose project on Direct VM before and after shutdown. The primary has a
different service definition. `stream::installed_managed_named_volume`
checks the guest's user, managed values in exec and one-off run, restart
and offline storage reuse with a retained encrypted-store setting.
`authored::installed_routed_port_change` changes the selected value and
the HTTPS port. It verifies that a refused restart still serves the old
value, then applies the new value using the original port.
With `HACK_TEST_DIRECT_REFERENCE`, both clients read the same running
project under a Compose machine default. The test checks the selected
service addresses, the registry view from outside, and `open --json`
before and after a port or target change, restoration and shutdown.
While the Rust project is running, the TypeScript client repeats
`up --json` without specifying the profile. It must recognize the saved
profile and reject changed routes or `--refresh-images`. The original
boot and mapping must survive each request without setting up a pool.

The TypeScript CLI can read an authored Direct VM mapping. Its own
Direct startup requires a Compose file. The installed
`examples::installed_routed_owner_handoff` test uses the web and
PostgreSQL Compose example and the same Native bundle for both clients.
It changes clients at repeated `up`, in-place `restart` and `down`.
After an offline reopen it reverses their roles. Each step checks a
persistent SQL marker, the database process start time, a trusted HTTPS
response and the identity of the VM.

By default the test sets `HACK_RUNTIME_BACKEND=native`. For a second run
with a fresh root and a standard Apple Silicon build containing its verified
Native bundle, set `HACK_TEST_DIRECT_STANDARD=1`. This mode uses a scripted
Docker inventory. It checks the automatic engine decision, a registry change
during selection, an unreachable daemon and conflicting Compose data.
The image pull, VM, service and terminal are real in both modes. The standard
run also removes the Docker client from the test PATH. Automatic selection
must refuse an unknown inventory. With `runtime.engine` explicitly set to
`native`, the project can then start, restart, execute a command and stop
without a Docker client.

The [database tests](tests/direct_project/examples.rs) need a separate
fresh root for each case, the reference executable and pinned Caddy.
Use `--ignored --exact` with one of these filters.

* `examples::installed_web_postgres` uses the web example unchanged.
* `examples::runtime_bench::installed_inferred_route` starts the four-service
  runtime benchmark where the API returns 404 at its root. The first HTTPS
  request, PostgreSQL record and Redis check must work after a fresh start,
  repeat, restart and offline reopen. An additional Redis write must survive
  restart with the image's default save policy. The test checks all three guest daemons
  and releases the HTTPS listener. It needs registry access for the first
  start. Automatic engine selection uses a simulated empty Docker inventory.
* `examples::installed_setup_then_web_postgres` first checks that an
  unapproved checkout cannot start. It uses `HACK_TEST_DIRECT_STANDARD=1`
  and the pinned offline files in `HACK_TEST_NATIVE_INPUTS` for setup.
  After terminal consent, both clients use the saved grant without
  `HACK_NATIVE_SHARED_SOURCE`.
* `examples::installed_six_prebuilt_services` uses a published API image
  and a read-only bind to isolate the image path.
* `examples::installed_six_services_with_the_original_dockerfile` needs
  `HACK_TEST_DIRECT_BUILDKIT` set to the absolute path of the pinned
  BuildKit archive. The test uses Bun to generate the benchmark sources
  before launching the standalone CLI. It checks both sets of generated files
  through HTTPS, refuses changed inputs on restart and verifies that warm
  operations keep the same build receipt.
* `examples::installed_pull_then_first_offline_build` uses the same fixture.
  It pulls the three distinct images before the first launch and checks
  that the build and VM start only when `up -d --offline` runs.

These cases compare running and stopped reports and check HTTPS through the
project hostname. They verify the service list on a single Direct VM
without a pool, check that restart replaces the PostgreSQL process in
the same VM, then reopen the same table in a new VM with offline images.
At each checkpoint the guest agent must match the saved boot and report
`dockerd`, `containerd` and `buildkitd` stopped with no PID. This checks
the daemons managed by the agent. It does not enumerate user processes.
Add `--nocapture` to see wall times for each lifecycle command. These
individual observations are separate from paired performance runs.

Before the first launch, Rust distinguishes an absent Native home from a
configured home with no project. It answers service commands and log
requests without starting an instance or reading service values. A saved
pool mapping or pending operation still requires its own owner. On macOS,
`open --json` keeps the Local Network hint for `.local` names on stderr.
Run `initial::installed_initial_commands` with `--ignored --exact` and
both installed CLIs to compare these responses for legacy and authored
projects. This check uses an unavailable Docker socket and starts no VM.
With `HACK_TEST_DIRECT_STANDARD=1` it also checks automatic selection
against a scripted empty Docker inventory. That second check verifies
that Hack consulted the inventory and made no Docker changes.

For a differential run, set `HACK_TEST_DIRECT_REFERENCE` to a separate
installed TypeScript CLI with matching Native assets and the same engine
selection policy. For project status, the reference uses the Rust
installation’s Native assets. The lease identifies that exact runtime
path. With separate runtime paths, the test also checks that the
reference sees the running services without claiming their HTTPS route.
The test compares JSON from `projects --observe` (offline,
runtime and runtime summary), `status` and `ps` on the same running project
and again after shutdown. It validates the observation timestamps before
ignoring their values. It also compares exec output, exit codes, literal
arguments and selector refusals. When the paired runtime supports streams,
the installed test separately checks the guest PTY and one-off layer. The
archived client still refuses a one-off on a running boot. At the truncation limit
both clients must deliver exactly 30,207 bytes per stream. The older client
can name the pool limit in its warning. Rust must name the Direct VM limit.
The comparison also starts a supervised process through each CLI, checks
that a restart keeps one worker and uses the other CLI for shutdown. A
fresh home exercises cleanup after a failed readiness command. The tests
omit application output from failure messages.

Use a fresh empty `HACK_TEST_DIRECT_ROOT` for **each** test. Run one at a
time. The main workflow uses this command.

```sh
cargo test --locked --manifest-path packages/hack-cli/Cargo.toml --test direct_project -- --exact installed_direct_follow_dashboard_and_foreground_interrupt --ignored
```

To test the other workflows, replace the name after `--exact`.

* [`linux::installed_kvm_launches`](tests/direct_project/linux.rs) uses the
  [Linux KVM development bundle](../../docs/native/linux-kvm.md). Set
  `HACK_TEST_DIRECT_CLI` to the bundle's `hack` and use a fresh directory
  from `mktemp -d /tmp/hack-kvm.XXXXXXXX` for `HACK_TEST_DIRECT_ROOT`.
  The host needs access to KVM and the `busybox:1.37` registry image.
  The test checks the guest boot ID and compares failed launches with real
  program exits through pipes and terminals. It interrupts an attached
  command, checks that it ran once, then restarts and stops the project.
* `helpers::installed_shared_helper_lifecycle` isolates shared helper
  rollback, restart, normal and candidate shutdown and retry. It checks
  the hook order, saved claim and release of the helper port.
* `helpers::installed_helper_recovery` needs a separate TypeScript
  executable in `HACK_TEST_DIRECT_REFERENCE`. Each CLI starts a helper
  and a guest. The other CLI shuts down the guest while a second hard
  link prevents release of the claim. The test checks the idle guest,
  claim identity, acquisition list and hook order. The starting CLI
  then retries `down` after the extra link is gone. Neither retry may
  rerun hooks, start another helper or leave a listener behind.
* `stream::installed_local_directories` starts with an existing cache
  directory. The guest can persist new files without seeing or modifying
  files in the host cache. `stream::installed_missing_local_directory` starts
  without the last component. It verifies that `pull` leaves it absent and
  offline startup creates an empty directory with mode `0700`. Run the two
  tests separately. Both check exec, one-off run, restart and offline reopen
  with the TypeScript CLI in `HACK_TEST_DIRECT_REFERENCE`.
* `stream::installed_guest_exec_inheritance` checks the running guest's
  numeric user and group, working directory, hosts file and both Compose
  and managed values. It covers interactive and piped `exec`, one-off
  `run` and explicit work directory overrides.
* `examples::installed_authored_local_build` exercises an authored
  Dockerfile after a pull, image environment and working directory defaults,
  retained storage, a refused live edit and an
  offline rebuild. Set `HACK_TEST_DIRECT_BUILDKIT` to the pinned archive.
* `authored::installed_authored_first_restart` starts with a missing Native
  home. It checks that `restart` starts the selected profile and preserves
  the login pause. It verifies the service user, working directory and
  managed value via `exec`. The project must be idle after shutdown. Stopping an
  unused branch must preserve that idle record byte for byte. Repeat with
  `HACK_TEST_DIRECT_STANDARD=1` to check automatic selection.
* `authored::installed_inaccessible_image_directory_stops_first_start`
  needs a fresh home and registry access. An image with an inaccessible
  default directory must leave the project idle. Changing only the working
  directory must let the same user start the same image offline.
* `authored::installed_unedited_starter` needs the pinned Caddy settings,
  `HACK_TEST_DIRECT_STANDARD=1` and access to the image registry. It starts
  the project generated by `hack init --auto` without modifying its route,
  source mount or image. It checks that the same application answers over
  HTTPS after a warm start, that restart replaces it and that `projects`
  still lists the Direct VM when Docker is absent. The test first verifies
  refusal without the share grant. After granting access to the isolated
  checkout at startup, it runs both a service command and a one-off command
  without passing another grant.
* `authored::installed_routed_authored_worktree` requires the Caddy settings above
  and a separate `HACK_TEST_DIRECT_REFERENCE` with Direct VM observation.
  It compares the complete project row for `linked` and `Linked` while the
  service is running and after shutdown.
* `authored::processes::installed_authored_process_owner` needs the process-aware
  runtime and installed supervisor. It checks a branch-scoped worker and
  an adopted listener through restart, stop and offline reopen. It also
  verifies that a legacy branch spelling cannot select this worker.
* `authored::processes::installed_routed_process_owner` also requires pinned
  Caddy and the runtime with route and storage support for host processes.
  It checks the HTTPS response and persistent data before and after restart
  and again on an offline reopen.
* `authored::processes::installed_guest_service_endpoint` also needs guest
  service aliases. It sends requests to a second service from both
  `hack exec` and `hack run`, with the same checks after restart and reopen.

## Build and test

Run these commands from the repository root with the pinned Rust toolchain.
The host terminal tests use Python 3 and the shared PTY fixture.

```sh
cargo build --locked --release --manifest-path packages/hack-cli/Cargo.toml
cargo test --locked --manifest-path packages/hack-cli/Cargo.toml
packages/hack-cli/target/release/hack help exec
```

To compare a standalone Rust executable with the TypeScript CLI, build
the reference and run the differential tests explicitly. The tests put
each command in a fresh project and compare terminal bytes and exit
status, container arguments, lifecycle reports and private overlay files.
They use a real PTY and a scripted Docker command.

```sh
bun run build
HACK_CLI_REFERENCE="$PWD/dist/hack-cli-compat" \
  cargo test --locked --manifest-path packages/hack-cli/Cargo.toml --test reference -- --ignored
```

The Linux Docker rehearsal runs the same workflow with either executable.
Use a local image containing `/bin/sh`, `sleep`, `/usr/bin/printenv`, `grep` and
`/usr/bin/tty` with no declared volumes. It needs Docker Compose, jq,
util-linux `script` and GNU coreutils. It uses a temporary home and a
unique project, runs without container networking or host mounts, then
checks that shutdown removed the project's containers and networks.
The rehearsal verifies that a labeled volume keeps its identity across
restart and shutdown, then removes that test volume.

```sh
bash tests/e2e/rust-cli-compose.sh packages/hack-cli/target/release/hack ubuntu:24.04
bash tests/e2e/rust-cli-compose.sh dist/hack-cli-compat ubuntu:24.04
```

For a live lifecycle handoff on Linux, supply the separate reference as
the third argument. The supervisor case needs the installed helper beside
each executable. Add `mux` to use a private tmux server with no supervisor
beside the Rust CLI. Each case starts two host processes, a loopback
helper and a networkless container. Node runs the sample helper.
Both clients must adopt the same processes and helper, restart the
project and release the last claim. Only the named host values may
reach the helper. Containers must see their own service values. The last start checks masking with a generated local key and
a synthetic value. The PTY checks below use both runners with a simulated
Docker client.

```sh
bash tests/e2e/rust-cli-compose.sh dist/hack ubuntu:24.04 dist/hack-cli-compat
bash tests/e2e/rust-cli-compose.sh dist/hack ubuntu:24.04 dist/hack-cli-compat mux
HACK_TEST_CLI_ARCHIVE="$PWD/dist" cargo test --locked --manifest-path packages/hack-cli/Cargo.toml --test compose_project -- --ignored
```

Run `bun run check:native-plan-cli` after `bun run build` and
`bun run build:config-compiler`. After `bun run build:release`, use
`bun run check:native-plan-cli --release`. A versioned CLI requires its
matching compiler even if the TypeScript companion is also missing.
The development binary can validate a project on its own. Both checks
compare the validation result and diagnostics without the TypeScript companion.

Cargo reads the package version from the root `package.json`. A release
build can set `HACK_CLI_BUILD_VERSION` to a semantic version. The build
uses the committed `commands.jsonl` catalog and requires no JavaScript
runtime or package install. Run `bun run docs:cli-reference` after changing
the command declarations. The CLI reference tests compare both generated
files with the same source. The same generator preserves the static agent
guides and standard MCP snippets in `agent-text.json`. Previewing them
does not inspect a project or write a client configuration. A catalog
entry provides syntax and help. Execution also needs a handler.
`activity.json` carries the public error codes, activity enums and names
of agent environment markers. It includes no environment values.
`inspection.json` carries the public target and task refusal messages,
capabilities, effects and argument rules. `docker.json` carries the
transport variable names, inspect templates and bounded file reader.
Regenerate these files with the same command.

## MCP over stdio

`hack mcp serve` accepts newline-delimited JSON-RPC. The server reads
`mcp.json`, which the reference generator builds by connecting an in-memory
client to the TypeScript server. The catalog contains the public prompts,
tool schemas, annotations, limits and refusals. Generation never runs a tool.
The Rust executable serves the catalog and validates arguments itself.

A `hack-init` prompt inventories only a named root. Without `repoRoot` it
uses the generic template and states that no inventory ran. A failed
inventory reports the error code without the path or underlying message.

Each server process has one caller ID. A tool uses its explicit
`HACK_MCP_COMMAND`, a `hack` on PATH, or the running executable. A pending
Native candidate skips PATH. A different executable receives no Hack
decryption keys. Set up clients with a trusted PATH. Each tool's underlying
command still has the dispatch conditions listed in
[the inventory](COMPATIBILITY.md). The server never repeats a command
after launch. Invalid arguments and project refusals return
`spawned: false` before a child or audit record exists.

An environment tool returns only selected metadata. Raw child output
stays out of both the structured result and its text copy, even on failure.
The inspection tools check target, task and refusal fields against the CLI
contracts. A refused recipe cannot supply executable arguments. A
background start records a program name, argument count and digest in
the private `mcp-audit.log`. Read and inspect skip the audit. Other tools
log the command, so keep sensitive values out of arguments.

Cancellation, a deadline, a broken transport or EOF stops an outstanding
child and its process group. The server shares an 8 MiB capture limit
between stdout and stderr and bounds each tool response to 9.5 MiB,
including its encoded text. A log cutoff counts actual log events and
preserves any earlier backend failure. A new call starts a new stream.

Use the offline [stdio comparison](../../tests/e2e/rust-cli-mcp.sh) with
a Rust CLI, a local Linux image and a compiled TypeScript reference.
It compares schemas, prompts, argument boundaries, selectors, refusals,
audit behavior and child lifetimes with a simulated backend. It also runs
the Rust target, task list and environment commands through the server
without an adjacent companion.

## Explicit setup

`hack setup tmux` looks for the XDG configuration under the user's home
and then `~/.tmux.conf`. A terminal offers a file and binding choice.
An unattended install uses prefix + s. Use `--check` for inspection or
`--remove` to remove the exact generated binding. Edited popups stay put.
Hack does not run tmux or reload the session.

`hack setup codex` installs the checked-in `hack-cli` and `hack-init`
skills under the selected project's `.codex/skills`. Use `--global` to
select the user's home. Both installation and removal compare file
contents with the current render and the history exported from the
TypeScript ownership rules. Edited files, redirected paths and other
files in a skill directory are preserved. A check never installs a skill.
The retired instruction, hooks and automatic sync commands report a
usage error. No setup step runs during ordinary CLI use.

Run `hack setup migrate` to preview the standalone skills that the Hack
plugin replaces. Choose `--global` or `--all-scopes` to include home
settings. Review the enabled client plugins in a fresh session first.
`--apply` requires a verified replacement for each removable skill unless
you explicitly skip that client's check. It leaves Cursor rules, linked
paths and customized files in place.

The command writes a private version 1 manifest under
`$HACK_HOME/agent-migrations` before removing any skill. Keep it for
`hack setup migrate --rollback-manifest PATH`. An interrupted migration can
use the original applying manifest. Recovery checks the target paths,
hashes and ownership of every entry first. A different file at a restore
path remains in place. Review the reported conflict before retrying.

Use `hack mcp print --all` to preview the three client entries without
writing a file or starting a server. Use `hack mcp install --codex`,
`--cursor` or `--claude` to install the selection at the specified path.
A terminal can select several clients. With `hack setup mcp`, select
clients explicitly. The setup command searches for a project root and
also accepts `--check` and `--remove`.

The shared server option requires both `--bundle` and `--cli`. Hack
checks the bundle's host, protocol versions, file list, ownership,
permissions and digests. Only installation creates the private runtime
directory. A normal install keeps an existing launch command. Selecting
a bundle updates stdio entries and keeps extra client settings. A
non-stdio entry cannot be replaced with a bundle. Codex changes must
parse back to the expected document before a write. The [Rust stdio server](#mcp-over-stdio)
can run on its own. Each tool still depends on the command it invokes.

Run the standalone setup tests with `--test setup` and repeat with
`HACK_CLI_REFERENCE` set to a TypeScript build from the same revision
and `--test setup -- --ignored` for output and file comparisons. The fixtures use isolated client homes.

Use `bun run build` and `bun run build:config-compiler` for the local
bundle. Test `./dist/hack`. The Hack toolchain service provides a
`rust-cli` task for formatting, lint and release-mode tests on Linux.
Host-specific checks still need their target host.

## Dispatch and output

The clap parser builds the selected command family on demand. The child
program owns its arguments once passthrough begins. Keep schema changes
covered by the tests in `src/cli.rs`, including help for commands with
required positionals. Render results on stdout, progress and human
diagnostics on stderr. Preserve the JSON schema for each operation.

On Compose, the same [local directory declarations](#local-directories-on-direct-vm)
apply to startup, restart and `run`. Hack merges the override before the runtime
metadata. Each generated volume has the `hack.local-directory` label with the
relative path and the `hack.cache.disposable` label set to `true`. Containers
see the volume in place of the checkout cache and inherit the original
mount's read-only setting. A stop preserves the volume even if the source
directory is gone. If only the final directory is missing, Compose startup
and one-off runs create it as the invoking user with mode `0700`. This
requires a verified parent inside the checkout. Direct VM and data
inspection require existing directories. Rust rechecks directory identities
and the generated file before running the command. Combinations with separate dependency cache
installers still use the compatibility executable.

For local Compose projects, pass `--json --progress` to `hack up`, `hack down`
or `hack restart` to stream newline-delimited JSON on stdout. The first line identifies the project and action. Project
phases have a null service. A targeted restart skips the whole-project stop
phases. Final service events reflect the result, followed by one compact
JSON envelope. A SIGINT or SIGTERM after the start line closes the stream
with `E_CANCELLED` while stdout remains writable. Check `hack ps` before
retrying an interrupted change.

A refusal before the stream starts uses the ordinary JSON envelope.
Native commands and `down --service` reject progress.

During Compose startup or restart, Rust watches locked dependency cache
installers for the selected services. Each installer can report `waiting`,
`installing`, `verifying`, `ready` and `failed` once per launch. Hack checks
the container ID, project, service and start time before following its logs.
Only complete protocol lines become progress events. If Docker cannot
supply the event feed, Compose continues with its original timeout. The
final JSON result determines whether startup succeeded.

If Clap rejects the original argv, `src/cli/usage.rs` uses the same catalog
to distinguish misplaced options from unknown ones. It resolves the command
from parsed positionals, so a path value that names a command stays a value.
The child cannot select Hack's JSON error mode. Usage errors omit positional
values, inline option values and malformed option names.

From the repository root on Linux, compare argument handling against a
TypeScript reference built from the same catalog. The test mounts each
binary in its own directory in an offline container. It exercises unknown
options across the local catalog, missing arguments, grouped flags, help
and child boundaries.

```sh
bash tests/e2e/rust-cli-arguments.sh dist/hack ubuntu:24.04 dist/hack-cli-compat
bash tests/e2e/rust-cli-selection.sh dist/hack ubuntu:24.04 dist/hack-cli-compat
```

When a handler declines a project operation, a read-only lookup can still
identify a missing project, an unregistered name or conflicting selectors.
The lookup checks ancestors for both project formats and legacy directories.
Uncertain registrations, inaccessible inputs and pending adoption stay with
the existing resolver. Missing-project diagnostics preserve sensitive
`env get` errors, avoid reading stdin and keep child flags out of the parent
error mode. Lifecycle commands check engine-specific options before
reporting a missing checkout. Custom Native installers and some timing
requests can still need the compatibility executable.

With the bundled runtime, `native setup` shows the pinned downloads
and waits for consent before starting the installer. A second, independent
question can grant a Compose checkout to the VM, including ignored files.
Both questions default to no. `--accept-downloads` answers only the first.
Use `--no-interactive` or `--json` to skip the checkout question. An existing
settings file or an explicit `HACK_NATIVE_SHARED_SOURCE` setting also skips it.
Offline setup uses the supplied archives without a download prompt.

The checkout question appears only after the installer confirms success.
Canceling it leaves the installation intact. The CLI rechecks the project,
its name and the settings directory before creating a private grant. It
never replaces an existing file or runs setup again to retry a grant.

`init --auto --manual` creates the placeholder service in the selected format.
A standard installation uses the destination of `--path` to select the engine.
For an empty destination, it honors the global engine or the installed
capability without calling Docker. Existing Compose projects use the same
inventory check as project commands before the wizard starts. The format
flag and engine selection are independent.

Run `init` in a terminal to choose scripts or enter service images, working
directories, ports and commands. Use Space to toggle a script, then Enter
to confirm the selection. Escape cancels before publication.

For an existing Compose setup, `init --compose` asks whether to replace
the scaffold. Press Enter to keep the setup. If you confirm, Hack updates
the project configuration, Compose file, README, default environment
contract and managed ignore rules. It keeps unrelated files and runtime
state in place. Hack checks the files again before each write. If another
edit interrupts the update, inspect the files already written before
retrying. `init --auto` never replaces an existing directory.

The PTY check in `tests/e2e/rust-cli-init.sh` compares both clients'
project files after confirmation, refusal and cancellation.

A plain `init --auto` discovers scripts in package.json, npm workspaces,
pnpm-workspace.yaml and conventional package directories. It reads manifests
without launching a script. Duplicate scripts, conflicting ports and likely
backing services are reported. Empty projects receive a placeholder.
The project format
defaults to native. Use `--compose` for a Compose file. The runtime engine
is selected separately. Native project files pass the linked configuration
compiler before publication. Existing projects and incompatible root
Compose files get diagnostics before any write. A new directory and its
initial registration use a shared registry lock. The directory appears
before registration, so if the registry update fails, inspect both
`.hack/` and `hack projects` before retrying.

`agent onboard` prints the project inventory. `agent init --client print`
adds a link to the patterns guide. With a terminal, `agent init` can hand
the same text to the selected client. `init --compose --with codex` and
`--with claude` print the handoff instead when running without a terminal.
The automatic form preserves an existing setup. Only the chosen client
receives the prompt, as one argument. A client failure never reruns setup.
Review the prompt before sharing it. It includes script commands and service
names. Discovery checks names and manifest keys for pins, lockfiles and
environment files. A legacy project without a configured host can still
use `DEV_HOST` from its project dotenv file. An unfinished quote stops that
handoff to prevent the following lines from becoming part of the host.

Use `config import --dry-run --path <checkout>` to preview a conversion
of `.hack/hack.config.json` and `.hack/docker-compose.yml`. Add `--json`
for source pointers, locations and conversion decisions. A complete report
means every field mapped and the candidate passed the linked compiler.
It says nothing about the state of existing containers or volumes. No
candidate document, source values or mounted file contents are printed.
The preview checks that the same inputs are still selected before returning.
It never starts a service or writes a project file.

Use a directory checkout without dotenv files or local overrides for this
preview. The importer refuses ambiguous scalars, references, duplicate keys,
unresolved interpolation and settings that the native format cannot apply.
It retains the distinction between services and completion jobs. It can
describe explicit bridge attachments, checkout routes and static grants.
Use `config adopt --dry-run` to check whether the installed Compose
resources can stay in place. The Rust preview handles a primary checkout
with static services and named volumes. It checks the engine, project
labels, full container IDs, mounts, network membership and Compose hashes.
The original containers must be stopped unless you pass `--stop`. With
`--dry-run`, that flag only previews the decision. A changed source or
resource can invalidate the report. A successful preview grants no right to
reuse the observations in a subsequent write.

The [adoption comparison](../../tests/e2e/rust-cli-config-adopt.sh)
checks refusal messages and the sequence of Docker reads in isolation.
It exercises both directions of publication and rollback, compares
service commands, and interrupts stops. A real terminal test delays the
log client during shutdown and checks that it releases its lock before
another action. The Docker replies in that test are synthetic.

Run `config adopt` without `--dry-run` to publish the converted project.
The Rust writer handles a primary Git checkout with static image services,
named volumes and one default or explicitly owned bridge. It stores private
copies and a receipt under `.hack/.internal/legacy-compose-adoption-v1`.
The original files move into the selected generation. The containers and
volumes stay in place. Use `--stop` only when you want Hack to stop those
specific containers. A failed or interrupted stop keeps its pending
operation. Use `--recover --stop` to retry that operation explicitly.

An active adoption receipt keeps this checkout on Compose under automatic
selection. If you explicitly select Native, the command stops before
contacting Docker. Resolve conflicting project files before retrying. A
missing project file leaves the receipt in place. Hack will not start a
parent project or create a new VM to replace the adopted generation.

On an active project, `up -d`, `restart` and `down` act on the original
container IDs. To start or restart a subset, use `up -d SERVICE` or
`restart SERVICE`. The retained operation checks each selected container
afterward, including when you pass `--wait`. Stop the whole adopted project
with `down`. The `--service` option for `down` requires a classic Compose
project. `ps` reports container state. Use `logs SERVICE` or
`exec SERVICE COMMAND` to address a single retained service. A request
to recreate a container or start a one-off job fails. Hack checks the
saved files, engine, mounts, networks and service IDs again before each
change. Replacing the private project file with an identical private copy
can update its recorded identity. Editing it requires rollback.

Use foreground `exec` for a retained service. Detached exec and one-off
containers are unavailable after adoption. `pull` requires a classic
Compose project.

An interactive `exec` restores the terminal modes after a normal exit or
interruption. On an init console with no controlling process group, it
uses the supplied streams without changing the foreground group.

After a failed or interrupted service change, use `down --recover` to
stop the retained containers and clear the pending action. Hack checks
their stopped state before it clears the receipt. It never retries the
original start or restart in recovery.

Use `config adopt --recover` to finish an interrupted switch. To go back,
stop the original containers and use `config adopt --rollback`, or add
`--recover` for an interrupted rollback. A changed candidate is archived
separately and the result names its path. An unrelated file at a required
destination blocks the move. Keep the saved generation for recovery.
Linked checkouts, other candidate formats, builds, routed services and
interrupted lock recovery still use the compatibility command.

Setting `HACK_CONFIG_COMPILER_BINARY` selects the compatibility command
before the import or adoption command opens the project.

[Compare previews](../../tests/e2e/rust-cli-config-import.sh) with a local
test image and the built compatibility executable beside its compiler.
The test mounts the Rust CLI alone and uses disposable input files.

`config validate` checks the selected Compose project's JSON settings
(or its legacy TOML file when JSON is absent). It checks ownership, runtime
and routing options, local directories, shared helpers, prerequisites and
remote targets without executing tools or parsing the Compose service graph.
It returns `kind: "compose"` on success in JSON mode. Use `config plan` for
native projects. With a nested `.dev` directory, an enclosing `.hack`
Compose project takes precedence up to the nearest native boundary.
Invalid document diagnostics omit unexpected token values. The exact
wording can differ from Bun's parser.

Use `hack use` to compare running Compose service targets and pending
checkout preferences. A running target comes from container labels. Its
source appears only when the project launch record agrees. The address
of a target backed by an environment variable shows the variable name.
`hack use db=local,cache=west` changes pending choices only after a
successful inspection across all profiles finds no active copy. The
writer merges concurrent changes under the checkout lock and verifies
the previous file, project and managed inputs again before replacing it.

In `hack ps`, a remote name and target appear together only when the
container labels agree with this checkout, branch and target definition.
A stale digest, ambiguous replicas or a missing label leaves the target
unknown. A one-off container cannot establish the selection. Use
`hack down` followed by `hack up --detach` to change the running target.
A partial start, restart or one-off run cannot select a different target.

For a whole-project start, `hack up --detach --use db=other` selects
a target for that invocation. In a noninteractive shell, name any target
that requires confirmation explicitly. Hack checks the Compose graph
before stopping inactive backing services. A required dependency on an
inactive service blocks the change. Provide defaults for Compose
interpolation so that shutdown can load the model without the bindings.
The generated overrides reference variables. They contain no resolved
addresses from managed values. A service binding can override its global
value without changing the Docker client. Shutdown hooks use the observed
selection, even when the saved preference has changed.

When a target declares prerequisites, Hack checks each one once,
in declaration order, before startup hooks. Tool names resolve from
the caller's PATH. Checks run in the checkout without project dotenv
overrides or Hack key material. Their output is discarded. Hack stops
the check's process group even if the leader exits first. A timeout,
signal or unconfirmed cleanup stops the start. An interactive terminal
can offer to run the declared login command after an ordinary failure.
Hack runs the login only on consent, then checks again. JSON and
noninteractive commands report the failure without starting login.

For a service marked `hack.dependencies.bootstrap=true` or running
a detected package install, Hack checks uppercase variable references in
the checkout's `.npmrc`, `.yarnrc.yml` and `bunfig.toml`. A required value
must be nonempty in the installer's effective Hack environment. A value
in the caller's shell or another service is insufficient. Errors list
variable names and source locations. A registry file change during
preparation invalidates the start before the next operation.

For a dependency cache, the shared volume name includes the base
project, logical volume and a fingerprint of the declared platform,
installer image or build, lockfiles and runtime files. An unresolved
identity leaves the original Compose volumes in place. A running service
can skip dependency setup only if its container ID, project, service,
running state and mounted cache names all match. If a fingerprint input
changes before launch, retry the command to recalculate the volume.

For `locked-v1`, Hack mounts a content-addressed, read-only installer.
The script must be readable by a non-root container, including when the
host uses a private umask. It lives in the private runtime directory.
Managed environment values stay out of the script and the Compose override
stays owner-only. An explicit replacement command for the installer is
refused.

For a scoped start, restart or foreground run, Hack runs the selected
installers in name order before changing the consumer. Installer output
goes to stderr. Failure, cancellation or a changed input stops dispatch.
Detached startup and restart use the Compose startup budget per installer.
Attached startup and foreground runs allow ten minutes per installer.
A detached one-off that requires an installer must run in the foreground
instead, or use `exec --detach` against an already running service.

When a running Compose service needs an environment refresh, the suggested
command keeps the active candidate launcher and selects the Compose engine.
A stable installation uses `hack env apply`. Shell quoting preserves paths
and selectors containing whitespace or punctuation.

The Rust entry point handles help, version, `log-pipe`, the dashboard and supported
forms of config inspection, env reads and writes, native setup, recovery,
sharing, disk usage, temporary aliases, service status, logs and command
execution. The selector checks the input format, engine, options and
installation before choosing a handler. Some combinations and commands,
including attached launches and dead-owner recovery, still use the
compatibility CLI. The complete installation includes that executable.
On unsupported hosts, ordinary commands in a Compose-format checkout
that explicitly selects Native report the platform limitation before
contacting Docker. An explicit development runtime keeps its own checks.
A standalone Cargo binary cannot run commands that need compatibility. The
[dispatch inventory](COMPATIBILITY.md) lists the owner of every command.

The Rust writer creates named overlays and edits canonical format-1 and
format-2 layers. It selects the checkout and destination before reading
`--value-stdin`, checks the prior file and lock at publication, and validates
the proposed mapping with the scalar reader used for service commands.
Local files use a private, self-ignoring staging directory. A cancellation
or late conflict ends the command without replaying input.

In a terminal, `env add` prompts for a value kind, a service or custom
scope, a key and a value. For a named key, omit the value to enter it
interactively. A secret prompt disables echo before asking. The terminal
is restored on confirmation, cancellation and interruption. Interactive
`env unset` asks for confirmation, including for legacy Compose files when
the keychain is disabled. Declining or cancelling leaves the entry and Git
exclusions alone. With `--no-interactive` it accepts the default and removes
the entry.

In a linked checkout, inherited local YAML layers affect format selection.
A primary checkout with only a shared layer or a legacy dotenv file leaves
the linked checkout's legacy target in place. The Rust writer checks the
selected checkout, primary, layer set and prior file again after the prompt
or piped input. A change that invalidates the edit ends the command.

Legacy Compose projects without managed YAML can list or explain a
version 1 contract, including a missing or empty contract. A service filter
includes global rows. The report distinguishes a missing entry, a dotenv
value, a process fallback and a stored value. `--plaintext-values` includes
only plain dotenv entries. A secret declaration ignores overlay plaintext
and produces a warning. The reader checks the selected global and project
settings, contract, dotenv files and any encrypted store it used before
returning. An OS keychain failure ends the request. No report provisions
a key or writes a migration journal.

`env list` omits values by default. `--plaintext-values --json` includes
only plaintext. `--show-values` and its alias `--show-secrets` can reveal
managed values only when both input and output are terminals and prompts
are enabled. External references show the provider without fetching a value.

`env get` opens just the requested value. A key override selects only the
named variable or file. Without an override the checkout, shared Git
directory and primary checkout take precedence over the environment.
Format 2 authenticates the layer ID, layer name, original scope and source
key. The writer keeps identical ciphertext when the plaintext and context
match. `env set --ref` checks the provider syntax without running it.
Listing shows the provider. Explaining a reference includes its location.

For a version 1 layer with plain strings and nulls, `env set` accepts
equivalent YAML indentation, quoting and flow mappings. A write uses
the standard layout. Removing a missing key leaves the original file
unchanged. To avoid losing content, edits involving comments, unknown
fields or scalar types that would change can still transfer before the
command reads a piped value.

Environment commands can start from a planned subdirectory below the
checkout. A write checks the selection again before publication. If a
different project appears there while the command waits for input, the
edit stops without reusing the input. A plaintext version 1 layer may
omit the environment name and empty scopes. A successful set writes
those defaults explicitly. Removing an absent key leaves the original
file intact. Service-specific edits require layers because a legacy
dotenv file has only one value per key.

With no layers, Compose projects can still set a global plaintext value
in `.hack/.env` or its named overlay. Hack warns when the contract
does not declare the key. The writer checks the contract, the selected
backend, the original file and Git privacy before replacing the file
with mode `0600`. It leaves the working tree's ignore file alone.
If keychain access is disabled, a plaintext unset reports that the
store was not checked. Mirrored values, active store deletions and
files with custom syntax still use the compatibility executable.

For an external value, `env get` asks for that key alone. A host command
resolves the references that win for its scope and target. A local
override can replace a reference. The CLI rejects provider-supplied
Docker, Compose, BuildKit, Buildx and Hack controls before resolution.
Authored Native delivery refuses unresolved references before reading
a project key, stopping a service or requesting a runtime change.

For 1Password, install `op` on an absolute PATH entry or specify its
absolute path with `HACK_OP_PATH`. Hack excludes the project, surrounding
repositories and their registered worktrees. An unreadable repository
layout stops resolution. The CLI checks every reference before running
the provider and reads a distinct reference once per invocation. Limits
are 64 references, 64 KiB of UTF-8 text per value, ten seconds per read
and one minute overall. The reader preserves whitespace, discards provider
diagnostics and stops the process group on cancellation. A failed or stale
read stops delivery without rerunning the provider. External answers are
kept in memory and never stored in an env layer.

When a first write needs a project key, Rust checks the other layers for
ciphertext before creating a v2 key. It repeats that check after reading
input. Primary and linked checkouts share the Git common directory lock.
A primary checkout ignores its new key before publishing it. A linked
checkout uses the shared file, adopting an existing primary key when
needed. Keys are published as complete owner-only files. A second writer
may adopt the winner only while the original layers still match. Once a
writer has selected an existing key it refuses a change of source or key.
A timeout leaves the lock in place. Recovery requires a confirmed dead
owner and an exclusive recovery directory.

`env migrate` previews legacy dotenv files, version 1 `hack.env.json`
contracts and direct Compose `env_file` entries without printing values.
It checks the service audience and overlay precedence. The preview checks
the shared and local base layers even when it finds no dotenv values to
import. A malformed base layer stops preparation before a journal is
created. An unrelated overlay cannot block that preview. A project with
existing layers must deliver the declared values before the CLI removes
Compose references. `--apply` requires consent for
tracked changes. It records private preimages and payloads outside the
checkout, locks each publication and resumes from the same snapshot after
interruption. A first editor save can defer a Compose repair. Explicit
apply extends the existing journal and invalidates the previous start
receipt. A later rollback still uses the original snapshot.

Cleanup requires a successful start of the full project. Run
`hack env migrate --cleanup` to preview removals, then
add `--apply` to check the snapshot, layer versions and delivery again
under the writers' locks. A failed or scoped start cannot validate cleanup.
Use `--rollback-manifest PATH` to restore the original files. If a file
changed later, inspect it before using `--preserve-changes` to keep that
edit in the private snapshot. Rollback retains newly provisioned project
keys, their ignore rules and staging guards. The original encrypted store
and its key remain in place. Migration with inherited inputs or keychain providers
can still transfer.

The default JSON listing includes materialized key names and omits their
values. Loose project files trigger a warning per file and mode for 24
hours. `hack env fix-perms` clears the warning history after repair.
`env hydrate` reads up to 1 MiB from piped stdin or from `--file`. The
file can be a regular file, a named pipe or a shell process substitution
such as `--file <(producer)`. Hack checks the destination before opening
the pipe and verifies its identity before reading. A connected writer can
pause between entries. Hack waits for EOF without changing the shell's
file flags. A signal can cancel the wait for a writer or the rest of a
batch. Once reading begins, an error never triggers a second read or a
transfer. The command rejects duplicate keys, checks existing ciphertext and refuses to
replace a secret with plaintext. It takes the batch lock before the layer
lock. An identical batch preserves the prior layer and its permissions.
A plaintext import also accepts hand-edited version 1 mappings when the
writer can round-trip all fields and scalar types. Reordering or reindenting
such a file does not trigger a rewrite on an unchanged import. Comments,
ambiguous scalars and custom fields can still require the compatibility
executable before input is read.
`env protect` inventories names without opening values. A named request
checks every target and existing ciphertext before the first write.
Each file has a separate lock. If a later file changes, inspect the
inventory again before retrying.

`env materialize` explicitly exports the selected Compose values to
`.hack/.env` and records input digests in `.hack/.env.state.json`. Both
outputs use mode `0600`. In a Git checkout with read-only metadata,
verify that both files are [ignored](../../docs/env.md#ignore-rules-committed-hackgitignore)
before exporting values. A missing selected configuration fails with a short
diagnostic. The Rust CLI omits the JavaScript stack trace. When an older
`.env` has no state file or contract, Hack checks each value against the
base global environment before replacing it. A value that only matches
the selected overlay or service is still at risk. The diagnostic names
missing keys and counts malformed names without printing their contents.
Legacy contract recovery, ambiguous syntax, custom YAML and provider calls
can still require the compatibility executable.

The OS-keychain commands `secrets get`, `secrets set` and
`secrets delete` use the Security framework on macOS and load libsecret
on demand on Linux. They use the same service and account as the older
client. The default deadline is 60 seconds. Set `HACK_KEYCHAIN_TIMEOUT_MS`
to an integer from 1000 through 600000 to change it. If a write or
deletion times out, check the store before retrying. A timed-out
operation can still take effect.

With `HACK_DEBUG=1`, a missing prompt or keychain refusal can include
a Rust source filename and line number on stderr. That extra line omits
provider details, directory paths and hidden input. All four `secrets`
commands stay in Rust in debug mode.

The value for `set` comes from a hidden terminal prompt. Deletion needs
confirmation or `--yes`. Only an explicit `get` sends the value to stdout.
The [Linux compatibility test](../../tests/e2e/rust-cli-keyring.sh) uses
a fresh desktop bus and temporary home in a disposable container. The
ordinary CLI tests disable keychain access.

Use `hack secrets retire-store --path DIR` only after a missing or wrong
key has made an encrypted store unusable. Other shells can override the
key. Check them before passing `--allow-unchecked`. The CLI still checks
known keys, including registered worktrees and the OS keychain. A working
key blocks retirement even when another key takes priority. Unreadable
active keys, ambiguous configuration, invalid envelopes and symlinked
store files also block the move.

Confirmation defaults to no. A non-interactive run requires `--yes`.
Hack checks the target again under the store lock and moves the original
file to a new private sibling directory with a UTC timestamp. It leaves
the key alone. To restore, first confirm the original location is vacant,
then follow the printed move command. If a path contains escaped control
characters, use the actual filename in a file manager. The launcher binds the selected CLI home before checking the store,
including in debug mode.

`env fix-perms` works on ordinary files in the selected checkout. It verifies
each open file before tightening its mode. `env backend status` reports
the effective configuration, including project overrides. `env backend use`
sets and reports the global selection before any explicit provisioning.
`env backend use encrypted_file --provision-key` takes the shared key file
lock and publishes with mode 0600. It keeps an existing key and refuses
to replace it with a different environment value. For a missing or empty
key, it checks the store before publishing. Only an absent or zero-byte
store permits generation. A supplied key or a key recovered from the OS
must authenticate any nonempty store. This also applies to recovery from
the keychain, where the TypeScript implementation can persist first.
A failed provisioning attempt leaves the global selection in effect.

`config show --json` reads the selected Compose checkout and its inherited
layers. Each layer includes a revision for editing. The report hides private
values, including earlier values of a key that another active layer marks
private. A malformed project document returns a diagnostic and only the
project layer. The editor reads metadata without unlocking the secret store.
An environment document with duplicate keys can still be viewed with the
last value for each key. Its raw source is withheld.

Use `config validate --stdin --json` to check a patch with the base revisions
from `config show`. A preview returns issues and masked source without
provisioning a key or writing a layer. `config apply --json` accepts the
same request on standard input. Include a revision for each changed layer.
Known stale revisions stop the save before any file changes. Keep private
placeholders in their original fields when replacing the source. Edit
environment entries through structured changes.

A save checks the layer locks, key source and checkout as it publishes each
file. A late conflict can leave earlier changes in place. Read the changed
layer IDs in the error and reload before saving again. The editor can hand
an unsupported request to the compatibility command during preflight.
It never retries publication through another implementation.

The first environment edit in a Compose checkout can migrate a legacy
`hack.env.json` contract. Validation checks scoped plaintext entries, overlay
precedence, the resulting layer sizes and consent for tracked files. It
leaves the old store locked. Apply can also migrate a configured encrypted
file. Only the selected project's declared entries go into the new layers.
Legacy inputs remain available for recovery.

In a Compose project with a version 1 contract and no YAML layers, `env add`,
`env hydrate`, `env overlay add` and `env materialize` can also migrate on
first use. A malformed input batch leaves the old files alone. Before
replacing an original dotenv, materialization verifies the recovery copy
and holds the migration lock while it writes the export and its state.

`env get` can read a single contract value without starting a migration.
Host and env shells and foreground commands offer the migration at a
terminal. Declining runs the command once with the original scoped values.
Noninteractive invocations can migrate automatically. Keep the originals
until you have checked delivery. Use `hack env migrate --cleanup` to
preview removal. A changed input cancels the command before launch.

In a project with just a plain dotenv, Compose reads the file itself.
Hack checks for changes before dispatch. It leaves the file in place,
keeps undeclared keys out of its own client environment and does not
offer a migration. A quoted shell operator or URL in a YAML scalar is
ordinary text. YAML aliases and custom tags still need the full reader.

Compose startup, restart and one-off commands can use an existing contract
without migrating it. When a terminal is available, the CLI offers migration
once per request. Noninteractive commands keep the contract and print a
single reminder. Generated Compose overrides contain variable names. The
client receives values in its process environment. A deferred Compose repair
cannot count as a validated start for cleanup.

The editor saves the originals outside the checkout and records migration
writes before publishing the requested edits. The journal tracks each
edit's original and intended revision. An interrupted migration requires
recovery before the next save. A project-only edit cannot remove a private
overlay setting while its filename or old store could expose it.

`config set` parses typed values and quoted paths before editing JSON.
Ordinary Compose edits take the shared project lock before reading and
refresh the registration after a change. Setting `runtime.engine`
explicitly checks the selected file and validates authored project inputs.
The command leaves running projects, images and volumes alone.

These writers use exclusive creation for new files. For an existing file
they preserve its permissions and group, hold an advisory lock on the
original file and recheck its identity and contents before replacement.
Another program can ignore the lock. If a write cannot be confirmed,
inspect the selected file before retrying.

A candidate launcher selects the CLI and Native homes for environment,
host and secret commands before they read a registration, settings or a
migration journal. The command discards the pending selection. A conflicting
Native home fails before a prompt or command can run.

`env apply` checks the requested checkout and its migration journal, then
invokes the same executable's restart path once. An unfinished migration
or rollback stops the command first. The restart resolves services, local
settings and the selected environment. A different `hack` on PATH or an
MCP override cannot take over. An explicit login restart keeps its login
flag and project ID. It disables Git hooks and filesystem monitoring.
A manual restart discards a stray login project ID. Neither restart
inherits the daemon login marker. The [Linux comparison](../../tests/e2e/rust-cli-env-apply.sh)
uses an isolated registry and checks both text and JSON refusals without
access to Docker.

A service restart
uses the saved Compose project name only when it was explicitly pinned,
or the current selection specifies a project name or branch.

For ordinary registered checkouts, `projects --json --observe` reads
project files and queries tmux once. It leaves runtime state unknown, even
when a service is configured. It checks for registry changes before writing
the listing and serializes one project at a time. Add `--runtime` to inspect
Compose containers. A Native project without a runtime reports
`observation-unavailable` and no observed services. An offline read
instead lists the configured services with `native-observer-required`.
On Apple Silicon, an explicit Native selection can also
read a saved Direct VM base instance. For automatic selection, add
`--project NAME` with `--runtime` to check the named project and see
`engine_reason`. An offline observation skips that check. The local
table from `hack projects --project NAME --no-daemon` uses the same
engine selection as the named JSON listing, including the check for
existing Compose data. The live observation reports the
state of each service and distinguishes an interrupted probe from a
stopped instance. A completed setup job counts as complete. For an authored project, an unqualified live observation checks the
registered root's own base instance. Saved worktree branches supply display
names only. For a selected linked instance, a live observation verifies the
checkout relationship and the saved VM identity.

For Compose projects, `projects --observe --json` keeps the last registered
branch and time in `worktrees`. The separate `branch_copies` list includes
current Git worktrees, including ones the registry has never seen. Each
copy uses its own Compose service definitions, project name and URL.
A replaced checkout can contribute a remembered name only. With
`--runtime`, Hack uses container working directories to match live copies.
A worktree with `worktree.auto_branch` disabled can have a running base.
It appears under that copy's `runtime` when the working directory matches
the checkout's project directory. It does not create a second project in
`--all`. Listings validate tool and prerequisite declarations without
running their commands. An unavailable preferred OAuth alias leaves the
copy URL empty. The configured development host still qualifies services.
An ordinary listing can refresh a verified worktree's branch and timestamp.
A change in Git ownership before publication cancels that update.

The service count uses Docker listing state.
Health, start times and exit codes require matching inspect evidence.
A completed setup job or an unused optional profile does not degrade a
running project. Branch names do not override registered checkout ownership.
`--timings` reports numeric phases and the response byte count on stderr.

A direct listing (for example, `projects --no-daemon`) can refresh the current
checkout, register projects reported by Docker and prune missing temporary
roots. Registration is separate from the display filter. The CLI prepares
the complete view before publishing one registry update. It checks the
original registry file, the checkout and the missing directories again under
the writer lock. Use `projects --json --observe` for read-only inspection. This stays offline
and can show a default Compose row with unknown state. Add `--runtime` to
check live instances. With automatic engine selection, the listing checks
each registered checkout for its own saved Direct VM instance. It respects
explicit engine settings and existing Compose ownership. A live Direct VM
observation supplies `state`, `status` and `runtime_status` in the full and
summary views, including when you omit `--project`.

`status` reports the route, serving state, DNS and any loopback alternative
for each project. Outside a checkout, automatic engine selection reports
its decision in `engine_reason`, including a missing Native bundle.
When you run it outside a checkout with Compose configured
globally, a registered checkout can still select Native. Without a Native
runtime, its status is unknown and it has no observed routes or services,
even if its Compose file declares a web address. For a Direct VM the
service state and routes come from one observation of the saved boot. If
the current labels, listener or target no longer match, the service can
still be running while its route is absent. Restore the original settings
or stop and start the project to apply the change.

Environment advice matches running services to the
launch record for that exact Compose project, including the branch. A
changed service fingerprint takes precedence over source timestamps.
The suggested apply command targets the owning path when viewing a
different checkout.

Add `--meta` to include Git and workspace details, build contexts, branch
usage and environment contract information. Environment values stay out
of this report. The listing describes configured lifecycle commands without
executing them. It reads older branch usage files without changing their
permissions. Writes still need a private file. Linked worktrees, retained Native runs and dynamic names can still use
the compatibility CLI.

With a compatible daemon, `projects --json` and `status --json` can reuse
the runtime snapshot. The client checks registered IDs, repository roots
and checkout presence, then refreshes autostart policy and the provider.
In a standard build, a named listing resolves the checkout and engine
first. Automatic selection still verifies the Docker inventory. A matching
Compose snapshot saves the second scan. A changed engine or project
directory invalidates the snapshot. A private filter with no registration
stays off the daemon socket. From a Compose checkout, `projects --branch`
selects that registration before observing its engine. Outside a checkout,
the branch can match several projects.
An older launch record can identify Compose data for `ps` when its
Docker project label matches the selected checkout and branch exactly.
A sibling label still needs a separate inventory check. Reading this
record leaves the original environment files and launch history alone.
If automatic selection cannot read a required encrypted layer, unlock it
or choose the engine explicitly. With Compose selected, a file change
can trigger advice even when the values could not be compared.

Compose status also checks route readiness and environment freshness. A
stale or incomplete snapshot triggers direct observation. `--observe`,
`--branch` and `projects --no-daemon` skip the daemon. Use
`projects --json --timings` to see which source answered.

To exercise a running TypeScript daemon on Linux, run
`bash tests/e2e/rust-cli-daemon.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI`
with matching CLI versions and the reference compiler next to the reference
executable. The local image needs a shell, coreutils and a compatible libc.
The daemon runs as the current non-root user in a networkless container.
The test uses Bun as an HTTP client and `rustc` to build a process for TERM and
KILL checks. It compares the stop reply with the reference, exercises an
untracked listener and checks for a changed executable or PID record.

On the primary Compose checkout, `hack up -d --always` opts the selected
instance into autostart. Add `--branch qa` to save that branch instead of
the base project. A matching `down` pauses it and a matching `up` resumes
it. Restart, stopping a single service and stopping another branch leave
the saved choice alone. The CLI saves intent before starting hooks or
containers. A subsequent failure can leave the new choice in place. Check
`hack autostart list` to see the current policy.

For a Compose-format checkout on Direct VM, these commands save the same
selection. A fresh start waits for Direct VM eligibility before saving.
If the project belongs to the pool, that engine owns the operation.
Native login startup stays disabled. The saved choice applies if the
checkout later uses a supported Compose login configuration. A project
name borrowed from another home cannot grant permission in this one.

If you convert an opted-in checkout to a native project file, unattended
startup requires manual intervention. A new `up --always` is unsupported.
An ordinary `up` or whole-project `down` still resumes or pauses the
matching selection. A concurrent change cancels the write. Once saved,
a failed command cannot retry through the companion.

Run `bash tests/e2e/rust-cli-native-intent.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI`
to compare manual and login decisions with the TypeScript CLI. The test
uses a disposable registry, both file names and a local Linux image with
no Docker socket. It checks the command result and saved selection.

`autostart list` reads the same saved policy without opening a project.
`add`, `remove`, `pause` and `resume` select the registration under its
machine lock. A global pause masks each opt-in until resumed. Re-adding or
pausing a project preserves its last boot attempt and result. The CLI checks
the lock, file identity and contents before replacing the registry. An idle
`autostart run` can retire an interrupted login record without replaying
a claimed start. On Linux it compares the kernel boot ID. On macOS it uses
the kernel boot time, including microseconds. Before contacting the engine,
the CLI checks the service search path, the running executable, Docker
context and plugin directories, and the registered checkout. A login cannot
run host hooks, build images, supply a host bind mount, run a provider
command or import a legacy dotenv file. The result explains which projects
need a manual start. Fixing these inputs allows a retry on the same boot.

An eligible pass waits up to ten minutes for Docker by default. Use
`--engine-wait-ms` to change this for a manual pass. If the wait expires,
no project has been claimed. After the engine responds, Hack claims each
project before checking its containers. It records an already running
project without starting it again. A second pass on the same boot cannot
repeat a claim, even if it finds an interrupted progress record. If the
outcome is unknown, use an explicit `hack up` to recover.

Unattended starts use the service search path and a fresh environment.
They ignore Compose dotenv discovery, check local images and storage
ownership, and prohibit builds and pulls. Hack checks storage again before
starting created containers. Pausing stops pending launches and leaves
running projects alone.

Run `bash tests/e2e/rust-cli-autostart.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI`
to compare the result and saved registry against a matching standalone
TypeScript build in a networkless Linux container. The test simulates the
engine and checks cancellation, concurrent passes and late changes. Legacy
permission repair still uses the compatibility CLI.

Use `service add redis --dry-run --json` to preview a catalog addition.
Pass its `data.revision` to `service add redis --expect-revision` to
save that exact edit. The revision covers the relative path, the previous
contents and the proposed contents. The CLI acquires the Compose file lock
and reads the file again before saving. A checkout reached through a
symbolic link uses the same lock as the real checkout. Discovery walks
the parents of the supplied path. A link that changes checkout while
waiting for the lock cancels the edit. The Compose file itself and the
project directory containing it must be regular entries. Neither command
starts containers or changes the project registry.

The editor uses [the shared catalog](../../src/lib/service-catalog.json).
It adds named volumes under `volumes` even if it must also create
`services`. Credentials start as null placeholders. When the final value
is an unterminated YAML block scalar, insertion before the block keeps
a new line break out of the value. Includes, merges and nonempty flow
mappings for the edited section require a manual edit.

For Compose projects, `project owner show` reports saved metadata.
`project target` fingerprints the Hack configuration before and after
resolving the checkout, instance, service and overlay. A named project
must still exist at its registered root. `project task list` and
`project task inspect` verify the catalog, service definition and tracked
input pins. They check the target again after reading the pins, so a
worktree that lost its implicit branch cannot return a reviewed recipe.
They never run a recipe or print a refused recipe's arguments.
Complex evaluator options, ambiguous YAML scalars and unsupported config
forms still use the compatibility reader.

In an authored native project, `exec` and one-off `run` use the shared
foreground client for plain and encrypted values. The current branch's
Ready run selects the overlay and profiles. A missing or foreign record
with local or inherited layers causes a refusal before a value read or
terminal attachment. The compiler selects just the service's bindings.
The CLI checks the files, key source, worktree roles and receipt again
before sending.
After confirmed `exec` it compares the selected source keys with the
startup digest, counting a remapped source once.

A foreground terminal `exec` gives the bundled runtime the original
streams. A private socket carries one length-prefixed frame and a bounded
report. The CLI starts the reader before sending values, reaps its child
and attempts to restore the terminal even on cancellation or a lost reply.
It never retries after dispatch. File material and
custom transports still require the compatibility handler.

On Apple Silicon macOS, `exec-sessions` reads the selected home's retained
interactive exec records through the linked runtime library. A standard
installation checks the invoking project's engine and existing data first.
Outside a checkout it uses the verified machine default, unless an engine
is set explicitly. A Compose selection cannot reconcile Native sessions.
The read takes
no mutation lock and does not create a missing store. `--reconcile` makes
one 15-second request to the bundled Rust runtime. A failed request is
never retried. The CLI verifies the returned session IDs, run IDs, service
names and exec flags before printing any rows.

For `host shell` and `env shell`, the Rust CLI selects the project and
resolves managed layers before opening a login shell at the project root.
It checks the files and the Git tracking status of the local layer again
before launch. The host view rewrites service addresses and applies host
overrides unless a service owns that name. Both views include local trust
settings. Legacy files and ambiguous
worktree selections still use the compatibility resolver. When a Compose
checkout has no selected YAML layer, shells and new workspaces also honor
legacy backend settings in the active global and project configuration.

For `host exec` and `env exec`, the CLI passes arguments literally unless
the caller chooses `--shell`. It keeps the process group leader until
cancellation finishes and collects the child's CPU and peak RSS when
reaping it. The first cancellation determines the exit code and the
receipt. A second signal asks the wrapper to stop the group immediately.
A slow process snapshot cannot extend the command deadline.

For a foreground job, a second copy of the Rust CLI creates the terminal
group. It receives no program arguments or project environment. The wrapper
checks the group, transfers the foreground and launches the program itself.
The leader relays keyboard events even when the wrapper is paused. Normal
completion needs the program's exit, the leader's acknowledgment, EOF and
a successful leader exit. A stopped child can still appear in macOS
`waitid` results, so the wrapper checks the event kind before reaping.
On cancellation the wrapper restores terminal settings. If the wrapper
disappears first, the leader attempts cleanup while it still owns the group.
Background terminal invocations use the compatibility handler.

A terminal without a controlling group can still supply input. The child
runs in a private process group so a shell cannot claim the console as a
session leader and revoke it on exit. The CLI saves the original modes
and restores them after completion or cancellation.

`host ps` reads private receipts from the host command runner.
It checks process start times in one
system snapshot and reports unverified group members separately. Only
confirmed loss of both processes can mark a running receipt interrupted.
For registered checkouts and linked worktrees, the CLI asks the installed
lifecycle supervisor to identify the sessions it owns. A PID alone cannot
answer that question. A partial reply, mismatched owner or changed journal
leaves ownership unknown. The request uses a private pipe and an empty
environment.

For a tmux journal, `host ps` checks the session ID, server PID, owner
token and live window names. It checks the session and journal again
before reporting process metrics. Foreign and missing sessions show no
PIDs or resource use. An older record without a token needs a matching
checkout path, creation time and window count to qualify as legacy
ownership. These observations never authorize a signal.

Run `bash tests/e2e/rust-cli-tmux.sh RUST_CLI REFERENCE_CLI` with
absolute executable paths to compare both readers on a private socket
as a window changes name, ownership changes and the session disappears.

When a Compose project appears in a live listing, `projects --observe
--runtime` and `resources list` use the same lifecycle observations.
Project summaries count host processes separately from containers.
A stopped service can leave a journal for review.

Run `hack session` to choose a workspace or start one from a registered
project. Attached workspaces appear first. Confirm detaching other clients
or choose an isolated copy. Cancellation leaves the workspace alone.

Use `hack session start demo --env qa --service db -d` to start a detached
Compose workspace with the QA values for the database. The workspace is
called `demo.env-qa.svc-db`. Some tmux releases replace periods with
underscores and others preserve them. Hack creates an underscore name on
both, saves the original spelling in a session option and checks it before
use. It targets existing sessions by their observed names. An unrelated
underscore name stays independent. On Linux or Apple Silicon macOS, run
`bash tests/e2e/rust-cli-tmux.sh /absolute/path/to/hack` to exercise this
with an isolated server.

A registered Compose checkout that still uses a plaintext `hack.env.json`
contract can migrate on first use. The CLI writes the new layers in that
checkout, keeps the original files and prints the names of moved variables.
Starting a workspace checks the migration before listing sessions. A scoped
`session exec` waits for an exact workspace match before writing. Changes
to the contract, dotenv files or registration during that wait stop delivery.
Review tracked edits separately with `hack env migrate`.

Session startup and scoped `session exec` check the winning entries in
the project environment, including other services and the host. An
external reference that still wins stops the command before any provider
or decryption key is read. The error names the variables and providers.
A reference replaced in the selected overlay no longer blocks the workspace.

The CLI checks the selected files and registry again after listing sessions.
It sends new-session arguments and command text over stdin, uses literal
tmux targets for automatic selection and never repeats a timed-out request.
Add `--up` to start the project from the registered checkout with the same
executable and overlay. As with the original CLI, you can still open a
workspace to investigate a reported startup error. Check `hack ps` for
runtime status. Cancellation ends the request.

`session exec` infers the overlay and service from the workspace name.
An explicit flag replaces only that part of the selection. A private Unix
socket delivers managed values once after tmux accepts the command and
the CLI rechecks the session, registry and selected inputs. The receiving
process removes the socket before running the command. An unused handoff
expires after ten minutes. Keep values out of command text, which goes to
the terminal and can appear in history. The CLI can consume private inputs
queued by older versions. New requests keep the values in memory.

Migration, external providers and unsupported configuration can still
use the compatibility CLI.

Use `--project NAME` from outside an authored checkout. The CLI resolves
legacy spellings such as `Dev_One` to `dev-one` and selects the registered
root. It checks the registration ID and both directories before acting.
A newer activity timestamp alone does not change the selection. A renamed
registration, replacement checkout or different ID invalidates it. The
startup worker verifies the same selection over its private channel.
Borrowed registrations across launcher homes still use the compatibility CLI.

An authored project supports whole-project restart only. The CLI rejects
`restart <service>` before runtime setup on either backend. On Linux the
Native engine reports an unsupported platform for startup. Native status,
logs, service execution and whole-project restart report that the request
requires macOS. An unsupported request cannot switch engines.

With the Compose engine, an authored project needs a saved launch for
`ps`, `logs`, `down` and `exec`. If that checkout and branch have no saved
instance, the CLI reports `not_started`. The suggested `up` command retains
the branch. For invalid files, the message includes up to ten diagnostics
from `config validate`. JSON also includes the complete list under
`error.detail.diagnostics`.

`down --remove-data --json` still requires `--yes`. An instance with no
saved start has nothing to remove. An initialized receipt with no current
generation, pending action, hook or retained storage also has nothing to
remove. Its response names the Compose project. A missing receipt has no
such name.

The CLI checks the checkout, Git marker, registration, receipt identity and
branch again after waiting for a registry write. A changed or malformed
receipt cannot establish that a project is empty. When a before-hook may
have run, `ps` reports the uncertainty and other saved commands refuse to
proceed. No hook is replayed. This empty-state check never opens Docker
or removes a volume. A different branch's saved start remains intact.

For an image or local build on project bridges, Rust can run `ps`,
`logs` and `exec`. It verifies the private manifest and Compose file, holds
a read lease, checks the selected daemon and compares two inventories.
Container labels, bridge membership and aliases must agree with that
generation. A pending operation or a stopped generation blocks `exec`.
A stopped instance without retained resources can select a new engine for
observation. Status and logs never mark an interrupted operation complete.

For a saved HTTP route the same readers check the route metadata, labels
and external ingress attachment against the saved document. Both inventories
must agree on the ingress network ID and each container's aliases. The
shared ingress stays outside the project's own bridge inventory. The compact
status view shows the first origin and the number of additional origins.
Use `ps --wide` to see all of them. Reading a route grants no permission
to change its claim or remove its network.

These Docker commands get the selected transport settings and saved
profiles. The Rust path omits unrelated shell variables. A changed daemon,
replaced document or failed child cannot trigger a second invocation.
With automatic engine selection, a saved generation with persistent volumes
keeps `ps`, `logs` and a data-preserving `down` on Compose. The CLI checks
the same receipt when choosing the engine and before the operation. It
does not start a VM or move the volume. This check cannot authorize a
new workload, an exec, a one-off run or removal of stored data.

For a current generation, `ps` and `logs` check named volume ownership,
including retained volumes whose mounts have since been removed. When
the receipt records a creation time, the full Docker timestamp must
match. A replaced or missing retained volume stops the read. After a stop,
a project with retained or declared volumes or ingress routes still
requires the original Docker daemon and endpoint. For enrolled
storage, a missing, changed or unfinished carrier journal makes `ps`
report pending work. Reading status does not run the storage helper,
change its journal or authorize a workload.

Unfinished enrollment, config and secret mounts, other external networks,
active writers and unverified worktrees can still select the
compatibility handler before the lease is acquired.

In an authored project the Compose backend runs `exec` readiness checks.
For an HTTP or TCP check, `config validate --json` lists the unsupported
fields under `compose_start.unsupported`. Startup, restart and one-off
commands return `E_NATIVE_PROJECT_UNSUPPORTED` before contacting Docker.
The JSON error includes the first matching entry under
`error.detail.native_compose_render_refusal`. Use its pointer to change
the check to a command that runs inside the container.

An authored Compose project can use images or local builds on the
default bridge and named project bridges. Start it with `up`, `up -d` or
`up --json`. Rust compiles the selected services and jobs, resolves the
managed environment and writes the Compose document in a private
generation. Treat that file as sensitive. It can contain resolved values.
An unchanged start without route claims reuses the generation when the
source revision, profiles and rendered document agree. `restart` forces recreation. A
healthy container from an earlier generation cannot establish readiness.

Docker may briefly remove a service from the default bridge while
retrying it after a failure. For a selected `on-failure` service on that
bridge alone, Hack waits within the startup deadline for the same container
ID to rejoin. Both network inspections must show membership before the
service can be ready. Hack never reruns the start to fill this gap.
If the deadline passes during restart backoff, startup fails. A final
network check can explain the failure but cannot make the start succeed.
Foreign members, a persistent endpoint placeholder or changed network
identity still stop the request.

For each finite hook phase, Hack saves a private intent before starting
the first command. Commands run in order, with the selected host
environment and their own overrides. They inherit stdin. With `--json`,
their output goes to stderr. During `host.up.before`, exit 80 asks
for human action. Only an explicit `HACK_HINT:` on stderr supplies the
hint. Any failure in this phase stops the sequence before engine startup.

A before hook can generate service inputs. Hack reads the project and managed
environment again after the hooks finish. Changing the project identity,
selected profiles or hooks stops startup. If the process group outlives
the hook or the CLI loses evidence of completion, the saved intent blocks
another start, even if the command is removed. Inspect the checkout and
saved state before intervening. This hook state has no automatic recovery.
After Docker reports readiness, `host.up.after` runs with an intent
bound to the pending operation and generation. Hack checks the selected
inputs, ownership and readiness again before publishing success. A failed
after hook can leave services running. Inspect `ps --json` and use
`down --recover` on the same checkout and branch to stop them.

Shutdown uses the revision, profiles and overlay selection saved at
startup. If the project did not declare shutdown hooks then, later edits
cannot introduce them into the stop. `host.down.before` runs before the
engine stop. `host.down.after` runs only after Hack has confirmed the
containers and networks are absent. A failed phase leaves the operation
pending. A repeat stop after success skips both phases. Explicit recovery
also skips both phases and reports `hostHooksSkipped` when applicable.
It can stop owned resources but cannot clear an uncertain hook intent.

One-off runs reject projects with lifecycle hooks. Services and jobs can
refer to HTTP or HTTPS endpoints on a shared project network. A service can
also refer to itself. Host hooks can use external HTTP or HTTPS bindings
but cannot use a guest service name. Both workloads and hooks use the
selected local override for an external binding. After a before hook
changes that binding, Hack resolves the new value for startup and later
hooks. TCP endpoints and host or route targets that need another owner
are unsupported here.

An entrypoint override must include a command. Compose would otherwise
drop the command supplied by the image. In JSON output, the render error
identifies the service or job and its project file pointer. Missing
environment references and invalid variable names stop the operation
before dispatch. A name error shows the escaped key and its location.
It never includes the value.

Authored projects use the native environment planning protocol on
either engine. An external provider reference in the selected workload or
host metadata cannot be represented in that protocol. `config plan`
reports `E_CONFIG_METADATA` and Compose startup reports `E_CONFIG_INVALID`.
A reference in an unused scope does not cause that error. A service
override can hide a global reference from planning while leaving the
global scope unresolved. In that case Compose reports
`E_ENV_SOURCE_UNAVAILABLE` without contacting the provider. Override the
value in the selected global layer to resolve it.

Before hooks can require managed values of their own. Once these hooks
have finished, Hack verifies Docker before opening managed values for
the proposed generation. A daemon failure, unreadable encrypted input,
or an edit during the check stops publication. The same Docker selection,
executable, socket and daemon identity must still match before dispatch.

Service source mounts resolve from this checkout. A source of `.` binds
the checkout root. Hack uses long-form Compose binds, keeps the selected
access mode and disables automatic creation of missing sources. Use
`read-only` for inputs that must stay unchanged.

Hack creates only the networks that the selected workloads use. Two
networks can share an alias. Hack checks each container's aliases and
network ID on each bridge, then checks membership from the bridge side.
Run `hack down` before removing an active network or changing its
`internal` setting. An undeclared attachment blocks shutdown until the
owner disconnects it.

For a local build, Hack checks the full image ID, owner and service
labels before reusing a cached tag. It runs `docker buildx build --load`
when the image is missing or `pull_policy` is `build`. A one-off prepares
the selected workload and its dependencies. The CLI verifies the image
again before Compose uses it. A missing or changed image after a build
leaves the operation pending. Compose never rebuilds it implicitly.
Use `HACK_COMPOSE_IMAGE_TIMEOUT_MS` to set the image preparation budget
for startup and restart. One-off builds have no separate image deadline.

Foreground `up` shows logs after startup. When the log stream ends on
its own, services stay up and Hack returns the log command's status.
Ctrl-C or SIGTERM while following logs asks Hack to stop the same
generation. A replaced receipt prevents that stop. If you interrupt an
ongoing stop, check `ps --json` before using `down --recover`.

Authored Compose uses the compiler's resolved project origin and OAuth
alias when routing selects them. A plain `open` preference can select the
origin without publishing any HTTP routes. If there is no routing
resolution, the instance name qualifies the development host and its
OAuth alias. A pinned origin keeps its own hostname.

For a routed start, Hack checks the Docker engine, shared network and
running Caddy instance before reserving the new generation's hostnames.
On restart it holds both the old and new names until the running services
match the new generation and Caddy serves each route at its expected
address. It also verifies that removed names have stopped routing. The
project never owns the shared ingress network. If the proxy identity
changes during a start or stop, restore the original ingress and inspect
`ps --json` before using `down --recover`. The recovery command checks
that the project's containers and routes are gone before releasing claims.

Use `run web --env qa --workdir /tmp -- sh` to start a one-off with
the selected environment. The CLI can prepare a new generation or use a
matching saved one. If the inputs changed, start the updated project first.
The command inherits stdin and the terminal. The CLI checks ownership and
the exit status before removing the exited container by ID, verifies its
absence and returns the command's status. Cancellation or uncertain cleanup
leaves the operation pending for recovery. If the selected workload uses
a custom network, use `up` or `restart`. Like the TypeScript CLI, `run`
refuses that workload before contacting Docker.

A one-off with configuration or secret file mounts is unsupported. The CLI
checks the authored permission and build policy, including inactive workloads,
before private acquisition. It checks managed metadata and refuses file-backed
runs before any host hook or Docker action. A routed one-off requires an
already running saved instance. For an engine-bound project on the
default bridge, Hack verifies the saved host claims, the running proxy and
its upstreams, and the readiness of the original containers. The one-off
uses a separate private Compose file. It keeps the networks, removes the
selected service's route labels and runs with `--no-deps`. Hack checks the
actual container for route labels before removing it by ID. A change to
the original containers, claims, proxy or private files prevents successful
completion. The [paired test](../../tests/native-compose-routed-run-command.test.ts)
uses a scripted Docker client with both CLIs. Build the compiler with
`bun run build:config-compiler` and set `HACK_E2E_CLI_BIN` to the standalone
Rust executable to run the comparison. A routed build prepares only the
selected image. Its dependencies must already be ready. If the projection
is damaged, `down --recover` uses the original generation and never replays
the run. Persistent storage and legacy generations without an engine
binding can still require the compatibility handler.

After one-off removal, Hack checks the inventory, rechecks ownership with
fresh inputs, and verifies ownership again before completing the receipt.
A failed check leaves the operation pending. Use `down --recover` to stop
the owned resources. The [selection fixture](../../tests/e2e/fixtures/rust-cli-native-selection.mjs)
checks these failures against both CLIs, including changes between the two
listings in each inventory.

`down` records the pending stop before calling Docker. It verifies that the saved
containers and networks are gone before marking the generation stopped.
Use `down --recover` after an interruption. For an engine-bound generation
with a complete storage ledger, a normal stop and recovery of that stop
retain the recorded volumes, creation times, witnesses and helper pins.
This also covers a retained volume whose mount was removed. Hack checks
each volume before and after stopping. A changed volume or receipt after
the command leaves the stop pending. An unresolved storage journal blocks
a normal stop.

When the saved engine and project match but the creation time is
missing, Hack verifies the volume twice and records its creation time
before marking the stop pending. A missing legacy volume blocks the
stop. A newer declaration can refer to storage that has never been
created. Stopping leaves that volume absent.

Enrollment and data removal with stored volumes still use the
compatibility handler. `down --remove-data --yes`
preserves a stopped generation when it never had storage. An empty
storage ledger can be retired after a verified stop.

The [Linux command comparison](../../tests/e2e/rust-cli-native-dispatch.sh)
checks both accepted filenames, exit status, terminal output, JSON and
Docker calls. Ordinary builds and explicit engine selections refuse without
contacting Docker. For two standard executables, set
`HACK_TEST_STANDARD_RELEASE=1`. With no engine override, both clients must
agree on the failed daemon identity probe. The [saved-start comparison](../../tests/e2e/rust-cli-native-empty.sh)
also checks another branch, diagnostics, volume confirmation and the saved
autostart selection. The [registration comparison](../../tests/e2e/rust-cli-native-registered.sh)
checks commands from another directory, aliases, conflicts and ambiguous
registrations. The [receipt comparison](../../tests/e2e/rust-cli-native-receipts.sh) checks
missing or changed records, hook failures and engine-bound empty instances.
The [generation comparison](../../tests/e2e/rust-cli-native-generation.sh)
uses a simulated Docker client and Unix socket to check ownership, late
changes, private leases, exit status, log records, stop recovery and cancellation.
It also tests recovery across CLIs and a receipt replacement during stop.
Rust stops probing as soon as it detects that replacement. TypeScript runs
its remaining read-only checks first. Both leave the same pending stop.
Set `HACK_TEST_STANDARD_RELEASE=1` with standard executables to compare
automatic engine selection for stored volumes. The test includes a
missing journal, changed volume identity and an interrupted stop. It
checks that the service reader cannot start a workload or delete data.

The [startup comparison](../../tests/e2e/rust-cli-native-start.sh) alternates
between both executables on the same receipts. Use a cached Linux image
with `/bin/ps` and `timeout`, such as Ubuntu 24.04. The ownership check
reads process identity with `ps`. The test checks overlay selection,
prerequisites, repeat startup, restart, one-off cleanup, cancellation
and recovery with a simulated Docker client. A stalled readiness read discards
the entire observation. Both CLIs start a fresh scan within the original
deadline. Only two consecutive container inspection stalls allow a third
scan. The comparison checks that cancellation, a changed owner and a failed
read cannot repeat the start. An exhausted read leaves the start pending
for `down --recover`. On SIGTERM during the read, Rust exits 143. The
reference reports an uncertain start and exits 1. Both leave the operation
pending and refuse another start until recovery.

A restart that sees only the previous generation stays pending. A deadline
between polls reports `E_STARTUP_INCOMPLETE`. A deadline during inspection
reports `E_RECOVERY_REQUIRED` with a readiness probe timeout. Both paths
retain the previous generation and require recovery before another start.

The test also uses a pseudo-terminal to check Ctrl-C and verifies startup
and environment errors on an invalid project. Build cases check cache reuse,
forced rebuild, a changed or foreign tag and interrupted execution.
The same test compares mount access, aliases, literal dollar signs,
rendered endpoint URLs, hook order and changes to project inputs.
Use the same three arguments for these tests, with the
reference compiler next to the TypeScript CLI.

On a Linux test machine, the [live Compose comparison](../../tests/e2e/rust-cli-native-compose-live.sh)
runs both handoffs against the local Docker daemon. Use a cached Linux image
with `/bin/sh`, `sleep` and `/usr/bin/tty`, and install Docker Compose,
`jq`, GNU coreutils and the util-linux `script` utility in the system path.
The test ignores the current Docker context and uses fresh homes under
`/tmp`. The test installs the same configuration compiler beside both
executables for authored environment edits. The Rust installation has no
`hack-cli-compat`.

```sh
bash tests/e2e/rust-cli-native-compose-live.sh dist/hack ubuntu:24.04 dist/hack-cli-compat
```

One CLI starts the project, the other runs commands and restarts it after
an overlay change, then the original CLI shuts it down. The test checks
the service container's identity, environment and terminal, counts Docker
create events for the selected project and verifies that no containers
or networks remain. Run it on a quiet daemon that retains the full event
window. A failure keeps the isolated fixture for inspection.

Append `--linked` to run both handoffs in a linked Git worktree. This
requires Git on the test machine. The primary checkout supplies the local
QA value for startup, exec and one-off runs. The linked checkout sets an
override and restarts the service. The test verifies the new value and
checks that the primary local file is unchanged.

Append `--pending-stop` to compare status during shutdown. A service waits
six seconds after SIGTERM. Both clients must report the same running service
and pending stop while the writer holds its lock. The test swaps writers
and verifies the settled status after each stop.

Append `--storage` to run the persistent volume scenario separately.
Use an image whose default user can write to a fresh volume and cache
the [pinned storage helper](../../src/lib/native-compose-storage-witness-docker-artifact.ts)
first. The TypeScript CLI starts a project and writes a marker. The
standalone Rust executable checks status and logs, stops the services
and verifies the stopped state. TypeScript then reopens the volume and
reads the marker. The test compares volume creation times and removes
the disposable project's data through the TypeScript CLI.
Use `--storage-default` instead of `--storage` with standard builds to
repeat the test without an engine override on the Rust commands. In both
storage scenarios only the reference CLI has access to the compiler.

Two differences are intentional. A conflicting `--path` and `--project` on
Native `down` can pause the TypeScript registration before returning a usage
error. Rust returns the error and leaves the registry untouched. Text errors
for duplicate registrations show the diagnostic without the Bun stack trace.

For authored native projects on Apple Silicon, `up -d` and `up --json` can
answer an already-running request from a fresh, authenticated observation.
The service goals and the saved run must still match. An explicit env or
profile selection must match that run's saved selection. A successful
repeat still warns about settings the engine ignores or overrides. Text
and JSON can explain setup problems without creating the runtime home.
For an empty store the launcher can refuse a project deadline above 300
seconds before it starts an owner. An invocation timeout takes precedence.
`--timings` prints a host timeline to stderr in text mode. A new
`--timings-file` receives the same records as a successful JSON answer.
The CLI decides whether it can answer before creating the file. When a
prompt is possible, the setup owner asks for consent.

For an eligible whole project, `up` stays attached. With `-d` or `--json`
it returns after confirming readiness. Text restart preserves the previous
owner's mode and defaults to foreground when nothing is running.
`restart --json` starts detached. Closing the foreground terminal or
interrupting it requests a stop through the existing owner connection.
The owner rechecks the run before signaling its child. Losing a detached
launcher after handoff leaves the project running.

The launcher and worker independently select the project,
branch, Native installation, machine policy and compiler review. A restart
checks the replacement before requesting a stop. It requires both the
original owner's acknowledgment and the disappearance of that run before
it can start another.

The worker holds the project admission lease while it brings up the VM and
resolves image tags. First boot uses the Development profile. A source mount
needs the checkout's own sharing grant. Configured host restrictions and
prepared-base settings apply to creation. A stopped pool keeps its existing
settings. Image downloads and boot have separate timeouts. Authored tags
and repository digests resolve to arm64 content IDs before startup.
`--offline` and `--refresh-images` select the runtime's tag policy.
After these operations the worker recompiles and verifies the public
selection. The launcher retains the reader key and checks its source
again. It sends the selected service values once over a separate private
stream to the runtime. The worker saves public selection metadata.
An authenticated observation must match
the complete Ready receipt and all service goals. The parent checks the
saved owner and confirms the handoff. A lost reply never starts another
worker. Inspect `hack ps` before retrying an unconfirmed request.

After Ready the worker records private run attribution for inventory and
pool recovery. A stop request must still match the saved ownership records.
If a check fails the worker refuses that request and keeps supervising the
child. It consumes both replies if cancellation races Ready. Retirement
requires a complete terminal receipt and the matching Removed journal.
An abnormal exit leaves the admission identity with the run records so
dead-owner recovery can verify them.

A selected storage mount requires the packaged arm64 Linux witness and
its manifest under the private runtime directory. The launcher and owner
must agree on the files and digest. A changed file invalidates startup.
The runtime verifies the helper before enrolling or using a volume.

On Apple Silicon, a routed start also pins the CLI, runtime and Caddy
executables. The launcher and worker must agree on the hostnames, port
and preferred address. A change to the selected binary before delivery
cancels the attempt. After the graph is ready the worker records a
per-attempt lease identity before asking the shared HTTPS owner for the
route. The owner checks the graph against the live pool generation.

The worker checks the owner challenge, the selected Caddy listener and
each hostname. Each TLS probe trusts only that installation's local CA
and needs a fresh upstream response. A proxy error or a missing alias
keeps the project from reporting Ready. Detached output includes the
selected origin and DNS status. A DNS warning can reflect local resolver
settings even when the upstream proof passed.

Loss of the lease connection asks the current worker to stop its own
graph. A disconnected client cannot release the route by closing its
socket. Release requires confirmed graph removal and a matching receipt
from the owner. An unconfirmed release preserves the project's lease
record for recovery. Never delete it to force another start.

To check the Caddy adapter in isolation, set `HACK_TEST_CADDY` to a
verified Caddy 2.11.9 binary and run
`cargo test --locked --manifest-path packages/hack-cli/Cargo.toml --bin hack isolated_tls -- --ignored`
from the repository root. It uses ephemeral loopback ports and temporary
trust data. The hostname authority and app are fixtures. An installed
Native test must separately prove the VM, listener ownership and recovery.

Host hooks,
private providers, file material, autostart changes and unsupported
worktree layouts still need the compatibility handler. See the
[owner model](../../tests/models/tla/cli-authored-owner/COVERAGE.md)
for the assumptions and limits of the checks.

For the selected native project and branch, `ps` reports `pending` when
there is a verified startup intent without a Ready receipt. It lists no
services. Both `exec` and `run` refuse the command and finite service logs
are unavailable. These answers need no provider request. A lock alone
cannot establish that a project never started. Starts and stops still
leave a pending attempt to the lifecycle handler.

In an authored native project, `ps` can inspect a live owner without
hooks or host processes. Each observed service belongs to the selected
run. If the same graph process has a new parent, `ps` also reports the
lost frontend. That observation never authorizes cleanup.

For a routed service, `ps` selects the HTTPS port from the environment,
the machine settings for this checkout or the installed Caddy, in that
order. Only the authenticated run supplies hostnames. With OAuth enabled,
the compiler can select a preferred host from that list. If the selection
changes during the read, the service keeps its status and loses the
address. This check runs no browser, Caddy process or network probe.

A repeated `down` can report an empty store when the run directory is
absent or contains only its marker and failed launch diagnostics. With
an existing native home, a successful repeat start or empty stop can
retire earlier stderr files from both private run stores. The CLI checks
their identities without reading stderr and never removes a directory
recursively. A live owner without hooks or host processes
can receive one stop request after verification of the selected run,
startup record, source and owner. The CLI never cleans up a generation
itself or retries after dispatch. Both `down` and `down --recover` enforce
the five-minute limit on the authored lifecycle before inspecting state.

For these status and stop operations, `--timings` prints a timeline on
stderr, even with `--json`. The result on stdout keeps its original shape.
`--timings-file` saves a new private JSONL trace. A command that can still
transfer to another handler leaves that filename available. For an
in-process provider read the trace includes a CLI `runtime.request` under
`command.total`. A stopped runtime can produce a failed read and a successful
status report. An empty selection needs only the total.

Run `hack usage --by-service --json` for one row per Compose project
and service. Replicas contribute to the same row. Branch instances have
separate rows. This view accepts either a project path or a registered name.
`hack usage --project NAME --details --no-host --json` includes per-container
readings, the sampling time, mount locations and Docker counter precision.
The CLI reports a container's start time only when it still matches after
the sample. A missing reading stays null. One-off containers and lifecycle
helpers do not count toward the total.

The host view groups tracked commands by their deepest verified owner. A
filtered child still owns its processes. This prevents the parent project
from counting them. The report omits command arguments. Use
`hack usage --watch --interval 500` to refresh twice per second plus
sampling time. Ctrl+C ends the watch. The global settings
`controlPlane.usage.watchIntervalMs` and `controlPlane.usage.historySize`
default to 2000 milliseconds and 24 samples.

Run `hack the planet --variant cycle` in a terminal to play both bundled
clips once. Add `--loop` for continuous playback. The other choices are
`cut`, `mash` and `random`. With no variant option the command picks a clip
at random. Ctrl+C restores the terminal. Cargo embeds the compressed
[repository frames](../../src/ui/planet-animations.data.ts). Playback
uses Ratatui and Crossterm and needs no installed viewer. A small terminal
gets a cropped, centered view. Wider terminals show the animated panels.

The `daemon status` reader treats PID liveness, API reachability, version
agreement and service ownership as separate facts. A matching API can
answer before a PID file appears. An existing process without a usable
reply is still starting. Linux zombies count as exited. The status query
does not start a manager or rewrite its files. On Linux the generated
[`hackd.service.in`](hackd.service.in) supplies the reference for checking
unit drift. On macOS the reader checks the selected launch agent with
`/bin/launchctl`. The service label always refers to the current user.
An isolated home normally skips the host manager.
On Linux it refuses to run a `systemctl` or `loginctl` that another account
could replace and reports the reason.

Start a direct daemon with `hack daemon start --json`. Use
`hack daemon start --foreground` to keep it attached. A detached start
runs the same executable in a new session and waits for the child PID,
socket owner and API version to agree. Repeating a start keeps the
compatible process. `hack daemon restart --json` stops the verified
instance before starting its replacement. Manual starts skip login
autostart.

On Linux, `hack daemon install` installs and enables the user unit.
For installation, removal, start, restart and stop, Hack checks the path
to `systemctl` before each call. It refuses to run a program another
account could replace, even if an earlier status check succeeded.
Hack verifies where systemd loads the unit from, the executable, the
service home, and the live PID and socket. A direct daemon can hand over
to the user manager once the unit is enabled. If the manager is unreachable,
installation fails even when a detached daemon starts successfully.
`hack daemon uninstall` normally disables, stops and removes the managed
unit. If the user manager is unavailable, the compatibility executable
can remove the unit file and warn that a running service was not stopped.
On macOS the CLI compares the launch agent under `~/Library/LaunchAgents`
with the generated plist and reads the loaded job from `/bin/launchctl`.
The GUI domain, executable, arguments, PATH, process ID and daemon socket
must agree before stopping a running job. A restart requests SIGTERM,
waits for the previous listener to leave and starts the job once.
Customized jobs, pending repairs and unverifiable ownership can still use
the compatibility CLI before a change starts.

The launchd tests simulate the service manager. They exercise the real
Unix socket, peer identity checks and on-disk settings in a temporary
home. They do not install a login item or prove login behavior on a Mac.

Run `bash tests/e2e/rust-cli-daemon-manager.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI`
to compare unavailable managers and verify a failed reload with a simulated
systemctl in a networkless container.

Only a foreground daemon started with the login service's environment
can replay projects automatically. It checks the account home and global
settings, runs a single pass outside the request loop, and waits for a new
healthy inventory before resuming a timed-out engine wait. Stopping the
daemon cancels that work. On Linux each project start gets a separate
systemd user scope.

Run `bash tests/e2e/rust-cli-daemon-login.sh RUST_CLI LOCAL_IMAGE` on Linux
to check login, timeout recovery, cancellation and same-boot behavior. This
uses a private daemon and simulated Docker and systemd commands.

A candidate starts its detached daemon through the adjacent `hack-v5`
launcher. It checks the kernel's socket peer PID before using a version
reply. If the process has no PID file, the API does not respond or the
version differs, the candidate leaves the running daemon alone. Stop it
with the installation that started it. When the candidate reaches an
incompatible daemon, `daemon status --json` leaves `next_step` null and
explains the handoff in `start_refusal`. Stop the daemon before switching
preview versions and start it again with the new launcher. Candidates cannot install or
uninstall the login service. An isolated Hack home or a disabled service
manager also prevents changes to the user's login service.

The local Unix socket accepts the current user's requests for status,
metrics, projects and Compose service listings. Project views share the
direct inventory code. Container events trigger a refresh after a short
delay to group related changes. An independent 30-second refresh also
runs when Docker events are disabled. The daemon refreshes the entire
inventory and reports the inspection counts. It rereads the registry
for each request. A project wait token ignores elapsed container age
and observation clocks. Up to 16 requests can wait for changes for
1 to 55 seconds. Status stays available during the wait.

Use `hack daemon stop` to stop a direct foreground or detached instance.
The CLI checks the executable, process birth time, user, exact arguments
and a listening socket for this Hack home. Linux holds a PID descriptor
until termination. Before escalating from TERM to KILL, the CLI verifies
ownership again. A PID that now belongs to an unrelated executable stays
alive. A daemon belonging to another Hack home keeps its state.

`hack daemon clear` refuses a live tracked PID. It checks untracked
listeners for the same home, then checks the original file identities
and socket availability before removing stale state. It preserves logs,
unexpected files, changed entries and symlinks. The compatibility CLI
still handles service-managed stops.

For a long Hack home the client derives a short address from the canonical
daemon directory. It honors a recorded API socket only under matching,
private user and home directories. The read uses a same-user Unix peer,
a bounded HTTP response and a deadline. The client never sends metrics
requests to a daemon that reports a different version. There is no retry
or compatibility handoff after a probe. With a valid global
`controlPlane.daemon.autoStart: false`, interactive metrics use the same
read-only path. Project settings cannot disable daemon startup. In a fresh
isolated home with no service manager, interactive metrics, `projects --json`
and Compose `status --json` can start and reuse a direct daemon. Listings
that bypass the cache, including branch, observation and private path
queries, skip startup. The launcher verifies the child and each request
checks its process ID. For an existing socket, both metrics and project
listings use the peer's process ID from the version check. If a different
process takes over the socket, the client sends it no request. Metrics
report an unavailable daemon and listings use direct observation. If
local inputs cannot be verified after a daemon request, the listing
reports an error without replaying the command.

The daemon reuses the Docker scan and checks current checkout ownership
and saved worktree mappings for each response. The shared inventory worker
reports Native status as unknown so a slow guest cannot hold up the list.
Desktop checks Native services separately with `ps`. The CLI reads Native
state directly when a listing needs live status. If the registry or engine
setting changes during a read, or the daemon cannot establish ownership,
it declines the snapshot.

When a registered Compose project is itself a verified linked Git worktree
with no other registered checkouts, a full inventory can include
`compose_auto_branch`. This is the branch slug the checkout selects by
default. Its entry in `branch_copies` identifies the branch's Compose
project. The unsuffixed `compose_project` still names the main instance.
Use the explicit branch to read its logs. If a detached HEAD or ambiguous
branch prevents automatic selection, `compose_project_unresolved` marks
the target unavailable. The other projects remain visible. Hack leaves the
registration, other checkouts and the default engine alone.

Candidate runs never start a stable daemon.
Service-managed startup, stale records and unsupported socket layouts
transfer before the first API request.

`log-pipe` checks `--format` before `--stream` and reports an invalid
value before reading stdin. The Rust diagnostic escapes terminal controls
in that value. Both the usage check and the stream formatter work without
the compatibility executable.

The log readers check the candidate home selection before reading input.
For a direct bundle, an absolute `HACK_NATIVE_HOME` takes precedence over
`HACK_HOME` when selecting the runtime. The CLI log files still require
an absolute CLI home. Rust reports the invalid setting without repeating
the path or printing a stack. A channel installation uses its saved homes.

The `daemon logs` reader uses the active CLI home even when the daemon is
stopped. It reads UTF-8 and older UTF-16LE logs with a byte order mark.
For logs larger than 5 MiB, Rust uses the final 5 MiB only if they contain
enough complete nonblank entries. A longer request, all lines from an
oversized log, or a change during the read can transfer to the compatibility
reader before any output. A bare `--tail` uses the default of 200 entries.
An invalid separate count is an unexpected argument, while an inline
value such as `--tail=bad` keeps the historical default.

The `activity` reader pins both log generations before reading. It skips
incomplete records and displays only known fields. Historical date formats
and unusual numeric representations use the compatibility reader. A direct
`down` records one best-effort entry using the same lock and rotation rules.
Lifecycle selection also sweeps expired background jobs. When a registration
needs a pause, the full lifecycle handler owns the command and its log entry.

For `open`, the compiler selects an authored Native route from the current
project, explicit branch and HTTPS configuration. It validates an explicit
branch even when no route is declared, as it does for a fresh start. Compose
uses the selected host preference, branch and container inventory. A failed
engine read leaves serving state unknown. A confirmed stop suppresses the
browser. JSON always prints the route without launching a browser. When
DNS needs attention, the command can suggest a direct URL if the serving
container publishes the matching port. For `open logs`, read the installed
Grafana route and include global containers when checking port 3000.
Disabling logging takes precedence over a retained Compose file. Project
status and ordinary service discovery still exclude global containers.

An explicit HTTP or HTTPS address outside the project has no project
serving state. A missing DNS record can produce a warning, with Linux
connection advice based on the installed proxy port mappings. Unknown
bindings keep the address unspecified. For default HTTP and HTTPS ports,
a name that resolves only to loopback triggers a check of the running proxy.
Hack selects Caddy by its global Docker labels, verifies the public CA from
that container and checks only matching published addresses. A successful
TCP connection on port 80 or a TLS handshake against that CA on port 443
is enough. If every matching endpoint fails, Hack reports
`E_GLOBAL_INFRA_DOWN` and leaves the browser closed. Missing evidence about
the proxy or its ports cannot prove an outage.

For an authored project on Compose, `open` looks up the exact checkout and
branch. A missing start includes the launch command. Unfinished effects
block selection. A saved generation without an HTTP route gives the same
diagnostic before and after shutdown. The reader holds a generation lease
and neither loads managed values nor substitutes a new route from the
working copy. When a saved route exists, the reader checks the document
and manifest against the receipt, then checks the ingress binding, route
claims, Caddy labels, workload identities and service networks against one
another. Old receipts can supply an address without authorizing Docker
operations. The reader releases its lease before launching a browser.

An explicit `--prefer auto` selects the available OAuth alias even if the
saved preference is `dev`. A declared `www` route wins over the default
shorthand. The selected URL must belong to a saved route. JSON returns
only the URL. Neither mode contacts DNS or Docker to claim that the
address is reachable. An unsafe private directory reports its mode and
the command to correct it without changing permissions. An adoption that retains only
the original containers cannot supply a URL. Hack checks the original
resource identities, returns a saved-routing error and leaves the containers
alone. Changing the converted project file gives the rollback instructions.
Adoptions with retained routing can still use the compatibility handler.

Compare JSON, human output, exit status and browser invocations on Linux.
The test uses scripted Docker, DNS and browser commands in an offline container.

```sh
bash tests/e2e/rust-cli-open.sh dist/hack ubuntu:24.04 dist/hack-cli-compat
```

For `dev`, the nearest declaration inside the verified Git root wins.
Without a verified root the search stays in the selected directory. The
runner inherits the terminal and starts in the directory that contains
`.hack`. Its command array goes straight to the executable. The CLI checks
ownership, write permissions and, on macOS, access control lists before
launch. It waits for the foreground child to exit after forwarding a signal.
During login the runner inherits Git settings that disable global configuration,
hooks and filesystem monitors. The CLI strips login metadata and Hack key
material in every mode. Declaration errors appear before launch. A runner
that already started is never replayed for diagnostics.

For Compose projects, `pull` uses the current overlay and explicit profiles
without changing the recorded launch or registering a project. In JSON mode
Docker progress goes to stderr. `branch add` and `branch remove` update the
project registry separately from machine-local usage. `branch list`
combines those records. `branch open` resolves the branch host before
calling the platform opener.

For a Compose checkout, `ps` resolves the branch from the enclosing Git
worktree, including projects below a monorepo root, and reads the service
list once. An incomplete capture never passes as a valid listing. Text
and JSON use the same list, including services waiting for one-shot jobs.
JSON can add `emulated: true` when the image and the Docker engine report
different architectures. That optional inspection shares one three-second
budget.

For the exact Compose project in the listing, `ps` checks the saved
environment against the running services. It keeps only the comparison
results and source labels. A changed launch or checkout during the read
suppresses the optional advice. It never causes a second Docker listing.
Encrypted or external bindings, ambiguous key selection, remote choices
and multi-file dependency resolution still use the compatibility CLI.

For Compose `logs`, the CLI reads by project label with the selected
Docker transport settings. It takes the executable and home directory
from the launcher. Application values stay out of the Docker reader.
Snapshots and live streams support plain, pretty and JSON output.
A Docker read finishes after the client exits and both pipes close.

The CLI reads the private lifecycle log directly. It counts the last
`--tail` lines before filtering by service and time. A persistent process
can be followed before the file exists. An ordinary lifecycle-only
request needs no Docker client.
The reader checks the selected directory and opens new log generations
without carrying over a partial line. A mixed follow stops when Docker
finishes. Cancellation, reader loss and incomplete drains never replay
the request.

This path handles `--compose` and ordinary requests with logging off,
including duration and RFC3339 ranges. Live Loki, separate Docker config
projections, ambiguous launch records and unresolved project names still
use the compatibility CLI.

On a local Compose checkout, `down --service NAME` locks the checkout and
the effective Compose project. With a fixed project name, an explicit
`--env` can select the environment for the stop. Hack still checks the
saved Docker engine and leaves the saved environment unchanged for the
other services. Starting or restarting selected services with a different
overlay also keeps the saved selection. Hack drops the affected services'
environment fingerprints so `exec` cannot compare values from different
overlays. The stop uses container IDs, so it does
not wait for a writer of the generated environment file. Cancelling a
startup during that wait ends the command. Hack verifies ownership of
every matching replica and passes only active container IDs to Docker. After a partial
failure the JSON error includes only the IDs Docker confirmed. If the
daemon changes before dispatch the command retracts its own staged
revision. After dispatch it preserves the revision even on cancellation.
Rust waits up to three minutes for each start/stop lock. A timeout ends
the command without retrying admission through the compatibility CLI.

Compose `up`, `restart` and `run` check every service's external references.
They inspect the project and ask Docker to list the Compose model's
variables before contacting a provider. Hack refuses names used for
interpolation, transport or a shared helper, and uncertain include graphs.
A changed selection during approval or a new use in the model after a hook
stops delivery. Hack accepts its own conditional edit to Caddy labels
when it adds the project's OAuth aliases.

Only the generated service variables receive the answers. Lifecycle hooks
get empty strings for omitted references. Startup fingerprints use the
reference location in a tagged record. Inspection, `exec` and shutdown
need no provider call. A changed reference produces a stale warning.
Restart the service after rotating the value at an unchanged location.

Foreground Compose `run` handles literal names. It adds generated paths
to the repository's local Git exclude file. Linked worktrees share that
file. Hack keeps its group and permissions, including mode `0640`, and
respects the process umask when creating it. It leaves read-only files
alone. With an empty Git template, Hack creates the missing `info`
directory in the verified common Git directory when it writes the
exclusion. If another process creates the directory first, Hack leaves
that directory alone. A new symlink stops the command. Legacy dotenv
edits still require Git to confirm that it ignores the file.
On an explicit branch or in a linked worktree, it records local usage and
prepares the branch's route labels before its runtime metadata. It keeps
sites within the project's route namespaces and preserves environment
keys declared by each service. A site label with only unrelated hosts
goes to the compatibility CLI for the configuration error.

For an installed stack, `run` reuses a complete address record for the
launcher's Docker engine and the current settled generation. Otherwise
it inspects both containers once. Explicit addresses take precedence.
A missing stack or two explicit addresses need no lookup. A failed run
that used a record can refresh it and update the override for the next
command. The command is never replayed. A transport error alone cannot
invalidate the record.

Only services on `hack-dev` get the DNS server. The override shares the
copy's host mappings across services and mounts readable trust exports
read-only. A local CA alone leaves the container's public roots in place.
The internal file lives in Hack's home and precedes runtime metadata in
the Compose file list. A change to the engine, stack generation, record,
override, effective host mappings or trust export observed during a probe
stops dispatch.

For a legacy Compose checkout, `internal extra-hosts list --origins`
shows the effective managed aliases and their files. `set` edits only
the current checkout. With an inherited primary directory, `unset` saves
a local null so later primary edits cannot restore the alias. Both commands
recheck the checkout and previous contents before replacing a private map.
Compose `run` also applies `internal.extra_hosts` from the project
between the primary and local layers. Explicit aliases take precedence
over generated routes, even on services that do not use internal DNS.

With managed YAML layers, `run` publishes a private file of
interpolation names for every service with managed values. The file is
stable across value changes. Only the Compose process environment receives
the values. The writer releases its claim before checking dependencies.

Before launching Compose, `up`, `restart`, `exec` and `run` check the byte
size of the inherited environment and the selected values together. On
Linux a single `NAME=value` string, including its terminating NUL, must
fit in 128 KiB. Hack reserves 64 KiB for arguments under the system limit.
If either limit is exceeded, `E_ENV_TOO_LARGE` reports sizes without
names or values. Hack leaves the override untouched. Reduce the values,
share common values in the global layer, or pass a file path instead.
For a legacy declaration, the read-only Compose check can inspect up to
8 MiB each in the base dotenv and selected overlay. An interactive migration
still uses the compatibility handler if a dotenv is larger than 1 MiB. A
size refusal happens before the prompt, without attempting a migration.

An earlier Hack version could leave literal values in the generated
`.internal/compose.env.override.yml`. On supported legacy projects,
Hack replaces a recognized service environment map with references, or
removes the old map under the writer lock if no values remain or the project
is stopping. It rechecks the file identity and contents before removal.
A restart also restores mode 0600 on matching generated overrides. An
unrecognized override, an adoption record or a different writer's claim
still requires the compatibility handler.

An explicit change of overlay leaves dependency reconciliation to Compose.
Otherwise only a successful status row for the running target allows
`--no-deps`. An observed change to the selection, layers or generated
files during this check stops dispatch. A foreground one-off inherits the caller's
streams and returns its own exit code. External values, busy locks, unfamiliar override files,
unusual address formats, trust repairs and ambiguous YAML
still use the compatibility CLI.

Before Compose builds for `up`, `restart` or `run`, Hack checks whether the
resolved build context could include machine-local files. If so, it suggests
paths to add to the effective Docker ignore file. A Dockerfile-specific
ignore file takes precedence over the context's `.dockerignore`. A matching
`!` rule can reopen an excluded directory. The warning goes to stderr
once, with code `compose_build_private_files` in JSON mode. Hack leaves both
files unchanged. This check is advisory. A failed or timed-out config
inspection can leave a build without a warning.

For a local Linux Docker driver, set `HACK_TEST_COMPOSE_BUILD=1` when running
[the Compose workflow](../../tests/e2e/rust-cli-compose.sh) to include a
local image build, service restart, and one-off read of the built file.

Foreground Compose `exec` reuses the selected instance's files from
`up` and passes the original standard streams to Docker. It
reconstructs managed environment references in memory, blanks obsolete
references and checks the selected service's saved fingerprint. A known
change produces a warning on stderr. Only exit 1 prompts a service status
check. A signal, failed launch or later change to the project never causes
a second execution. Dynamic names and projects that need
regenerated files still use the compatibility CLI.

For eligible Compose projects, `exec --detach` and `run --detach` accept a
request under the same store lock as the TypeScript launcher. An identical
request key returns its previous command ID. A changed request with that
key fails. If concurrent one-off runs change generated Compose files while
the project inputs still match, a caller waits up to ten seconds for the
matching receipt. It never launches a second command while waiting.
The Rust writer publishes each new journal record with an
exclusive rename. A reader can see the complete record as soon as it has
a name, and still rejects files with another hard link. A detached worker
reads the environment over a private socket.
It waits for the launcher to recheck the checkout, configuration, generated
files and capture policy. Once accepted, a command stays with its journal
even when the supervisor fails to start. The worker runs Docker with stdin
closed and records stdout and stderr separately.

Full capture masks known environment values of at least six bytes across
read boundaries. Arguments and unknown or transformed values can still
expose sensitive data. Keep secrets out of arguments. Use
`--capture metadata` when the program might print sensitive output.
The supervisor continues draining after the 8 MiB capture budget runs out.
It checks the command marker inside the container for `exec`. For `run` it
checks one-off and service labels and removes only the inspected container
ID.

A legacy Compose file can also select a Direct VM. When the project has
a Direct run, `exec --detach` and `run --detach` use the same journal and
a foreground Rust child. The child checks the original Direct run before
it resolves managed inputs. Only the child can confirm a guest exit, over
the same private socket that delivered its run identifier. A replacement
run, lost reply, timeout or cancellation cannot trigger a second launch.
Native command capture offers no live output, stall detection or masking.
Use `--capture metadata` for sensitive commands. Authored and adopted
projects still require foreground execution.

If you press Ctrl-C while the launcher is selecting a Git checkout for
`exec --detach` or `run --detach`, it exits with status 130 before starting
the command. Hack does not retry the lookup or transfer the request.

If the supervisor has already started a new command when the launcher
handles the interrupt, Hack requests cancellation. If Hack cannot record
the request, it may report an I/O error. Even status 130 does not confirm
that the command stopped. A full disk can prevent the request from reaching
the supervisor. Interrupting a request that reused an existing command
leaves that command running. Once you have the command ID, use
`hack commands show <id>` to check its state and `hack commands cancel <id>`
to stop it.

Ctrl-C during checkout selection also exits with status 130 without a
retry or transfer for `commands show`,
`commands read`, `commands cancel`, `autostart add`, `env fix-perms`,
`config show --json`, file browsing, volume data operations, `open` and
Native project diagnostics handled by Rust.

`commands show`, `commands read` and `commands cancel` recognize active and finished
version 1 journals in the selected legacy checkout and branch. An authored
project file or conflicting project formats stop the command before it
reads a journal or prunes expired output. Reads stop at
the last committed newline. A cursor from a previous generation yields a
gap and the earliest available cursor. Reads use the recorded output ranges,
withhold unverified redactions and keep stdout separate from stderr.
Expiration removes the payload and scrubs arguments but retains the
request key for seven days. Repeating a cancellation on a finished
command sends no signal.

If the owner disappears, a single writer checks the last record, repairs
a partial write and accounts for any unannounced output. A lost supervisor
cannot establish a successful exit. An unresolved spawn stays open until
there is evidence the child exited. Cancellation records the request first,
checks process birth and group membership, and refuses to escalate against
a replacement owner. The result reports host and container shutdown
separately.

On a branch, `exec` reads the branch override, the internal override for
that instance and its runtime metadata in launch order. A linked worktree
notice goes to stderr. Once the request can run here, the CLI records
usage in the checkout's `.hack/.internal/branch-usage.json`, preserving
any name saved at startup. It never changes `hack.branches.json`.
A write failure is a warning. A change to the selected project or files
during the update stops execution.

A saved base and a branch can share the same Compose label. For example,
a base called `demo--qa` conflicts with the `qa` branch of `demo`. With
explicit Compose, `up`, `restart`, `down`, `logs`, `exec`, `run` and
`files` refuse an ambiguous saved label with `E_USAGE`. Check the
checkout and branch before retrying. A matching label in `ps` only
shows what Docker reports for that name. It cannot authorize an action.
If the file browser needs Compose to expand a variable in the project name,
it verifies the resulting label before looking up any replica. Commands
recheck the label after preparation. A conflicting claim stops
the command before execution. A change to an unrelated copy can proceed.

With `--expect-compose-project`, `logs` and `exec` check the exact project
key and any saved engine evidence. The log reader checks the daemon before
and after a project-label listing, even for a lifecycle-only read.
`exec` lists with the same Compose files, profiles and environment as
the command. Every
matching container, including stopped replicas, must belong to this
checkout. One-off containers and unselected services are excluded. A
failed or incomplete listing stops the request before output or execution.

Opening `hack tui` by path can register a Compose checkout and record
a linked worktree. An unrelated checkout with the same name keeps its
registration. A dashboard opened with `--project` keeps the original
registration ID. If that ID or checkout changes, or if a new project
appears closer to the selected path, reopen the dashboard before running
another action or attaching a shell.

On the dashboard, select a classic Compose service and press `U` to start it,
`R` to recreate it or `D` to stop it. The dashboard refreshes status first.
If the service disappears or the project changes, it cancels the action.
Lowercase keys act on the project.

For a Compose project with a saved generation, press `u`, `r` or `d` to
start, recreate or stop the whole project. The same keys work for adopted
containers. Select an adopted service and press `U` to start it or `R` to
restart its original container. A second status check must identify the
same checkout, manifest and service. The action checks that identity
again under the adoption lock. A rollback or a replacement generation
cancels the request. Pressing `D` leaves the adopted project running.

For a new or stopped Native project, press `u` to start it. Once the
services appear, the dashboard follows a running service automatically.
In a Direct VM, use `u`, `r` or `d` for the whole project. Selecting a service
chooses its log stream and shell. It never turns a single-service action
into a restart of the whole VM. The dashboard uses a fingerprint of the project
record from its private status check. If another command replaces
the record, press `g` to refresh before trying the action again.

After a Direct VM restart or an interactive shell, the dashboard checks
status before reopening logs. It follows the new instance even if the
service keeps its name. The log pane retains earlier messages. If the
stream closes, press `f` to reconnect without repeating the restart.
Status and log reads can wait up to one second for the project lock.
Hack never retries a command or a restart to recover a stream.

Native and adopted projects stream one selected service at a time.
An adopted log reader holds the same lock as status and service actions.
Automatic status refresh pauses during that stream. Press `g` to close
the reader, check status and resume the stream. The dashboard also
closes the reader before a service change.

The dashboard offers `u` for a first Compose start when `ps` reports
that the project has never run and returns no validation diagnostics.
When an authored Compose project has stopped and has no services left,
the dashboard shows `stopped` and offers `u` to start it again. It waits
for a new status before following logs. An empty list during shutdown
still shows `pending` until Hack confirms the stop.
If status is unavailable, press `g` to retry. An invalid response or a
replaced checkout cannot authorize an action.

On whole-project Compose shutdown, Hack checks the checkout and Docker
connection before dispatch. It can retry cleanup for remaining containers
whose labels establish ownership. Hack retires the saved launch only when
the generation and daemon still match and no project containers, networks
or lifecycle owners remain.

Pass several service names to `up` or `restart` to change them together.
Hack keeps their first occurrence in command order. It verifies each
installer once, uses one mutation record, and tracks each selected service's
environment separately. A failed create leaves the selected fingerprints
unknown and keeps the other fingerprints.

At a terminal, `up` reads the live DNS address. If internal DNS is enabled
and missing, accepting the prompt invokes `hack global up` separately.
The [global stack](#global-stack-observations) has its own setup and
compatibility requirements. Declining continues the project start. Canceling leaves the project stopped if it was stopped.

When `restart` or whole-project `down` would interrupt a running one-shot
dependency, the default terminal answer leaves it running. The prompt
releases the checkout locks. Hack checks the launch again after the answer
and, for `down`, asks about newly running jobs after a before hook.
JSON and noninteractive runs report interruptions without asking.

For image-based Compose projects, `up -d --wait` applies the readiness
wait to the start phase. A successful exit counts as completion for a
service declared with `restart: "no"`, the `hack.service.one-shot=true`
label, or an active `service_completed_successfully` edge. A running
dependency on such an edge extends the start's idle budget up to the
configured ceiling. A failed read grants no time. A targeted start uses
`--no-deps` and cannot take extra time from another service.

The CLI selects profiles from `--profile`, then from the effective
`COMPOSE_PROFILES` environment. The saved launch keeps profiles used by
earlier generations of the same project. A whole-project `down` includes
these, its own requested profiles and the current environment selection.
Use plaintext names for this selector because Docker arguments and launch
records include profile names.

For Compose `up`, Hack checks the shared external networks used by
the selected services and their required dependencies. It skips optional
dependencies outside the active profiles. When internal DNS and TLS are
off, joining `hack-dev` still requires checking the proxy.

A launch can record a container or named volume for later cleanup.
The Docker daemon, project label and checkout must match. Hack records
only local volumes with the conventional project prefix and a matching
declaration, observed creation time and no driver options. External
volumes, explicit names and bind mounts get no volume receipt.
`down` leaves named volumes in place.

Preview stale checkout and orphaned container candidates with
`hack projects prune --dry-run --json`. Add `--project <name>` to narrow the
scope. Without `--dry-run`, `--json` applies the plan without a prompt.
Hack checks the registry under its write lock and rechecks the Docker engine,
full container IDs and Compose ownership before forced removal. If Docker
refuses a removal, Hack reports failure. Earlier registry edits or container
removals can already have taken effect. Preview again before retrying.

Use `hack resources list --json` for the Compose and Native inventory.
Shared images, networks and volumes list all observed owners. The response
keeps missing observations separate from a complete, empty inventory.
A Native graph needs a valid run mapping and checkout receipt. Unattributed
volumes remain visible. The CLI reports unknown activity for a lifecycle
supervisor without a live observation. It never removes a Native object
from this listing.

When you select a Compose checkout through a symlink, Hack keeps the
selected name for default project and host names. It reads the configuration
and generated overrides from the physical checkout. Both `up` and a full
`restart` use that directory in the launch receipt. Moving or retargeting
the link does not detach the checkout or grant permission to remove its data.
Keep the registry in a private directory at a physical path when setting
`HACK_HOME`.

Run `hack resources remove volume:<name> --dry-run` to review the volume
and its launch paths. A volume must have no container references. Every
launching checkout must be absent under its original parent, with no
remaining project, worktree or run mapping. For a stopped container,
use `container:<full-id>`. Every observed container in that Compose
project must be stopped. A verified checkout may still exist.

Pass the reviewed token with `--confirm` or confirm at an interactive
terminal. Hack repeats the checks under the Compose name lock. It verifies
the engine and resource identity again, asks Docker to remove the object
once without force and retires the matching receipt on success. If Docker
loses the reply, inspect the resource before starting another removal.

For a whole Compose project, Hack runs finite lifecycle commands from
the project root or the hook's configured directory. Legacy `startup`
commands follow `up.before`. A restart runs both down phases before
starting the up phases. A service selection skips the project hooks.
On an attached start, `up.after` waits for the client to exit successfully.

Persistent `up.before` commands start in declaration order. Named
`lifecycle.processes` run after the before hooks. Both runners mask selected
environment values before splitting either stream into log lines.

With the default `mux` runner, each command has a tmux window. Hack checks
the server, pane PID and identity of the local socket peer before recording
the pane and process group. It then sends the command and environment
over the private connection. Losing the window reply leaves the command
unstarted. On shutdown, tmux checks ownership again before sending an
interrupt or closing a session. The pane worker sends SIGTERM to the
persistent command's process group and allows three seconds for cleanup,
including when the parent shell exits first. Hack keeps the journal if
it cannot confirm that the recorded processes have stopped.

Set `lifecycle.runner` or `HACK_LIFECYCLE_RUNNER` to `supervisor` to use
the installed `hack-lifecycle-supervisor` and its private launch protocol.
The project records the attempted launch before sending the command.
A lost reply cannot trigger another launch.

An unchanged definition and host environment let a second start adopt
healthy processes. Adoption changes the cleanup epoch. An interrupted
creator can stop its own processes only while its entry still matches.
Restart stops the previous group before the next start.

Lifecycle commands receive the winning global and host values in layer
order. A Compose service named `host` keeps its own values private. A
tmux session receives the managed environment as part of session creation
through stdin. The child command uses the separate pane connection.
Values never become tmux command-line arguments.

### Upgrade checks

`hack upgrade check` audits the selected global config, secret store,
registry, projects and worktrees. Its version 2 JSON report includes the
findings, their owners and a plan. A blocker or an incomplete required
check makes `ready` false and returns exit 1. Missing registry entries are
separate from live checkouts that cannot be read. The key check does not
prompt the OS keychain or provision keys.

On Linux, the machine report also checks the selected CLI, release
companions, login service, engine, global proxy and DNS. Proxy checks
use the running container's labels, public root and published loopback
bindings. The report omits other processes' listener names on failure.
Set `HACK_HOST_PROBES_DISABLE=1` for an offline report on either platform.
This leaves the host check incomplete.

On Apple Silicon the audit also counts Native configuration blockers,
environment notices and required consent for registered Compose projects.
It reads the checkout's Compose file, project settings, managed key names,
host aliases and supported adaptations. It does not start a VM, open a
secret store to count notices or certify that a service can run. Native
project files follow a different path and receive an incomplete check.
Protected layers, dynamic host aliases, custom machine settings and
unresolved service files can select the compatibility reader before any
machine probe. Check, review and apply share this audit.

Run `bash tests/e2e/rust-cli-native-preflight.sh` on Linux or macOS from
a development checkout. It compares the counts with the TypeScript reader
using two isolated homes, with and without shared source and profiles.

`hack upgrade review` lists decisions that need a person. Use `--project`
to include a registration's worktrees or `--only` for finding IDs. Review
never executes a suggestion or writes a snapshot. A review can finish
successfully while the check still reports a blocker.

The [upgrade comparison](../../tests/e2e/rust-cli-upgrade-check.sh) uses
a container with a private filesystem and no network. It compares both
clients on synthetic registries, encrypted layers and file stores, fake
engine responses and review selections. It also checks that a stalled
Git probe times out and is reaped.

### Applying upgrade fixes

Use `hack upgrade apply --dry-run` to preview repairs. Select a registration
with `--project` or list fix IDs with `--only`. The available repairs merge
managed ignore rules, remove unmodified agent files with a verified plugin
replacement, and remove group and other permissions from eligible keys.
Permission repair leaves key bytes and owner access intact. It never creates,
moves, rotates or untracks a key.

The command saves a private snapshot and a journal before changing files.
Use `hack upgrade apply --resume PATH` with the **manifest** path, without
selection flags. Resume reuses the original selection and checks the current
registration, target paths, original bytes and expected result before
continuing. An interrupted write can be recognized by its exact output.
An unrelated edit is left in place. The journal and rollback share a lock.
A run may complete only part of the work. Inspect each target before retrying.

Choose `--snapshot-root` on the targets' filesystem outside the repository.
An existing ignore file is exchanged with a staged file. The old inode
stays inside the snapshot so a writer that still has the file open does
not lose its later edits. Rollback restores the captured bytes. Review
those later edits separately.

The [apply comparison](../../tests/e2e/rust-cli-upgrade-apply.sh) checks both
clients in isolated homes. It compares previews, exit codes, file contents,
modes, manifests and journals, then uses the other client for recovery.
It also simulates interruptions and checks damaged state and late edits.

### Upgrade recovery

`hack upgrade snapshot` keeps the global configuration, registry and active
file store together with the inputs and possible migration outputs of each
registered checkout. An absent target has an explicit record. Missing
projects are skipped. Unreadable checkouts, malformed registry entries,
links and overlays requiring a keychain prompt appear in the coverage
report. No provider is contacted. Check `complete` and `gaps` before relying
on a snapshot.

The manifest and content-addressed blobs live under
`$HACK_HOME/upgrade/snapshots`, outside Git working trees. Each snapshot
uses private directories and files. Environment migration uses the same
versioned manifest. A missing or invalid blob cannot authorize replacement.

`hack upgrade rollback` lists available manifests. Supply
`--rollback-manifest PATH` to restore under the apply lock. A file must
match the recorded post-upgrade bytes and mode unless `--overwrite` is
explicit. The previous inode stays in `displaced/`. A matching interrupted
move can resume, and the restored target is never overwritten on a second
run. Restoration stages a verified copy privately and requires hard links
on the same filesystem. A concurrent writer, a non-file or an unsafe
directory can leave an entry incomplete. Check each result and its
`kept_as` path before retrying.

The [snapshot comparison](../../tests/e2e/rust-cli-upgrade-snapshot.sh)
runs both clients with temporary homes and synthetic keys, then crosses
the manifests between clients while a writer holds the displaced file
open.

### Compose data transfers

`hack data export` and `hack data import` use the selected Compose
project, branch and managed environment. They reuse the launcher's
environment file when it still applies. They never regenerate that file
or run a secret provider for a service reference. After a launch record
has gone, pass `--env` when the project has overlays.

The Rust client streams the tar and checks Docker's labels, engine
identity, volume mounts, containers and events. A stopped container
holds each named volume against deletion. The copy uses the inspected
directory through a separate bind mount. Export compares the source
tree before and after copying with the tree in the archive. It writes
the manifest last and publishes a completed directory with one exclusive
rename. A directory ending in `.partial` cannot be imported.

Import stages verified bytes in private, unlinked files and checks every
archive tree before it writes to any target. A completed restore is
verified again on a repeat. Replacement requires an unfinished journal
and the same backup's source label. Rust repeats the volume inspection
immediately before clearing that earlier partial copy. Other data stays
in place. An interrupted restore into a previously empty, unlabelled
volume needs manual inspection if it now contains data.

The pinned Docker image still runs Bun for the tree, archive and backing
checks. The helper programs and image digest come from
[the protocol generator](../../scripts/export-cli-spec.ts). The local
CLI runs without a Bun process for these cases. The
[transfer comparison](../../tests/e2e/rust-cli-data-transfer.sh)
checks both clients against an isolated synthetic engine. It exercises
input replacement, cancellation, uncertain creates and changed mounts.

### Data cleanup

Use `hack data cleanup --nonce NONCE` with the same checkout and branch
as the interrupted export or import. The private receipt in
`$HACK_HOME/data-cleanup` identifies the project and its environment.
An unrecorded selection with more than one possible environment is
ambiguous. No helper is removed in that case.

Hack checks how the project selects Docker, the endpoint digest and the
daemon ID. It inspects each full container ID for the nonce label before
removing it. It confirms removal with another inspection. A timed-out
creation can become visible later. The receipt keeps each unresolved name
until Hack finds that name with the nonce and confirms removal. An empty
list alone cannot settle those names. Cleanup never removes volumes.

The [cleanup comparison](../../tests/e2e/rust-cli-data.sh) checks the
commands, diagnostics and remaining receipt against a synthetic engine.
It compares the public error line for a missing branch host and omits
the JavaScript stack. The Rust client also checks for late changes to the
receipt and environment.

### Global stack observations

For a local installation with Docker running, `hack global status` prints
the service and network tables. Add `--json` for the original status
document. Rust checks proxy attachments against the same Caddy service
list it displays. An unreadable proxy inspection gives
`proxy_network.ok: null`. It does not fail the overall summary. On Linux,
the DNS result also appears separately. Service and network reads wait up to
15 seconds. A network list timeout reports `E_TIMEOUT`. You can interrupt
the command even if the program receiving its output stops reading.

If a stack directory or its Compose file is absent, status reports the
missing installation and checks the other stack independently. A Native
preview can have a separate home. Use
`HACK_RUNTIME_BACKEND=compose hack global status` to inspect the shared
Compose stack for that invocation. This leaves the default engine unchanged.

Ordinary status can offer to start a stopped backend. Startup and legacy
integration settings can still require the compatibility executable.
Once Docker answers, an interrupted or failed status check never dispatches
the command a second time.

Use `hack global status --json --observe` to inspect the stack without
starting Docker, the daemon or a service. The result distinguishes a
missing installation, a stopped engine and an unanswered probe. It checks
the Compose services, the two managed networks, the proxy attachments and
host DNS. A failed check takes precedence over an unknown check. A
partial read cannot establish health. A failed Docker probe reports its
exit code and omits arbitrary backend diagnostics.

For a running Docker engine, `hack global logs` follows the proxy by
default. Select a logging service to read its own stack. Use `--no-follow`
for a snapshot. Pretty output groups lines per service and stream.

The first interactive `up` of a Direct VM project asks to share the checkout
when it has no machine settings. `native setup` asks the same question for
both project formats. The question comes before the home, hooks and VM. A yes
publishes a private settings file for that checkout, then `up` reads every
input again. Existing settings and `HACK_NATIVE_SHARED_SOURCE` always win.

A standard installation selects the machine engine for `global up` and
`global install`. Project settings do not affect these commands. If Native
is selected, use `hack native setup`. To start the shared Compose proxy
explicitly, run `HACK_RUNTIME_BACKEND=compose hack global up`. Automatic
Compose startup first checks the Docker daemon and Compose version.
Use `global install --plan --json` to inspect installation steps.

When Compose is selected and Docker is absent on Linux or macOS, the
installer checks optional user tools and stops before network, proxy,
DNS and trust setup. It uses the updater's pinned Mutagen archive and
leaves existing files with different contents intact. On macOS, it offers
chafa and mkcert separately. Use `--install-brew-deps` to consent to
both. A noninteractive run without that flag skips missing formulae.
The tmux hint follows the environment and global session settings.

On Linux, `hack global install` can set up a new home on a running local
Docker engine, with or without a terminal. The same optional Mutagen
setup and global session checks run with or without Docker. A removed
session mux stops installation before proxy files or networks change.
Hack checks the Compose plugin and ensures both networks exist. The
ingress subnet determines whether to use static or dynamic addresses.
If another installer wins network creation, Hack inspects the network
again. It never retries creation after a failed request.

The global Compose documents, CoreDNS configuration, logging files and
four schemas come from the TypeScript renderers during reference generation.
Docker 25 and later get faster startup probes. Older or unidentified
engines use a two-second health interval without `start_interval`.
Hack holds the proxy change lock during installation and startup. A
changed input stops the operation. An unsuccessful start leaves the
files available for inspection and does not advance the installation
version. A fresh home leaves logging off unless the setting enables it.

If Docker cannot publish ports 80 or 443, Hack reports visible listeners
and suggests a different `proxy.bind_address`. Inspect the address before
retrying. A loopback address limits access to this machine. Hack removes
only a confirmed, never-started Caddy service container from this Hack
home. It keeps the original exit status and leaves the next start to you.

On Linux, set `proxy.bind_address` and rerun `hack global install` to
apply a new IPv4 or IPv6 address to both ports. Rust first checks the
whole proxy file against Hack's generated versions. Hand edits still
need the compatibility installer to make a backup. If the setting is
missing, the compatibility installer preserves an existing restricted
address instead of exposing the proxy on every interface.

Run `bash tests/e2e/rust-cli-global-install.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI`
to compare files in a networkless container. The simulated Docker client
deliberately fails the first proxy start. The test checks the exit code,
the absence of a success record and the number of start attempts. It
also compares both files after retries on IPv4 and IPv6 loopback.

On Linux, `hack global install --plan --json` reports the ordered steps
and the prerequisites it cannot verify. Exit 3 means the plan is
incomplete. Exit 1 means the installation would be refused, and exit 2
indicates a usage error. The plan does not execute a proposed command.
Root file steps identify the input by byte length and SHA-256. When
DNS changes are pending in a non-interactive installation, Hack prints
the commands and configuration for review. An interactive install shows
which resolver files it would replace and the commands it would run. You
can decline or cancel at the prompt to keep the proxy without changing
host DNS. With confirmation, Hack rechecks the bridge, resolver files and
global settings before applying the plan through system sudo. It stops
on the first failure and verifies the route before recording success.

On macOS, `hack global install --plan --json` previews Docker startup,
resolver ownership, Homebrew DNS setup, trust and recovery authorization.
It lists conditional steps in order. It does not start Docker or execute
the proposed commands. Installation needs a CA from the selected Caddy
container even when an older export exists. If the container is missing
or its root cannot be determined, the preview reports the unresolved
trust step and exits 3. A conflicting custom DNS claim stops the plan
before Docker startup. Actual installation still uses the compatibility CLI.

On macOS, `hack global trust --plan --json` checks whether Compose
would refresh the public Caddy certificate before changing trust. On a
fresh installation it can report a missing export directory without
creating it. If the export changes during the check, repeat the plan. If a
running Caddy would supply a different root, run the plan again after
the export is current. When the export is eligible, Hack checks the
exact certificate and TLS verification in the System keychain. The
preview lists the proposed steps without writing a file, running sudo
or changing the keychain. Native projects use the exact HTTPS origin
check in `hack doctor`.

On Linux, `hack global trust --plan --json` reads only the public root
from the running Caddy service. It uses the trusted system Docker client
and socket. The caller's Docker context and the project's Compose files
cannot select the certificate. Hack checks the container before and
after the copy, rejects extra archive entries, verifies CA eligibility
and checks the root signature. It reports a missing or stale export as
a separate step and leaves it unchanged. The remaining steps describe
system trust, browser databases and the host environment.

Without `--plan`, Linux refreshes the export from the checked root and
confirms that Caddy still serves the same root before each trust phase.
System updates require a terminal confirmation. The system helper receives
only the checked bytes on stdin and verifies their size and digest.
Without confirmation Hack prints instructions and can still update user
trust. Review the plan first if you only want to inspect the steps.

For each browser NSS database, Hack checks the owner, directory chain
and file identities before and after each `certutil` call. An unsafe
database is skipped. A replacement during an update stops setup. Hack
checks the stored certificate and TLS issuer flag before reporting success.
A missing `certutil` leaves browser setup pending. The host script uses a
separate copy of the verified root and adds a combined bundle when a
system bundle is available.

Run `bash tests/e2e/rust-cli-global-trust.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI`
with an image containing tar and a system CA bundle, without Docker, sudo
or certutil installed. The disposable container uses synthetic certificates
and a simulated Docker client. It compares generated files and tests
rejection of changed service identity, a redirected script and bad copies.

Run `bash tests/e2e/rust-cli-global-plan.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI`
to compare JSON and exit status in a disposable container. The test
fails if a planned action runs or a global stack is created.

A standard installation uses the machine engine for `global dns`. An
explicit backend or global engine setting takes precedence. Project
settings and Docker inventory do not participate. An invalid global
engine fails before Hack selects a suffix.

With Native selected on Apple Silicon, use
`hack global dns preview --domain v5.hack.gy --json` to inspect a custom
claim without writing files. The preview checks the active dnsmasq
include argument, configuration sources, hosts file, resolvers and
private receipt. A child of `hack.gy` also needs its existing parent
route. Custom claims cannot take over `hack` or `hack.local`.

Use `--domain hack.local` to inspect the built-in route. A pending
repair reports how to undo it. The preview checks the shared HTTPS
owner before reading DNS files. A second claim, a foreign resolver or
an older target that still accepts connections prevents a repair
recommendation. Privileged activation and rollback can still use the
compatibility executable. The Linux comparison in
[the DNS fixture](../../tests/e2e/rust-cli-global-dns.sh) covers selection
and refusal behavior. It does not exercise a live macOS resolver.

On a home with an installed proxy, `hack global up --logging` creates
the missing logging stack. Hack rechecks the settings it saved and every
new file before starting containers. An older home with a logging
directory and no explicit choice keeps logging enabled. A later
`--no-logging` stops that home's containers and keeps their volumes.

`hack global up` starts installed local Compose stacks on Linux and macOS.
On macOS, Rust checks whether dnsmasq needs privileged recovery first.
It checks the Compose plugin and the proxy network before startup, then
watches each container. A stopped or unhealthy service fails startup.
The proxy has 30 seconds to become healthy. Logging has 120 seconds.
For older stacks without health checks, Rust watches the proxy for two
seconds and logging for ten. An empty or incomplete container list
cannot establish readiness, even after Compose exits successfully.

Hack sends the DNS probe to the verified Caddy container by ID and
checks the selection again before reporting readiness. CoreDNS answers
must refer only to the running proxy. The HTTPS check
requests the configured schemas host using the running Caddy root.
A response from a different issuer fails verification. If the root or
an inspection tool is unavailable, the corresponding check is unknown.
Read `data.routes` in the JSON result to tell which checks passed. A
logging failure keeps the earlier route results in `error.detail`.

`--logging` and `--no-logging` save the setting for later runs. Disabling
logging stops containers only after checking their Compose working
directory twice. The data volumes remain. Repairing custom logging
files, handling conflicting reserved addresses, login image validation,
Mac DNS recovery, custom transports and active remote bridges still use
the compatibility executable. Ensuring the optional daemon can also
invoke it. New local homes omit the legacy empty bridge file.

With Docker running, `hack global down` stops logging first and then
Caddy. It waits for other proxy changes and writes a new generation
before and after stopping Caddy, even on failure or cancellation. When
Compose reports an error, Rust returns the first nonzero status. Earlier
versions could report success after a failed stop. The compatibility
executable still handles the remote bridge and host DNS removal.

`hack global logs-reset` defaults to keeping the logs. An interactive
confirmation applies to the selected Docker engine and the current
logging directory, Compose file and `.env`. A changed selection cancels
the reset. If configuration files are missing, the CLI can list leftover
volumes. It leaves them in place because their labels alone do not
identify which Hack home created them.

`hack global ca` copies the running Caddy container's public root into a
private staging directory. Before replacing the exported file, Hack
checks the certificate type and validity, the container ID and the prior
file. The public file is readable by containers running as another user.
`--print` prints the certificate. Export leaves host trust unchanged.

`hack global cert` uses mkcert to generate a certificate for the specified
hosts. Only `--install` requests a trust change. An installation failure
stops before generation.

### Passive CPU accounting

The [diagnostic launcher](../../docs/reference/native-cpu-diagnostics.md)
can supply a private, empty file on an inherited descriptor. The Rust
dispatcher consumes the flag before starting any workers. Children of the
bounded process runner do not inherit a valid report descriptor. A final
transfer to the TypeScript executable passes the original capability to
that executable after rechecking the file. Timing environment variables
do not change command selection.

The report records CPU since process start and the actual exit status,
CPU and peak resident bytes for each registered child of the bounded
process runner. It never records command lines or environment values.
Unknown commands make accounting incomplete. Interactive terminal owners,
runtime workers and external processes outside this runner are not
included. A file change or a low file size limit can prevent a report.
The command keeps its result. The [accounting tests](tests/cpu.rs)
compare the totals with an independent wait on a CLI that reaps a helper
and its busy descendant. This checks accounting accuracy for that workload.
It does not measure startup performance.

### Native preflight

For a Compose-file project, `hack doctor --native-preflight --json` reports
setup, project findings, source consent and the runtime review separately.
A completed review can still report a blocker. Check `data.ready` before
assuming the project can start. The check validates the machine HTTPS
settings and any explicit Caddy binary, SHA256 and port together. A partial
override or an invalid machine setting produces `native_settings_invalid`.
Preflight does not start Caddy or request share consent for an unreadable
configuration.

In a Compose environment map or list, the file check reports each missing
reference separately, including repeats in one value. The warning identifies
the service and destination key. It omits the referenced name and value.
Escaped dollars and references with defaults add no missing-input warnings.

For a plain image project the bundled runtime uses its linked planner.
It can review published ports, literal environment maps and `NAME=value`
lists, stop grace periods and short mounts of declared project volumes.
For plaintext managed layers, preflight replaces each managed entry with
a null placeholder, including any value it shadows. The planner receives
the service names for start review. Only active services get a warning
about skipped automatic restarts. A change to a selected layer during
the check invalidates the result, even if its keys stay the same.
An unmanaged bare name or null value still needs a shell lookup.
Host mounts also need a source review.
An explicitly selected `HACK_NATIVE_BINARY` checks setup and, where supported,
reviews the original file and its normalized form. Hack checks the project
again between calls and reports only validated setup states and findings.
A missing or incompatible reply cannot establish readiness. Projects with
private inputs or custom adapters can still need the compatibility handler.

### Local diagnostics

When `hack ps` cannot resolve service values, it checks source modification
times against the saved launch. This can advise refreshing the instance
without attributing the change to an individual service. Diagnostic
subprocesses receive no environment key.

Run `hack crash-capture --path DIR --since 45m` after a failure. It creates
a new private directory under `.tmp`. Start with `summary.json` for the
recovery checklist and `commands.json` for individual exit codes. A failed
probe is recorded even when the bundle is complete. The CLI never runs
the suggested repair commands. Its child checks use the same executable
and can still require the compatibility bundle.

The CLI keeps a bounded tail of each diagnostic, with a 30-second limit
per command. The macOS log window goes directly to the log tool. Container
inspection excludes the environment and health-check output. The process
list includes executable names without arguments. The writer filters
credential assignments and private-key blocks. Treat all diagnostic
output as private and review it before sharing. Application logs can
contain other sensitive data.

[The Linux bundle comparison](../../tests/e2e/rust-cli-crash.sh) runs
both clients in an isolated container with simulated Docker output.

Use `hack doctor --machine --json` to inspect the selected installation
without discovering a project or applying repairs. On Native, the Rust
client reads setup, checks the shared HTTPS owner and reports the active
root's System keychain trust on macOS. A retained certificate alone
cannot establish trust. Each check has machine scope in
`hack.doctor.machine.v1`. An error returns exit code 1. Warnings alone
return 0.

The first pool status observation describes idle or retained work. A
second observation decides whether to ask about capacity for a new
pool. The probe never starts a VM. A shared pool refusal says nothing
about Direct VM eligibility. The audit can run other Hack installations
with `--version` to report PATH and user MCP mismatches. It also checks
for missing checkout roots and inspects file permissions and Git ignore
rules for the configured store and key without reading their contents.

Inside a Native project, `hack doctor --json` also reports project
checks. For a project defined in `hack.project.json`, look for
`native config`, `env key` and `native source size`. In a project defined
by a Compose file, the audit checks the environment key and stored
secrets, then explains which features require Compose, whether the
builder is available, and which services have data or process issues.
It reports the source of a share grant without passing its value to a
service. An inactive profile's process issues appear under
`nativeProcess.profiled`.

On Linux with a Direct VM bundle, a Compose-file project that explicitly
selects Native gets a shorter report from the Rust client alone. It
checks the bundle's files, its guest agent's CPU, the Native home and
access to `/dev/kvm` under `native runtime setup`. It has no pool,
builder, source size, trust, environment key or stored secret results.
`native start capacity` is always `unknown` there and lists what was not
checked. The audit does not run a program named by an MCP client. Under
`compose backend features`, `composeBackend.nativeUpRefusals` holds other
reasons that `hack up` refuses the project, `profiled` holds refusals that
apply when a profile starts the service, and `reviewed` is `false` when
some inputs could not be checked. An existing `env_file` or a secret layer
is one such input. A named runtime, a candidate, a release build and a custom
transport keep their previous owner. The
[Direct doctor tests](tests/doctor_direct.rs) use programs that only
record that they ran.

The report describes a snapshot. A prepared builder record can outlive a
change to its files. Setup and builds check those files. Run
`hack doctor --native-preflight` for a more detailed startup assessment.
Neither command starts the project.

Use `hack doctor --install-checks --json` to inspect PATH order, Desktop
capabilities, daemon ownership and version, stale entries, the setup
version and the v4 proxy layout. It never executes another installation
found on PATH. It works outside a checkout.

Preview `hack doctor --fix --only install-leftovers` before cleaning a
stale daemon PID or API socket. Add `--yes` to apply without a prompt.
A live listener or a change of owner cancels the repair. The separate
`install-daemon-version` repair requires an older, verified daemon at the
selected executable. A manager-owned daemon needs its service manager.
Use `--json` without `--yes` for a read-only preview. The
[installation comparison](../../tests/e2e/rust-cli-doctor-install.sh)
uses disposable homes and private Unix listeners.

On Linux an atomic install can leave a direct daemon running from an
unlinked executable. Run `hack daemon start --json` from the same path.
It replaces an older daemon and reuses a matching one. Explicit
`restart` and `stop` can also act on that verified daemon. These commands
hold the old process and executable descriptors, check the API peer and
version, and verify the listeners before signalling. A different install
path, a remaining hard link, a newer version, a service owner or uncertain
identity blocks direct recovery. Before stopping the old daemon, Hack
checks the executable and the directories and programs on the service
search path. It checks again before launching the replacement with that
path. A fresh start still uses the caller's environment. The new daemon
must claim a vacant PID file and socket. The
[update rehearsal](../../tests/e2e/rust-cli-daemon-update.sh) takes a
current CLI, local Linux image and older CLI. It runs in a disposable
container with a private home and no network.

On Linux, the first `hack doctor` can run before any setup. Outside a
project, with Compose selected and an unused Hack home, the Rust client
runs the complete machine audit as text or with `--json`. It covers the
installation, tools, Docker, shared networks, daemon and login service,
DNS, the proxy, certificates and secret files. It reads Docker, the
resolver and the service manager without starting or changing anything.
An unreachable Docker or missing network is an error with exit code 1.

An unused home has no global config, project registry, `caddy`, `logging`
or `daemon` entry and no managed `fzf` or Mutagen. If one exists, even as
a dangling link, the compatibility client runs the whole audit instead.
So does an fzf or Mutagen path override, a missing `PATH`, a `HOME` that is
not absolute, a linked `hackd.service` or a `systemctl` that another
account can replace. That choice reads files only and comes before the
first Docker request or output. After it, a failed or
interrupted check never transfers. Each Docker read, lookup and tool probe
has a time limit, and a signal ends the audit with its usual exit code.
The fresh Docker check, DNS lookups and port diagnostics skip empty entries
in `PATH`. To select a local helper, name its directory explicitly.

The [unused home tests](tests/doctor_outside.rs) simulate Docker. Set
`HACK_CLI_REFERENCE` to a TypeScript build from the same revision and add
`-- --ignored` to compare both clients.
`logs.hack.gy` has a public zone, so two lookups can return different
addresses. The comparison ignores only that difference, within one address
family, and slow lookup timings.

In a supported Compose checkout, `hack doctor --json` checks local tools,
Docker reachability, environment configuration, generated files, the
managed ignore block and lifecycle sessions. Each result carries its
check ID, scope, area, elapsed time and repair metadata. Warnings and
errors have separate counts. These checks cannot establish the health
of global DNS, certificate trust or the installed daemon.

The project `env key` check reports the selected format and inspects local,
shared and primary checkout key files, tracked copies and public build
directories. It checks the environment fallback only when files supply
no key. The result contains diagnostic codes, relative subjects and
suggested actions. Doctor never prints key bytes or runs these actions.

Use `hack doctor --fix --only 'hack gitignore' --yes --json` to inspect
and update the managed block in the selected checkout. The repair
preserves user rules, rechecks the file and Git checkout before writing,
then verifies the result. It leaves the Git index alone. A symlink or
read-only file that needs a change fails verification.

The broader `hack doctor --fix` can remove a private generated Compose
override with literal values. The audit reports counts and omits values.
Unknown files and interrupted cleanup require inspection. A lifecycle
repair checks the launch record and daemon identity again under the
controller lock. It preserves sessions during startup, while containers
survive and whenever ownership is unclear.

`hack doctor --disk` uses the same read-only storage scan as
`hack native disk-usage`. It works outside a project without starting
a guest. A partial scan reports a warning.

### Shared host helpers

Hack checks each enabled shared helper on loopback before starting the
named processes. Only the configured environment names and the helper's runtime
settings go to the child. The identity response must match the helper
and upstream. An external listener can meet the requirement without
giving Hack permission to stop it.

A claim records the starting process before Hack releases the command
to run. A concurrent project can join a verified ready helper. An
interrupted start can release only the claims it added. A partial
Compose start or uncertain shutdown keeps the helper available.
Whole-project shutdown checks for surviving containers before releasing
the project's claim, even if its current configuration omits the helper.
The last client can stop a helper that Hack started after confirming its
process identity.

Run `HACK_E2E_CLI_BIN=/absolute/path/to/hack bun tests/e2e/run.ts --only=shared-host-helpers`
to exercise overlapping starts, failures and shutdown with a simulated
Docker client.

For a singleton command, Hack checks the configured TCP ports without
opening a client connection. With `onConflict: adopt`, listeners on all the ports can satisfy the
command without a launch. A partial set or the default conflict policy
blocks the start. If the ports are free the selected runner can launch it.
An external listener remains outside Hack's stop and restart ownership.
The next start checks the listeners again.

After Compose stops, a whole-project `down` also stops a recorded
supervisor through its installed control protocol. Hack compares the
selected journal entry before and after the request. An incomplete reply,
a changed owner or a changed cleanup epoch leaves the entry for recovery.
Only a confirmed stop retires the matching entry. Other checkouts keep
their records. `exec`, `run` and `ps` do not control these processes.

A hook can call Hack. The launcher releases its checkout, project and
environment file locks before each command, then reacquires them and
checks the engine, inputs and launch again. A conflict stops the operation.
Hack does not repeat a hook. Exit 80 asks for human intervention. The JSON
error includes the hook, phase and a short stderr tail. With `--json`,
hook output goes to stderr. Hack masks managed secret values before saving
or displaying the output. A private log under `.hack/.internal/lifecycle`
preserves the start, end and stream records for `hack logs`.

For an eligible attached `up`, Hack passes stdin to one
Compose client and groups multiline output independently on each stream.
The client starts in its own session before Docker runs. Hack forwards
each Ctrl-C to the Docker client, which signals its Compose plugin. Hack
waits for Compose to finish stopping containers, even when the input pipe
stays open. The first interrupt determines the exit status. If the output
reader closes, Hack asks the client to stop and drains its remaining output.
Hack restores the terminal settings when it still owns the foreground.
Hack releases the checkout and project
locks after dispatch so a second terminal can stop or restart the project.
A single-service launch reads an override named by its content hash. A late
exit cannot validate or rewrite a replacement launch.

For eligible Compose projects, `up -d` and `restart` publish
the selected branch, overlay, generation ID, Docker connection and
per-service environment fingerprints before creating containers. The CLI
compares two status listings. A service that disappears during startup
remains pending until it returns or the deadline expires. A failed
launch keeps its record until Hack can confirm the containers, project
networks and lifecycle owners are absent. A failed or timed-out restart of the
whole project permits one repair without forced recreation. The
command retains the original error even if repair succeeds. An interrupted
client cannot trigger that repair.

For a single service in an eligible Compose project, `up -d web`
and `restart web` create the container before starting it. Each step
uses `--no-deps`. Restart adds `--force-recreate` to creation. The CLI
checks the checkout, engine, environment and container owners before
dispatch. It records a pending mutation first and updates the service's
environment fingerprint only after a successful start. An interrupted
start leaves the previous fingerprint invalid until a later success.
`down --service web` stops only the owned replicas by ID. A failed
request after dispatch never retries through the companion.

For ordinary Compose projects, `files ls` and `files cat` select a running
replica from the requested checkout before reading by full container ID.
Only Compose receives application interpolation values. The direct Docker
helpers use the same transport settings. An associated launch supplies its
saved base name and overlay. For a pinned listing, the CLI checks any
recorded Docker connection and daemon fingerprints before listing replicas.
A stale project selection, a changed launch or an incomplete read cannot
trigger a second read through the compatibility CLI. Legacy state, lifecycle
journals and external references use the full resolver.

The installed names are `hack` and `hack-cli-compat`. Release archives
keep the historical executable at `hack` for older updaters and ship the
new entry point as `hack-rust`. The installer stages compatible siblings
before selecting the new entry point. Keep archives and installed trees
distinct in tests.

Use `hack update --check --json --observe` for one read-only release check.
It never downloads an archive, runs a helper, consults PATH or starts the
daemon. A failed read leaves availability unknown. The stable channel
uses the latest release. The next channel checks the first 100 releases
for the highest candidate with the same major version. A full page can
omit older releases, including the running release. A negative result on
such a page is inconclusive unless the page includes the running version.

`hack update --check` checks the running executable, its parent and the
release for this platform. `--repair` selects the current release unless
`--tag` selects another one. When no upgrade is available or repair is
requested, the check inspects the adjacent compiler and supervisor. A
renamed executable, a candidate or a Homebrew copy refuses before reading
release metadata, even with `--repair`. The [offline comparison](../../tests/e2e/rust-cli-update.sh)
tests both compiled clients with no network access.

For a standalone install, run `hack update` to confirm the release or
`hack update --repair --yes` to restore the running version unattended.
The updater follows the running executable. Normal installs use `hack` and
slim installs use `hack-real`. A local-bin link to an extracted release
updates `hack-rust`, its `hack` companion and the archive's `assets` directory
in place. Keep the original `SHA256SUMS` beside the link target. It identifies
the archive layout even if a helper is missing. Its checksums describe the
original extraction. To verify an update, use the new release's checksums.
If `hack-rust` itself is missing, reinstall the archive. Running the
companion directly cannot replace the missing link target.
The updater never searches PATH for another installation. It checks the
archive against the release metadata's SHA-256 digest, then checks its
file inventory, CLI version and companion protocols before publication.

The updater stages assets beside the assets directory and executables
beside the running binary. It preserves custom assets outside the native
bundle and records the previous files in a private backup. It publishes
the CLI last. Cancellation or an error restores the displaced files when
their identities still match. If another writer has changed a target, the
updater preserves the backup and reports the affected paths. Inspect both
paths before retrying. A retry can recover a single displaced assets tree
when the target is missing. Multiple possible originals require manual
recovery.

The receipt includes the backup manifest, cleanup warnings, optional
Mutagen provisioning and the daemon outcome. An installed login service
is reconciled only when its daemon responds and the installed executable
still matches the verified file. An absent or stopped service stays stopped.
Keep a post-install warning separate from an installation failure.

To exercise a trusted, locally built split archive, set
`HACK_TEST_RELEASE_ARCHIVE` to its absolute path and
`HACK_TEST_RELEASE_VERSION` to its version without a leading `v`. Run
`cargo test --locked --manifest-path packages/hack-cli/Cargo.toml --bin hack packaged_split_release -- --ignored`.
This checks the archive, probes and installed hashes in a temporary home.
It skips the network download and release signing.

The [supervisor library](../lifecycle-supervisor/src/lib.rs) defines the
framed protocol and the exact version that the CLI expects. A staged Rust
executable answers the installer probe before parsing public commands.
The installer also probes the compatibility executable while the archive
ships both. A handler with a matching release number and a different
protocol leaves the previous installation intact.

A handler can decline an invocation before dispatch. Preserve the original
OS arguments when handing it over. Once a request may have reached the
runtime, return its result or an explicit failure. Retrying on another
engine could repeat a command or mutate a different project. The native
status, log and execution paths verify saved state and runtime identity
before contacting the guest. Tests use private temporary homes, mock
transports and PTYs. They do not establish VM performance, signing or
installed upgrade behavior.
