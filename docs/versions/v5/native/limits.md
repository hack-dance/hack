# What works and known limits

## Commands on native

See the [native command table](https://github.com/hack-dance/hack/blob/next/docs/native/limits.md#commands-on-native)
for supported commands and refusal codes. `hack config adopt` requires Compose
even with `--dry-run`. On native it refuses with `E_NATIVE_PROJECT_UNSUPPORTED`.

## Compose features that stay on Compose

See the [Compose feature limits](https://github.com/hack-dance/hack/blob/next/docs/native/limits.md#compose-features-that-stay-on-compose)
in the full table for the Compose capabilities that remain unavailable on native.

## Other limits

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
16 GiB. When a new archive would exceed either limit, Hack evicts the least
recently used archives until it fits. Recorded runs, retained graphs and active
loads keep their archives. If they leave too little room, Hack reports
`image_archive_cache_budget` with the new archive size and the number of bytes
in use. Images already loaded in the pool stay loaded.

## Native startup limits

The direct `hack-vmm stack up` and `hack-vmm stack restart` paths launch services
in topological dependency waves: independent siblings in the same wave start together,
and dependent waves wait until every readiness check in earlier waves passes. Each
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
operation. These rules apply to the direct stack runner; the default project startup
path has its own readiness checks.

On `next`, a direct stack started with `hack-vmm stack up --manifest -`
reads its configuration from stdin. Hack keeps the shutdown order and
stop signals on disk and leaves service environments out of that record.
Use `stack restart --manifest-stdin` to supply the configuration again.
A change to a command, mount or disk requires a new start. File-based
stacks can still restart from their saved manifest.

On `next`, if a service behind a direct stack port rejects an upload early,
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
- **Guest memory return.** After its initial post-startup reclaim, the guest
  memory-return loop continues watching for quiet periods (60 s idle watch,
  90 s quiet window) and can compact and return free guest memory repeatedly
  while the pool stays idle.

