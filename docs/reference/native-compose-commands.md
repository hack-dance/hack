# Experimental native configuration with Compose

A new disposable project can author a native project document and run a supported
workload directly through the Compose backend. The document is
`.hack/hack.config.json` with a top-level `schema_version` key, or
`.hack/hack.project.json`; a `hack.config.json` without `schema_version` stays a
legacy project. The compiler validates the native
configuration; Hack privately renders one backend document. No authored Compose
file or legacy `.hack/hack.config.json` is required. See the
[compiler contract](native-config-compiler.md) and
[supported translation](native-compose-renderer.md) before using this experimental
path. The read-only [import preview](native-config-import.md), the explicit
[legacy Compose adoption owner](native-compose-adoption.md) and the explicit native
backend [authored command slices](native-authored-commands.md) are separate owners
with their own contracts.

Run these commands with the current branch CLI and its matching bundled compiler:

```sh
HACK_RUNTIME_BACKEND=compose ./dist/hack --path /absolute/project up --detach
HACK_RUNTIME_BACKEND=compose ./dist/hack --path /absolute/project ps --json
HACK_RUNTIME_BACKEND=compose ./dist/hack --path /absolute/project open --json
HACK_RUNTIME_BACKEND=compose ./dist/hack --path /absolute/project logs --compose
HACK_RUNTIME_BACKEND=compose ./dist/hack --path /absolute/project exec app -- command arg
HACK_RUNTIME_BACKEND=compose ./dist/hack --path /absolute/project run app -- command arg
HACK_RUNTIME_BACKEND=compose ./dist/hack --path /absolute/project restart
HACK_RUNTIME_BACKEND=compose ./dist/hack --path /absolute/project down
```

Hack uses Compose when the backend is unset. On Apple Silicon, the native
preview's `hack-next` launcher selects native by default. Set `HACK_RUNTIME_BACKEND=compose`
to use these Compose commands there. For the supported commands with native
selected, see [authored native commands](native-authored-commands.md). Discovery chooses the authored family before legacy project
registration and runtime operations. Native and legacy files at the same root
conflict. Registered names select their exact registered root without ancestor
fallback.

## Execution and completion

These commands act on the whole project: `up` (in the foreground, or detached
with `--detach` or `--json`), `restart`, `run`, `down`, `ps`, `logs` (plain or
`--json`), and `exec`. A form or option this path does not support yet is
refused with one line that names it, for example `hack down: --timeout is
not supported for a native-format project on the Compose backend yet.`

`hack logs --json` writes the `hack.logs.v1` stream with the same records as a
Compose-format project, and `project` is the generated Compose project name.
Ctrl-C ends a follow without an `end` line. The opt-in MCP log tools read it when
the server runs in the project folder and no `projectName`, `repoRoot` or `path`
is given. See [Logs JSON stream](logs-json.md#native-format-projects-on-the-compose-backend).

Without `--json`, `hack up --detach` ends with the started line
(`<address>  up in 2.5s · compose`, or `no address` for a project with no route),
`hack restart` with the same line reading `restarted in`, and `hack down` with
`✓ services  stopped · 1.9s`. The stopped line adds `data retained` when the
project declares storage, and reads `nothing changed` when the project was
already stopped. A routed project's line also counts its routes as
warming, as a Compose-file project's does: the start checks that each route is
dispatched, not that the application answers.

Plain `hack up` runs three existing commands in one process and saves no state of
its own. It starts the project as `hack up --detach` does and prints the started
line, then follows the service logs as `hack logs --follow` does. Ctrl-C (or
SIGTERM) ends the log follower and runs the same stop as `hack down`: owned
containers and the network are removed, volumes are kept, and declared down hooks
run. It then prints the stopped line and exits 130 (143 after SIGTERM); a failed
stop returns the stop's own exit code instead. In an interactive terminal the log
follower holds the terminal's foreground, so Ctrl-C reaches the follower and not
`hack up` itself. `hack up` takes the follower's reported interrupt as the signal
and stops the project in the same way.

![Foreground up: starting, following logs, stopping](state-charts/native-compose-foreground-up.svg)

- A signal during startup cancels the start, exactly as it cancels
  `hack up --detach`. No stop runs.
- A second signal during the stop cancels the stop, exactly as it cancels
  `hack down`. Run `hack down` to finish it.
- If the logs end without a signal (every container exited, or the engine went
  away), `hack up` returns the follower's exit code and leaves the project as it
  is.
- A closed terminal or a killed `hack up` leaves the project running; `hack down`
  stops it.

A Compose-file project differs here: its foreground `hack up` stays attached to
`docker compose up`, and Ctrl-C leaves the containers stopped, keeps the network
and skips down hooks.

`--wait` belongs to a detached start. `hack up --wait` without `--detach` or
`--json` is a usage error on the Compose backend, with the same line for both
configuration formats: `On the Compose backend, --wait needs -d (or --json):
docker compose up --wait runs detached.` A detached start of a native-format
project always waits for its services and routes, as described below, so
`hack up --detach --wait` is accepted and behaves as `hack up --detach`.

Startup runs in two phases. Native image
builds use the image budget (`HACK_COMPOSE_IMAGE_TIMEOUT_MS`, default 30
minutes); container start, readiness and route verification then use the start
budget (`HACK_COMPOSE_STARTUP_TIMEOUT_MS`, default 90 seconds), which begins
only after builds end, so a long build never consumes it. Unlike the Compose
backend, pulls of `image:` services happen during Compose `up` in the start
phase and count against the start budget. A one-off `run` build keeps its
unbounded command budget. Storage preparation, enrollment and every storage
proof use the separate per-carrier storage budget
(`HACK_NATIVE_STORAGE_TIMEOUT_MS`, default 90 seconds); proofs in the build and
pre-spawn guards extend the current phase's deadline by their own elapsed time
instead of consuming it. That excluded time is capped per phase at 16 × the
storage budget or 1 hour, whichever is smaller: the deadline moves at most that
far, a guard proof that would start after the cap is refused before it runs, and
one that ends past it refuses the phase as `storage-budget`. Each phase thus ends
within its budget, plus the cap, plus at most one in-flight guard proof.

Builds run B + 2 guards for B builds: one before the cached tags are admitted,
one immediately before each builder spawn (after that build's last image read),
and one after the closing image reread. Each guard checks source freshness,
ownership with its storage proof, and the same Docker engine. Image reads are
read-only, so consecutive reads share one guard. Because the closing guard is
the last build step, routing and file arming follow a full guard with no image
read in between, and the Compose `up` or one-off `run` that follows still runs
its own full pre-spawn guard.
Compose owns dependency startup, restart, and exec
health checks. Hack checks the exact proposed generation: each service must be
running, healthy when it declares a health check, and each initializer job must
have exited successfully. An older healthy container does not satisfy a new
generation's readiness.

Each readiness scan uses the remaining start-phase budget in whole milliseconds,
capped at 60 seconds per scan. Until a timeout has been retried, each Docker
read gets at most half the time left in its scan, up to 15 seconds. This
leaves time to discard a partial scan and check ownership again if a read
stalls. If `container inspect` times out, the next scan reserves up to two
seconds (at most a third of the time left) on container inspections for one
final scan. An inspection that would finish inside that reserve times out
early. Hack then requires a fresh, complete proof, even if the previous
inspection would have finished by the original deadline. All scans share
that deadline. Hack starts Compose only once. Only an
owned, ready observation before the deadline can advance startup. The existing
post-deadline check for a transient restart endpoint can diagnose a topology
refusal and cannot report readiness.

Compiler-selected HTTP routes use the already running global Caddy proxy and the
external `hack-dev` network on the selected Docker engine. Only routed services
join that ingress. Hack verifies the exact engine, proxy and network before effects,
admits every selected hostname through private cooperative claims, and refuses
observed foreign Caddy site collisions. Startup also checks Caddy's active route
configuration against the ready generation's exact owned upstream addresses.
When Caddy's stored admin config omits a policy added by automatic HTTPS,
Hack also verifies a HEAD request for each selected HTTPS origin inside that
exact proxy, using Caddy's live local root and hostname verification. It discards
the response, follows no redirects, and rechecks dispatch and ownership afterward.
Listening on port 443 alone does not satisfy this check. See
[Caddy's automatic HTTPS contract](https://caddyserver.com/docs/automatic-https).
Rendering labels or receiving a successful Compose exit does not prove routing.
This path does not start or repair global services, change DNS, install trust, or
open a browser. When the first ingress read of a routed `up` or `restart` fails
because the `hack-dev` network or the global proxy's `caddy` container is missing,
or a proxy container is stopped, the command refuses with `E_GLOBAL_INFRA_DOWN`
naming `hack global install` (or `hack global up` for a stopped proxy) before any
hostname claim. Any other admission failure keeps its routing refusal. Arbitrary external Docker writers are outside the cooperative
claim boundary; fresh inventory checks detect observed collisions.

Each inventory check makes two passes. A pass lists every container on the engine
and inspects the site labels of all of them. Containers of other projects may be
created between the passes without effect. One that is removed between a list and
its inspect makes Docker fail the whole inspect; the pass then lists again and
inspects that new list, up to eight inspects for one pass. A pass is
complete only after one whole inspect of one list, so a foreign container that
claims a selected hostname and stays present is still read and refused. A failed
inspect while every listed container is still present refuses at once, and so does
an engine that loses a listed container during all eight inspects.

![The two-pass route inventory](../diagrams/native-route-inventory-read.svg)

`hack up` and `hack restart` make a routing check (the ingress binding, the proxy's
admin API and the inventory) between every two of their effects: before the
hostname claim, before the saved intent, at the entry of the workload step, before
the claim records that effects may follow, before Compose starts, after readiness,
and before the claim is completed and released. Two of these checks can directly
follow another routing check with only reads by the command in between. Those two
are not made a second time:

- The check before the claim records that effects may follow, when the project
  has no storage volume and no image build. The guard at the entry of the
  workload step is then the step before it and has made the same check.
- The routing part of the first finalization pass, when the command runs no
  after hook. The route transition check after readiness is then the step before it. It
  read the same ingress, and its inventory refuses everything this check refuses.
  The ownership read of the pass is still made.

With a storage volume, a build or an after hook, an effect runs before the check
in question, and the check is made. Every other routing check is always made.
Within one routing check, the read that selects the ingress binding is also the
opening read of the admin API check, which reads the binding again after the API
answered.

![Routing checks of up and restart](../diagrams/native-route-check-schedule.svg)

The global template uses the official `2.10.0-alpine` Caddy proxy variant, which
includes curl for bounded, read-only checks of its live localhost admin API. The
admin port is not published. An existing distroless proxy refuses this prerequisite
before project effects. Refresh its saved template with `hack global install` or
the guided `hack doctor --fix` repair, keeping `caddy_data`, then restart it.
`hack global up` alone starts the saved template and does not upgrade that file.
Native project startup never performs this global migration automatically.

For projects without routing, `run` can start a cold project's dependencies.
It gives the one-off container a
fresh name, verifies its generation, service, stopped state and exact exit code,
then removes that verified stopped ID without forcing removal. A real nonzero
command exit remains nonzero after verified completion. Failure to start or remove
the one-off leaves execution incomplete; absence alone does not prove completion.
The selected target's direct dependency conditions are checked as authored;
`service_started` does not acquire an extra health requirement.
For routed projects, `run` requires an already-ready current generation and
unchanged effective inputs. Run `up` first for a cold or stopped instance;
those routed runs refuse before hooks or engine operations. The target's
dependency conditions and every saved workload's readiness must hold.

The owned generation store privately publishes a one-off projection that removes
the target's Caddy routing label keys. Its environment, command, mounts,
dependencies and storage identities remain unchanged. Compose receives only this
verified immutable file and `--no-deps`, so the ready graph remains in place.
The adapter reopens completed hostname claims for read-only checks, verifies the
active routes before and after execution, and requires the retained containers'
IDs to remain unchanged. It also checks routing-key absence on the actual stopped
one-off before removing that exact owned ID. Claim drift, unexpected exposure,
container replacement or incomplete cleanup retain pending recovery state;
they do not trigger automatic replay. `down --recover` uses the original saved
generation and retains persistent data. The private projection remains available
for owned inspection and is never replayed.

The source tests exercise projection publication, tamper refusal, readonly claims,
literal delivery, exit status and recovery with substituted engine observations.
The maintained `native-config-routing` Docker fixture additionally observes a
running one-off with no routing keys, exact exit 17 and removal, unchanged main
and sibling container IDs and HTTPS markers, completed claims, retained data and
recovery from a deliberately blocked one-off removal. This fixture passed on an
Apple silicon macOS host with the current compiled CLI and its matching compiler. That
qualification is separate from unit tests and does not establish cold routed-run
support or whole-product parity.

Managed environment selection, native source and selected local configuration
are acquired together. Support preflight precedes private value delivery. Private
input fences are checked before engine effects and after value delivery. They
detect changes; they do not freeze arbitrary external filesystem edits. Generated
documents can contain decrypted values and remain in owned private files with
restricted permissions. They are never part of the public plan or JSON output.
Do not copy these documents into source control or attach them to diagnostics.

## Shared pool socket capacity

A fresh development pool started with a project share reserves space for 16
application bridge sockets and eight host-dependency sockets by default. The
combined limit is 32, subject to the pinned provider’s boot command-line
budget. Project shares also consume that budget. Project minimums take precedence over spare capacity,
and explicit exact counts are honored. Projects and branches share the available
slots in each direction. A new start can be refused if the live pool has too
few free slots. The default applies at pool creation; existing pool capacities
stay in effect.

Fresh pools use compact guest paths for project shares and sockets. Pools
created with the previous layout keep their recorded paths across stop,
restart, and recovery. An older runtime refuses a compact pool. Keep the
original home when its data is needed, or select a separate native home for
a fresh pool.

## Owned project networks

For an unchanged unrouted running instance, `up` reuses its saved generation only
when the full input revision, selected profiles and freshly prepared private
execution document match exactly. Build projects compare the same image-only
projection and retained literal build declarations that were saved. Compose,
owned image admission and readiness checks still run, as do authored
finite hooks. This avoids recreating healthy containers solely because of a new
generation label. Changed inputs, stopped instances and explicit `restart` retain
the new-generation path. Routed projects and file material remain outside this
reuse slice. A file-enabled `up` acquires a fresh private snapshot even when the
authored declarations are unchanged; file bytes may have changed independently
of the authored input revision. Its previous material retires only after the
owned replacement and final absence checks succeed.

The compiler's owned bridge declarations and workload attachment maps are lowered
without adding an outbound default attachment to an explicit selection. Custom
network names stay stable for an instance and differ between worktrees. Only
selected networks are allocated. Routing supplies its separately verified ingress
attachment to routed services.

Private saved route validation uses the same owned topology parser as generation
publication. Routed services retain their explicit owned attachments and aliases,
then add exactly the verified ingress without ingress aliases. Extra external
attachments, inconsistent owner/generation labels and malformed topology refuse
before saved mutation or route retirement. Runtime ownership still checks physical
IDs, policy and reciprocal membership separately.

Saved operations verify each owned bridge's exact engine ID, driver, internal
policy and members, and each container's configured attachments and DNS aliases.
Unknown attachments, foreign members or changes between inspection passes refuse.
An active topology must retain every old network and its policy; removing a network
or changing its internal policy requires an owned `down` before the next `up`.
Adding a network retains the old generation's verified topology until completion.

Custom-network `run` refuses before hooks or engine effects until one-off alias
behavior is separately qualified. Explicit `down --recover` can clean a receipt-bound
stopped container after an owned bridge disappeared, or a never-started created
container with empty endpoint metadata on a verified owned bridge. Neither case
relaxes running-container or ingress identity checks or grants deletion authority
over an unknown network. Runtime isolation remains a separate acceptance gate.

Saved `ps` and `logs` can observe these verified CREATED containers while startup
is pending. This read permission does not grant `exec`, readiness or ordinary
mutation authority. Substituting canonical service aliases for a temporary
replacement name requires its fully owned, receipt-selected predecessor in the
same scan. An unknown prefix cannot justify that substitution; an empty alias
set still requires the owned CREATED-container and bridge proofs. Changed
observations refuse.

## Finite host lifecycle hooks

Whole-project `up` and `restart` run `host.up.before` before engine startup, then
`host.up.after` after the exact workloads and routes are ready. Each phase runs in
authored order. A hook
uses either ordered `command.exec` arguments or explicit `command.shell` source
through `/bin/sh -c`. Its relative `cwd` anchors to the selected checkout. Standard
input and native authorization prompts remain attached to the terminal; with
`--json`, child output goes to stderr. Hook output and environment values are not
written to the ownership receipt.

The existing environment owner supplies each hook's selected host baseline and
the compiler's effective bindings. `env_target` can select the default host or a
declared workload's host view. Managed references read that immutable baseline;
literal overrides, empty defaults and explicit unset destinations retain their
meaning. HTTP/HTTPS external endpoint bindings are supported. Other endpoint
owners remain refused. `run` currently refuses projects with any nonempty lifecycle
hooks instead of assigning new lifecycle semantics to a one-off command.

Each hook phase has a separate budget equal to `HACK_COMPOSE_STARTUP_TIMEOUT_MS`;
Compose startup and final route verification each receive their own bounded
budget. A nonzero hook exits with its status and prevents later hooks. A before
failure prevents engine startup. An after failure leaves startup pending without
reporting ready; an owned engine can be stopped with saved `down --recover`.
Text output for `up` and `restart` prints that command with the selection the user
typed. It skips authored down hooks (see below), so their cleanup does not run.
If the first start is still pending and no hook has an unknown outcome, plain
`down` and `exec` report `E_RECOVERY_REQUIRED`. In JSON, `down` includes
`detail.reason: "pending_operation"` and the operation name. Check the original
Docker engine and the same project and branch with `hack ps --json`. An empty
service list can still leave private file helpers to retire. Use
`hack down --recover` to stop that instance before retrying the start.
Cancellation and timeout forward signals to the owned process group. Completion
requires the group to be absent; a hook that leaves descendants is uncertain.

Before hooks can prepare managed environment files or local endpoint bindings. Hack
reacquires source, local, routing and environment inputs after the sequence and
before private generation publication. A changed project name, source contract,
worktree policy, selected profiles or hook sequence refuses startup rather than
silently skipping newly authored hooks.

After hooks cannot rebind a running generation. Before committing readiness, Hack
reacquires and checks the same source, local, routing and environment inputs,
rechecks actual workload readiness, and verifies routes with a fresh bounded
deadline. A changed input, stopped service or failed health check keeps the engine
operation pending. The generation becomes ready only after those checks pass.

Before spawning, Hack synchronizes a private hook intent under the same instance
mutation lock used for engine effects. An interrupted or unverified hook retains
that intent and blocks `up`, `restart` and `run` without replay. Saved `ps --json`
reports `beforeHooksPending` for every phase and `hostHookPhase` as `before`,
`after`, `down.before`, `down.after`, or null, even if no engine generation was created. Older token-only
receipts remain uncertain before intents. An after intent also binds its exact
pending startup operation and generation. Saved
`down` can stop a retained engine generation but reports incomplete cleanup while
hook intent remains. `down --recover` can recover a verified dead CLI mutation
owner; it cannot prove hook process ownership, clear hook uncertainty or rerun a
hook. Explicit recovery for interrupted hooks remains a later lifecycle slice.
An uncertain hook also prevents routing claim retirement after an owned stop.
It also prevents private file retirement. Image-only file configs/secrets use
symbolic planning before hooks, then acquire and stage selected bytes only after
known before-hook completion. Private material arms durably before Compose; known
child reaping is separate from workload readiness. Saved stop and replacement
retire exact old snapshots before committing the generation receipt, after fresh
owned-container and global snapshot-mount absence on the saved engine. Failure
retains the exact pending generation, even if material already retired before a
later engine or ownership check failed. `down --recover` skips source/decryption
but cannot clear unknown hooks or an armed file journal without original-attempt
child reaping. File one-off `run`, writable/custom ownership grants and authored
build/file combinations remain refused. See [file inputs](native-config-files.md).
Normal `down` runs `host.down.before` before stopping the owned engine and
`host.down.after` only after fresh exact container, network and proxy dispatch
absence. Hostname claims remain held through after hooks. A hook failure returns
its exit status and leaves stop pending; a before failure runs no engine mutation.
Private target values for both phases are captured under the instance lock before
any hook journal or spawn. Each phase receives its own finite budget.

The private saved generation binds down hooks to its immutable source revision,
profiles, effective overlay (including no overlay) and original explicit overlay
selection. Normal hook-enabled down rechecks source, local, routing and managed
environment freshness before engine effects and final claim retirement. Managed
values are captured from the current environment for each new down invocation;
they are not frozen to the earlier up invocation. Changes during that acquisition
or between its hook phases prevent teardown/finalization as appropriate. Hooks
cannot rebind that generation. Any pre-existing pending operation or unknown hook
intent refuses normal hook-enabled down before private value acquisition. Changed
or malformed inputs require explicit recovery. Generations saved without this
binding retain saved-only stop semantics; newly authored hooks cannot attach to an
already-running old generation. Completed stopped generations do not replay hooks.

`down --recover` skips authored down hooks, compiler/source parsing and private
value acquisition. A successful hook-enabled engine recovery reports
`hostHooksSkipped: true`; it does not report skipped or previously failed hooks as
successful. A known finite nonzero with proven group absence clears only its exact
hook intent, so later explicit engine recovery can retire claims after fresh absence.
Unknown completion preserves host intent, pending generation and claims even after
owned engine stop, and still reports incomplete. Persistent host processes and
explicit uncertain-hook recovery remain unsupported. `restart` retains its current
up/recreate contract; down hooks run on explicit `down`.

## Saved operations and recovery

For a native-format project on Compose, Hack records private fingerprints of
the selected Docker connection and daemon when it records the first operation.
This also applies to projects without routes, private files or persistent data.
Hack resolves relative Docker client settings from the project checkout.
Changing contexts or replacing the daemon behind the same socket can leave the
original workload running, even when the new daemon lists no containers.

If the Docker CLI and socket report different daemons, check the selected
Docker context and socket before starting. For a saved project that reports
`compose_engine_changed`, restore the original Docker context, client
configuration and daemon. For `compose_engine_unverified`,
first check that Docker can report its daemon ID. Then run `hack ps --json`
for the same project and branch. If a start is pending, use
`hack down --recover` on that daemon before trying to start again. A lost
reply after launch does not prove that the launch failed.

Once Hack records a pending operation, a failed identity check leaves the
outcome uncertain. Under `native_compose_effect_refusal`, `engine-changed`
means the daemon or client changed, `engine-unverified` means Hack could
not verify it and `probe-timeout` means a Docker read ran out of time.
Check the saved operation on the original daemon before recovery.

For older projects, Hack can use an existing daemon ID, a live container from
the saved generation or a retained volume with its recorded creation time.
If Hack cannot identify the daemon, it reports `compose_engine_unknown`.
The JSON error includes the saved pending operation, whether a current
generation exists and whether a host hook is pending. It makes no claim
about which services are running. Restore the original daemon and project
resources before retrying.

An older start may have created no resources. In that case, independently
verify which daemon received the original command. Only if you can verify it,
use the Hack version that wrote the older receipt on that daemon. Check
`hack ps --json` for the same project and branch. Use `hack down --recover`
for a pending start or `hack down` for an active generation. Confirm the
stop before upgrading again. If you cannot verify the original daemon,
leave the receipt intact. An older client cannot recover a version `4`
receipt.

After a confirmed stop you can change Docker daemons or contexts if the
saved project has no storage declarations, retained data, private file
material, ingress binding or pending work. A status check leaves the
receipt unchanged. The next operation records the new selection.

`compose_engine_timeout` means the identity check ran out of time. Check
`hack ps --json` on the original daemon before retrying. Each identity
read has a five-second limit. Before dispatch it also respects the
remaining phase budget. Readiness must be observed within the startup
budget. After a readiness or stop observation, the identity checks to
confirm it and save the result share a separate five seconds of Docker
inspection time. User hooks and file retirement use their own budgets.

Hack checks the selection and daemon before dispatch and before recording
completion. These checks cannot detect a switch away and back entirely between
two observations.

`open --json` returns the saved compiler-selected origin without launching a
browser, recompiling authored input, decrypting environment values, or observing
Docker. `open` without `--json` explicitly opens that same origin in the browser.
The default honors the saved OAuth alias and open preference; `--prefer dev|alias|auto`
and named declared routes select only origins present in the saved routing report.
`--branch` selects its exact saved instance. Missing or malformed saved routing,
pending effects, arbitrary URL targets and logs targets refuse. A stopped instance
may still return its saved origin; this does not assert application reachability.

An `open` preference without a `routes` section does not create a route.
The Compose backend can start this file without the global proxy. If the
instance previously owned a route, the usual retirement checks still apply.
For a start with no HTTP route, `open --json` returns
`E_NATIVE_PROJECT_UNSUPPORTED` with `error.detail.reason` set to
`no_http_route`. Add a route under `routes.http` and start the instance
again to save an address.

If this checkout or branch has no Compose store or has a settled store
without a saved start, `open --json` returns `E_CONFIG_INVALID` with `error.detail.reason` set to `not_started`.
The command suggests a start on the same backend. It does not run the
compiler or start services. A damaged store or an operation still in
progress needs its own recovery and never gets this reason.

`ps`, `logs`, `exec`, and `down` use the retained generation. They do not reparse
authored contents or decrypt the current environment. Profile and overlay changes
require `up` or `restart`; an existing `run` also refuses inputs that differ from
its retained generation. Saved operations hold a lease and check engine ownership
before acting. Process cancellation forwards signals to the owned host Compose
attachment and releases its lease after that child is reaped. This does not prove
that a guest `exec` process stopped: direct host SIGINT can detach the client while
the command continues inside its container. PTY Ctrl-C travels through the terminal
attachment and has different guest signal behavior. These paths follow Compose's
[exec attachment contract](https://docs.docker.com/reference/cli/docker/compose/exec/).
Hack does not kill a guessed guest PID or automatically stop the application on
client cancellation. Explicit owned `down` stops the containing instance while
retaining persistent data.

When the instance has enrolled persistent storage, saved `exec` proves that
storage before and after the guest command. The opening proof may reuse the
proof that command storage preparation just made under the same lease; the
closing proof after the command always runs fresh. Each proof has its own
`HACK_NATIVE_STORAGE_TIMEOUT_MS` carrier budget. The closing proof is
fail-closed: if it refuses (including a storage probe timeout, reported as
`E_COMPOSE_FAILED` with a `storage-*` stage), `exec` fails with that refusal even
though the guest command already ran and printed its output, and the command's
exit code is not reported. A storage result that cannot be proven after the
command must not look like a clean exec. The refusal keeps ownership and saved
state unchanged, and the next admission proves storage again. Retrying `exec`
runs the guest command again, so check its effects first when it is not
idempotent. A cancelled `exec` keeps its known exit code and starts no closing
proof.

`ps.pending` describes journaled engine mutations, not guest exec sessions. A
cancelled `exec` can therefore have no pending engine operation even when its guest
completion is unknown. An interrupted `run` retains its exact one-off and pending
operation when cancelled ownership checks cannot prove completion; use explicit
`down --recover` instead of retrying the command.

Generation identity is distinct from persistent worktree storage identity.
`down` removes owned containers and networks while retaining persistent volumes.
The following `up` can reuse that data. Ownership checks refuse foreign resources,
including a matching Compose project or resource name with another owner token.

### Removing the project's data

`hack down --remove-data` stops the instance with the same owned stop as `hack down`
and then deletes its data volumes. It uses the same confirmation as the native
backend: it asks in a terminal (the default answer is no), `--yes` skips the
question, and `--json` without `--yes` is refused before anything runs. A run
that cannot ask refuses and says to add `--yes`. A declined question stops and
removes nothing. `--branch` selects a branch instance; the base instance and
other branches keep their data. `--recover` cannot be combined with it.

Only the volumes the instance's saved state records are removed, and only after
the stop is confirmed. Before the first removal Hack checks every one of them:
its owner labels, its storage key and its creation time must match the saved
record, and no container may use it. If any check fails, nothing is removed. A
volume with a similar name, or with this project's labels but another owner, is
never touched. Each volume is checked again just before `docker volume rm` (no
force), and its saved record is dropped only after the engine removes it. When
every volume is gone the instance starts over: the next `up` creates new, empty
volumes.

```sh
hack down --remove-data --yes --json
```

On success the JSON `data` is `{status: "stopped", composeProject,
dataRetained: false, removedVolumes: [...], absentVolumes: [...]}`. An instance
that was never started here returns `status: "not_started"`, `composeProject:
null` and empty lists, and changes nothing. If the stop cannot be confirmed (a
failed down hook, an engine error), the command fails with the stop's own error
and says that `--remove-data` removed nothing. If a removal fails part-way, the
error is `E_COMPOSE_FAILED` and its `detail` lists `removedVolumes`,
`keptVolumes` and `uncertainVolumes`; run `hack down --remove-data` again to
finish. A check that refuses keeps every volume and saved record, so `hack up`
still works.

When `docker volume rm` fails or is cancelled, Hack checks the volume again
with a fresh, bounded request on the original daemon. A volume that is gone
counts as removed. If the daemon changes or the result cannot be verified,
Hack lists the volume under `uncertainVolumes` and keeps its saved record,
even if Docker reported success. Restore the original daemon before retrying.
Before stopping the project, a `down --remove-data` retry drops the saved
record of any volume the engine no longer lists (`absentVolumes`). An ordinary stop refuses
when a recorded volume is missing. This also recovers a run that died after
Docker removed a volume but before Hack saved the updated record. Dropping a
record removes no data, and it happens only on a stopped instance with no
pending operation.

Hack saves the record without a volume before it deletes that volume's private
storage-witness directory. A run that stops between the two leaves only an
unrecorded directory, which the next `down --remove-data` deletes before it
removes anything. If a run is interrupted, run `hack down --remove-data` again
before the next `hack up`.

![down --remove-data: asking, stopping, checking, removing](state-charts/native-compose-down-remove-data.svg)

The TLA+ model
[native-compose-remove-data](../../tests/models/tla/README.md#removing-a-native-format-projects-data-on-compose)
checks the ordering above.

An interrupted or uncertain operation retains its intent. Inspect it with saved
`ps` or `logs`; then explicitly request owned stop recovery:

```sh
HACK_RUNTIME_BACKEND=compose ./dist/hack --path /absolute/project down --recover
```

This can recover a verified same-boot dead mutation owner and stop the retained
pending generation. It does not kill a live writer, steal unknown locks, remove
volumes, prune old generations, or replay a start. Unverified ownership refuses.

Routing references, ingress identity and route proof targets live only in the
private generated document's `x-hack-native-routing` extension. Saved `ps`, `logs`
and `exec` remain usable if the proxy is unavailable. `down` stops owned containers
first, then releases hostname claims only after fresh container absence and exact
proxy route absence. Proxy loss returns a retained-claims diagnostic after the stop.
Replacing or removing routing admits the union of old and new hostnames and removes
owned orphan containers before retiring obsolete claims. Persistent volumes remain.

An uncertain route effect retains its claims and blocks restart and hostname
handoff. `down --recover` may retire those claims using their exact saved references,
fresh absence of all owned containers and routes, and the same verified ingress.
It records a terminal stopped attempt and never completes the interrupted start.
Missing ingress or failed proof keeps the generation pending for another explicit
stop recovery. Unknown host-hook completion still blocks claim retirement and keeps
its hook intent and recovery generation. A pre-effect failure rolls back only claims
newly acquired by that live preparation.

Startup writes pending engine intent before spawning. After the child is reaped,
Hack verifies workload and active-route readiness, then checks the owned generation
and pending intent again. Route claims complete inside a finalizer before the
generation's completed receipt is written. Hack rechecks the generation, engine
ownership and pending intent after the finalizer. A finalizer failure retains pending
engine uncertainty and prevents a ready report. The two private stores do not have
an atomic commit: a crash after claim completion but before receipt publication
still leaves the pending generation for explicit owned stop recovery. Fresh absence
proof remains required before any remaining hostname claims can be released.
Stop likewise retires claims before committing its completed generation receipt,
then rechecks generation, ownership and pending intent. A crash after retirement
leaves the pending generation; retry proves absence again and preserves any later
foreign claim. A receipt already lost by an older version cannot be reconstructed
from orphan generation files by this recovery path.

A readiness read timeout that leaves engine intent pending reports
`E_RECOVERY_REQUIRED`, with `compose-readiness` and `probe-timeout` under
`error.detail.native_compose_effect_refusal` in JSON. When a Docker read stalls,
`read` names the command (for example, `container inspect`), `duration_ms` measures
the read through its timeout, and `remaining_ms` is the time left in the start
budget at that instant. `attempt` starts at 0 and increases with each new scan
after a timeout. It reaches 2 only after two consecutive `container inspect`
timeouts. Inspect reads include `target_count` and the first eight `targets` as 12-character Docker
IDs or SHA-256 prefixes of volume names. You can match a known volume name by
hashing it and comparing the prefix. Each timeout that triggered a retry writes the same fields to
stderr even when startup succeeds. Inspect with
`hack ps --json` or run `hack down --recover` before trying another start.
When Docker responds and workloads remain unready through the deadline,
startup reports `E_STARTUP_INCOMPLETE`. A standalone ownership read timeout
reports `E_COMPOSE_FAILED`.

An owned initializer from the proposed generation that exits nonzero with
restart disabled makes startup incomplete as soon as Hack verifies the exit.
The generation remains pending for explicit recovery.

Storage startup diagnostics retain the first closed owner boundary through witness
error normalization. The stage distinguishes selection, cold absence, dependency,
expectation admission/write, journal, enrollment read, provision, root discovery,
seed, verification, closing root proof, completion write and publication. Carrier
transport additionally distinguishes target, create, policy, start, response and
cleanup; policy reasons identify shape, command, labels, host policy, mount
cardinality, program/storage mounts and policy stability. A re-inspected carrier
whose creation time, policy or stopped state changed reports
`helper-policy-stability`, and a saved material binding that changed during a
carrier step, or before a verification's deferred evidence retirement, reports
`private-state`, as does an original command owner vetoed before that
retirement. A policy or state refusal keeps its reason even when it is
caught after the carrier's deadline. A timeout,
budget or otherwise unclassified refusal that finds its carrier's storage budget
exhausted, and not cancelled, reports `storage-budget`, which names
`HACK_NATIVE_STORAGE_TIMEOUT_MS`; an image or start phase
that spends its whole-phase storage cap reports the same reason at
`guard-storage`. A storage holder read that other containers or volumes on the
engine interrupted on every one of its bounded attempts reports
`engine-inventory-changed`, also past the deadline; see
[the holder read](native-compose-storage-xattr-carrier.md#holder-read-on-a-busy-engine).
Unknown errors
remain `unclassified`. Diagnostics contain no paths, resource names, helper replies,
error messages or causes. They add no observation, retry, repair or cleanup and
do not change pending-state, deadline or effect admission rules. A stage names
the first captured boundary; it does not establish the cause of older failures
that did not retain that boundary.

## Remaining coverage

This slice explicitly refuses partial-service startup, non-plain
logs, pruning options, persistent host
processes, browser opening, route
bindings, typed host/gateway endpoints, TCP endpoint derivation, and HTTP/TCP
readiness. It preserves ordinary project DNS and outbound networking and adds no
CPU, memory or PID limits. The renderer documents the remaining field refusals.

The Docker end-to-end scenario uses a compiled CLI, a real web/database/initializer
fixture, synthetic encrypted values, dollar-bearing literals, named one-off exits,
retained SQL data and foreign-owner controls. Run it in isolation:

```sh
bun run build:config-compiler
bun run build
HACK_E2E_CLI_BIN=./dist/hack HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 \
  bun tests/e2e/run.ts --only=native-config-compose
```

The smaller `native-format-compose-backend` scenario uses the same prerequisites
and a cached `oven/bun:1.4.4-slim` image. It checks only the base case: a project
authored only in the native format reaches `ready` with `up`, reports its service
running with `ps`, stops with `down`, and gains no Compose or legacy config file.
It then repeats `up --detach`, `restart` and `down` without `--json` and expects
each closing line.
`native-format-compose-foreground` starts the same kind of project with plain
`hack up`, waits for the started line and a followed log line, sends one
interrupt to the CLI's process group, and expects exit 130, the stopped line and
no owned container or network. It then runs the same command as the foreground
job of a real pseudo-terminal, types Ctrl-C there and expects the same result.

Container checks do not establish normal browser routing, native trust, host
lifecycle recovery, persistent host ownership, or interactive TTY acceptance.
Those are qualified separately.

The registered `native-config-down-hooks` Docker scenario requires the current
compiled CLI and a cached exact Bun image. It checks finite before/after order and
managed host isolation around production ownership probes, exit 17 with pending
stop, malformed-source/env recovery with skipped hooks, and the same owned volume
with a preserved data counter across stops. Final cleanup removes only that
freshly verified isolated fixture volume. PTY, cancellation, timeout, orphan
completion and routed claim retirement require their separate lifecycle controls.
