# What works and known limits

## Commands on native

See the [native command table](https://github.com/hack-dance/hack/blob/next/docs/native/limits.md#commands-on-native)
for supported commands and refusal codes. `hack config adopt` requires Compose
even with `--dry-run`. On native it refuses with `E_NATIVE_PROJECT_UNSUPPORTED`.

## Compose features that stay on Compose

See the [Compose feature limits](https://github.com/hack-dance/hack/blob/next/docs/native/limits.md#compose-features-that-stay-on-compose)
in the full table for the Compose capabilities that remain unavailable on native.

## Direct VM projects

On Apple Silicon, .41 checks eligible new native projects for Direct VM
support before starting the shared pool. Projects with pool data keep the
pool. Choosing an engine does not move data.

A Direct VM runs one project without a Docker daemon in the guest. Hack
imports each distinct Linux arm64 image as one read-only disk.
Services share a loopback network. For example, a client can reach a service
called `db` at `db:5432` because the guest maps service names to
`127.0.0.1`. Two services cannot listen on the same port. Hack forwards
published TCP ports to the Mac and sends configured HTTPS routes through
Caddy to the matching VM.

Use one shared, non-internal application network. A project can have up to
32 active services, 26 image references, 63 forwarded ports and 64 shared
directories, including named volumes. Grant access to the project folder
before starting. Separate networks and emulated amd64 services need
another runtime. For a new project Hack can select
the shared pool when it supports the requested features. After Hack has
selected a Direct VM, a failed operation stays with that VM. Check the
original checkout, branch and native home before retrying.

The service user must be able to enter the working directory and every
parent directory. This applies to the image default and any override.
Some Bun images start in a home directory that only the Bun account can
enter. If your checkout is mounted at `/app`, choose `working_dir: /app` in
Compose or `"working_directory": "/app"` in your existing native project file.

### Local Dockerfile builds

An eligible Compose service can use `build: ../api` or a mapping with
`context`, `dockerfile` and an optional `target`. Paths to contexts are
relative to the Compose file. Dockerfile paths are relative to the context.
Keep the context inside the project and exclude private files. A service
cannot declare both `image` and `build`. Direct builds accept no build
arguments. Use `FROM scratch` or public Docker Hub images for external
bases. Allowing a local registry for service images does not enable it
for Dockerfile bases. See [builder setup](setup.md#the-image-builder).

Hack stages the source and approved base images in a disposable VM with
two CPUs and 2 GiB of memory. Dockerfile `RUN` steps have no network access.
The worker exits before the service VM starts. The build context and
exported image each have a 512 MiB limit. Staged base images share a
1 GiB limit. The worker has 1,200 MiB of temporary build space.

The default service user (UID and GID 65534) needs read access to files
included by `COPY` and shared from the host, plus permission to traverse
their directories. Check the intended service user and file modes if the
image builds but the service fails to start. Keep private files private.

Stop the project before rebuilding. A live restart requires unchanged
build inputs and the existing image receipt. To force a fresh build,
run `hack down`, then `HACK_NATIVE_REBUILD=1 hack up`. A fresh project
whose context exceeds the Direct limit can use the shared pool if it
qualifies. A failed build never retries on another engine.

### Run and inspect a Direct VM

Use the same build and project directory throughout. Replace `api` with a
service in the project.

```sh
hack up -d
hack ps --json
hack logs api --no-follow --tail 50
hack exec api --no-interactive -- pwd
hack restart
hack down
```

For a project with [HTTPS routes](setup.md#https-routes-and-source-sharing),
`hack ps` and `hack status` show a route only when the running VM and its
HTTPS listener confirm the configured host, service and upstream port.
Use the installation that started the project. A second copy of
`hack-native` at another path can list running services but cannot
confirm the original listener.
When `hack status` lists several projects, it checks native routes live.
A cached service list alone cannot confirm a Direct VM's listener.
For a native-format project already running in a Direct VM, Hack resolves
the route with the saved profiles and environment selection. Changing the
route's target port can hide the address even while the service is running.
Restore the original port or run `hack down` before starting with a new port.
Repeating `hack up -d` checks every configured hostname, including the
OAuth alias. If Hack cannot confirm the routes, it leaves the VM running
and reports that startup is incomplete.
If the listener settings change, `hack ps` can still show published loopback
ports. For a running service with an unconfirmed route, `hack open --json`
returns the requested URL with `serving: false` and omits the loopback URL.

`hack logs api --follow` follows one service. Omit the service to follow
all of them. Hack checks the VM and service processes before and after
reading the logs. If the guest has discarded output or Hack cannot match
the previous lines, following stops. Use `--no-follow` to read what remains.
Direct VM logs do not record timestamps, so omit `--since` and `--timestamps`.

`hack restart` restarts the services in the running VM. Stop it with
`hack down` before changing the launch configuration. The Compose-file
start budget defaults to 300 seconds. `HACK_NATIVE_START_TIMEOUT_SECONDS`
accepts 60 to 600 seconds for `up`. An in-place restart takes at most
300 seconds of that budget.

`hack down` waits for the running project's frontend to acknowledge
the stop and keeps named volumes for the next start. If the images are
already cached, use `hack up -d --offline` to reopen the project without
checking image tags online. Direct VM projects refuse `down --remove-data`.

After a successful Direct `up` or `down`, Hack tries to keep the EROFS
image store within 16 GiB. Running and stopped projects, retained builds
and current tags keep their images even if they exceed that target.
If Hack reports incomplete helper cleanup, check `hack ps --json`, correct
the reported problem and retry `hack down` from the same checkout.

If a service fails during a fresh start, Hack stops launching dependents.
A database that has already started on a writable mount can finish its
timed command health check before Hack shuts down the VM. Hack allows
up to 10 seconds for these checks and up to 5 seconds to stop ready
services, within the original start timeout. A timeout or interruption
can still leave data partly initialized. Hack preserves the volume and
does not repair it. If the database cannot reopen it after you fix the
startup error, follow the database's recovery instructions.

### Hot reload in a Direct VM

When you save a file on the Mac, Hack notifies file watchers inside the
services that share its folder. This covers read-only shares and both ways
editors save: writing in place, or writing a new file and renaming it.
Named volumes send no notifications, because only the guest writes them.

Direct VMs skip the same folders as the shared pool. The list and the rules
for `.hack/hot-reload-ignore` are in the
[full limits table](https://github.com/hack-dance/hack/blob/next/docs/native/limits.md).
Rules are relative to the project folder, even when a service shares only a
subfolder such as `../src`. The files themselves are always shared.

`HACK_NATIVE_HOT_RELOAD=off` turns notifications off, and
`HACK_NATIVE_HOT_RELOAD_SKIP` adds rules for one start. Neither setting moves
a new project to the shared pool. The pool's limit of 100,000 files does not
apply to a Direct VM. A Direct VM reads the rules and settings when it boots.
`hack restart` keeps the VM running, so use `hack down` and `hack up` to apply
a change. Do the same once for a VM started by an older build of Hack.

## Other limits

### Shared pool

Projects can run together in a pool with up to eight shared project folders.
When a project with a Compose file needs a new approved folder, `up`
restarts an idle pool to add it and prints a notice. If the pool is busy,
`up` refuses to add the folder before startup hooks run. It names up to
three projects it can identify. Run `down` in each project using the pool,
or wait for a start, stop or image build to finish, then retry. Use
[`native prepare-share`](setup.md#https-routes-and-source-sharing) to add
several granted folders before the next boot without starting each project.

For a native-format project, `up` keeps the folders of an existing VM.
When creating a VM, it adds the project folder only if a service or job
mounts project source and this Mac grants access.

Each route and published port uses one application bridge socket. A new
development project pool normally has 16 application sockets and eight host
dependency sockets. The two kinds share a 32-socket limit. If spare sockets
would exceed the provider's boot command-line budget, the pool starts with the
requested counts. A running pool keeps its size. A request above its application
capacity gets `bridge_conflict`. If other runs hold too many slots, startup
returns `bridge_capacity_exhausted` before startup hooks or image acquisition.
The other projects keep running. Stop one to free slots and retry.

The desktop preview's **Doctor** view shows the selected native pool's state and
any memory or graph counts reported by Hack. A failed observation shows the pool
state as unknown.

A native home keeps up to 64 graph runs. A run whose data was removed
(`hack down --remove-data`, or a fresh start that failed) is archived on its own
when a new run needs the room. Runs that keep their data are never archived; when
64 of them fill the home, `hack up` refuses with `graph_retention_budget` until you
remove the data of a project you no longer use.

The host image cache keeps up to 64 verified registry archives and defaults to
16 GiB. When a new archive would exceed either limit, Hack first evicts
archives with a verified Direct EROFS copy. Within each group, the least
recently used archives go first. Recorded runs, retained graphs and active
loads keep their archives. If they leave too little room, Hack reports
`image_archive_cache_budget` with the new archive size and the number of bytes
in use. Images already loaded in the pool stay loaded.

## Native startup limits

The direct `hack-vmm stack up` and `hack-vmm stack restart` paths can start
independent services in parallel. A dependent waits for its own prerequisites
to pass their readiness checks. Each
service can declare `health_http_path`, `health_exec_argv` (executed inside the
container with its configured environment), optional `health_timing` (`timeout_ms`,
`interval_ms`, `retries`, `start_period_ms`, `start_interval_ms`; waiting one
initial interval before the first probe, honoring Compose probe budgets up to
`600_000 ms` via generation-bound cancellable `ContainerHealthProbe` with
`5_000 ms` default `start_interval` inside `start_period_ms`, and failing fast
after `retries` consecutive failures past `start_period_ms`, while omitting
`health_timing` keeps legacy fast polling), or `wait_for_exit` (for init/migration
containers that must exit with code `0`; completed init services are skipped during
stack-wide `freeze` and `thaw`). In-VM `hack-vmm stack restart` preserves each
restarted container's writable overlay layer (`CAP_CONTAINER_PERSIST`) while reusing
the live VM, VirtioFS mounts, and forwarded ports. Without a readiness check,
`depends_on` guarantees wave start order only. A single aggregate timeout bounds all
share mounts, container starts, forwards, waves, and readiness checks for the
operation. Direct VM projects use this stack runner. The shared pool has
its own readiness checks.

In preview .41, a direct stack started with `hack-vmm stack up --manifest -`
reads its configuration from stdin. Hack keeps the shutdown order and
stop signals on disk and leaves service environments out of that record.
Use `stack restart --manifest-stdin` to supply the configuration again.
A change to a command, mount or disk requires a new start. File-based
stacks can still restart from their saved manifest.

In preview .41, if a service behind a direct stack port rejects an upload early,
the proxy forwards the response before it closes the connection. It can
discard remaining upload data for up to one second after the response.
For example, an HTTP 413 means the service rejected the upload even if the
client finished sending it.

See the [native startup settings and refusal codes](https://github.com/hack-dance/hack/blob/next/docs/native/limits.md#native-startup-limits)
for the detached start budget and ceiling, the Compose-backed graph readiness
limit and the authored native startup limit.

The native authored runtime keeps up to 64 attempt directories in its active
inventory. When that inventory fills, it can move the oldest fully removed
attempt out of the inventory when no foreground publication, recovery intent,
persistent storage or retained private environment record still needs it. The archive keeps up to 256 removal
receipts for inspection and confirmation. After the archive
fills, the oldest receipts expire as new ones are added.

If all 64 attempts need their active directories, startup reports the attempt
limit. Run `hack doctor --native-cleanup inspect` for cleanup guidance.

## Idle polling and guest memory cadence

To avoid continuous idle CPU wakeups on quiet projects, background watchers back
off when state is steady and reset immediately on observed changes:

- **Restart supervision (HTTPS routes and loopback ports).** The foreground
  graph owner polls restart-supervised services every 1 s after startup or
  activity, then doubles the interval up to a 15 s cap while idle. The 15 s cap
  bounds the idle polling interval before a restart on a quiet graph is noticed;
  readiness checks, lease contention, and rebind work can extend the total
  outage beyond 15 s. Any probe recovery, route or port rebind, publisher exit,
  extension, restore, or lease deferral resets the interval to 1 s.
- **Attached `hack up` exit monitoring.** When all supervised services remain
  running in an attached `hack up` session, the exit monitor backs off from 2 s
  up to 30 s. Attached `up` can therefore take up to 30 s plus one status RPC
  round-trip to notice the final service exit and start cleanup.
- **Guest memory peak sampling.** The guest memory sampler backs off from 5 s
  up to 30 s while idle. Brief memory spikes between 30 s samples can be missed
  by the sampled peak, while kernel cumulative counters (PSI stalls, OOM kills,
  and major faults) remain preserved.
- **Guest memory return.** Once per boot, the shared pool asks Linux to release
  unused cached pages of the read-only Docker tools it used during startup.
  The verified in-memory copies of `runc` and `docker-init` stay available.
  The guest also compacts free memory after 30 seconds of quiet and checks
  for new activity every 60 seconds while idle.
- **Direct VM memory release.** A Direct VM returns memory that the guest frees
  to the Mac by default, as the shared pool does. To turn this off for one start,
  run `SMOLVM_BALLOON_RECLAIM=0 hack up`. The setting applies until that VM stops.

