# Hack runtime core

The opt-in `native-config-plan` feature exposes `project::native::compile`, an
experimental, pure adapter from the native configuration compiler's metadata
planning request to dependency IR and ephemeral
workload inputs. It calls the compiler in-process and performs no filesystem,
provider, image acquisition or receipt effects. This feature's compiler path
dependency requires the repository's pinned Rust 1.97.1. The default runtime
package declares Rust 1.88 as its minimum, the minimum of its `sha2` release; enabling the
adapter requires Rust 1.97.1.

The adapter accepts at most 32 selected pinned-image services/jobs, exec readiness,
explicit exec/shell commands, entrypoint clearing, init, exact shutdown intent and
working directories. Jobs require successful completion; services with readiness
require health, and other services require startup. Workload names, including dots,
remain exact. Omitted process fields preserve image/backend defaults. One project-relative
read-only live source bind per workload is supported through an already-approved
pool share. Other source acquisition and worktree declarations and local resolution
remain intent only.
An explicit entrypoint requires an authored command, matching the bounded NC03
renderer; image CMD inheritance under an entrypoint override remains unqualified.

The compiler owns profiles and environment policy. Caller-selected private values
must match its active managed source keys exactly, after unset/profile selection.
The adapter remaps those values into a separate destination-keyed map. Public
literals/defaults remain separate; private values never affect portable identities.
Outputs deliberately lack `Debug` and `Serialize`. Encoded private values are
bounded to 32 KiB and 256 destination keys per workload; process argv is bounded
to 4096 arguments and 64 KiB. Persistent worktree storage mounts are a separate
receipt-v4 path described below. Build/acquisition policy, source/file mounts, routing,
endpoints, standalone host effects, HTTP/TCP readiness and automatic restart explicitly refuse.

`project::native::review_route` lowers the one route shape the native graph will
publish first into the Compose-format `RoutingPlan` (hostnames and port): exactly one
`routes.http` entry on the project hostname, to a plain-HTTP port of a selected
service, on an HTTPS origin with the default port. More than one route, another
hostname, any alias (including the one derived from `oauth`), `open`, a branch
instance and an HTTPS upstream refuse with `native_graph_subset`. It is intent only:
`compile` and `review` still refuse every project that sets `routes`.

Only a publishing owner admits that route. A native graph source with
`"publish_route": true` (ordinary sources only, never with frontend hooks) makes
`graph native plan` review it and `graph native serve` own it: the routed service's
resource carries the `RoutingPlan` in the native journal, and after the run is ready the
owner reserves a bridge slot, starts the guest relay, launches the same
`graph publish-bridge` child a Compose-format owner launches and waits until the host
publication is observed. It reports ready only then. The run's cleanup retires the
publication, the relay and the slot before any container stops, for the owner and for the
dead-owner recovery alike. A publisher that exits under a ready run stops the run with
`native_graph_route_lost`. The publisher runs in a session of its own, so the
recovery after a killed owner, which first proves that owner's session and group empty,
is not refused by the publisher its own cleanup is about to stop. `graph bridges --run-id` reads a native run through its own
journal. The route is admitted while the service meets its own readiness (started, or its
exec readiness healthy); there is no separate HTTP route probe yet. A killed publisher
is noticed in about ten seconds. The ownerless `graph native run` refuses a publishing
source with `native_graph_route_owner`. The checked model is
`tests/models/tla/native-route-publication`
([chart](../../docs/reference/state-charts/native-route-publication.svg)).

`hack up` sets `publish_route` for a native-format project whose routes are that one
shape, when native HTTPS is configured and the project has no frontend hooks; every
other routed project still refuses. The source also carries the frontend's
`"global_domain"` (the machine's `default_domain`), so the runtime's review resolves
the same hostname the frontend reviewed. After the owner reports ready, the frontend
takes the shared HTTPS lease for the run, waits until the host answers through it, and
only then reports the project ready; it releases the lease after the run is proven
removed. The lease identity is recorded beside the run record before the request is
sent, so `hack down` releases the lease of a frontend that was killed. A frontend whose
release is refused stops the run as usual and keeps only that record; the next `hack up`
of that project instance releases the recorded lease before it starts, and refuses if it
still cannot; `hack down` with nothing else retained releases it too. A lease of an
owner that was retired after it exited is normally verified on the lease's own boot;
once that boot has ended, a native-format run is verified on the current boot instead
(its journal of the ended boot is `removed` and nothing of it is left), and
`graph bridges` answers for such a run. A release the shared owner already acknowledged is final for these callers.
A removed run stays readable as native-format after its journal moves to the bounded
history (`graph inspect` still answers `graph_native_run`, and the bridge fence reads it
with no endpoint); the history does not evict a removed run's journal while a shared HTTPS
lease naming that run is unsettled (the live owner keeps it, or it was archived with an
earlier boot's owner and has no record of its own yet), so a refused release can be
retried however many other runs come and go. A settlement the runtime recorded in such
an archive is final for these callers, so a retry after a lost reply needs no journal. When the pool boot ended under the run, the release archives the earlier
boot's shared HTTPS owner; `runtime archive-previous-boot-shared-https` proves a
native-format run from its own journal (`removed` on the ended boot, owner unpublished,
no resource, bridge slot or hostname publication left). The shared HTTPS
owner verifies a native-format run through `graph native inspect`: Compose-format
`graph inspect` answers `graph_native_run` for such a run id. The checked model is
`tests/models/tla/native-route-lease`
([chart](../../docs/reference/state-charts/native-route-lease.svg)).

`project::native::review` validates the same subset without acquiring private values.
Its hash-only identity includes the authored semantic hash, local-resolution hash,
selected profiles and a separate versioned environment-policy hash. That policy hash
comes from the compiler's selected directives and resolved public bindings, including
managed source keys/scopes and typed endpoints; private values never enter it. Endpoint
execution still refuses. Compilation returns the same identity so a future native
admission boundary can compare fresh inputs with the reviewed selection.

`provider::native_input` adds a separate versioned native preparation boundary. Its
review binds compiler identity to the explicit project/branch namespace and attempt
ID. Preparation recompiles before comparing that review, keeps private values in the
existing bounded `PendingEnvironment` delivery handles, and retains one ingress
deadline of at most 300 seconds. It never stages a guest or renews credentials.

Hash-only v2 preparation artifacts live under
`run/native-inputs/<namespace>/<run>/input.json`. They are private, bounded to 8 KiB,
published once with synchronized state helpers and limited to 64 retained attempts
per namespace under an operation lock. A missing/unsafe/aliased/oversized/interrupted
artifact, unknown or duplicate fields, wrong kind/version or stale review refuses;
no artifact is repaired, overwritten or treated as provider ownership. Reads are
nonblocking and cannot reacquire private values. Compose v1 graph receipts, enrollment
and frontend run mappings keep their existing paths and byte contracts.

A future native execution consumer must verify the selected authored input and
namespace, image/source/provider admission and effect-time deadline, integrate active
native runs into common capacity/inventory, and implement tagged native ownership and
recovery. These preparation artifacts carry no resource ownership or replay authority.

`provider::graph::native::configuration` lowers freshly prepared native input
into public container configuration using the existing bounded container isolation.
It preserves exact process/exec-readiness values and compiler job/dependency goals,
requires immutable image IDs and the default source root, and adds distinct native
input labels and resource names. With omitted topology, one ordinary outbound
project bridge supplies exact service/job DNS aliases, including dotted names,
through the shared network lowerer.
Omitted image process/environment defaults remain
omitted; managed values remain in separate pending handles. Whole-second shutdown
grace up to 30 seconds is represented exactly; fractional seconds refuse. This pure
lowerer retains logical storage mount intent without fabricating provider volume IDs.
Explicit native topology currently admits two owned bridges, one internal and
one outbound, with
compiler-selected per-workload attachments and DNS aliases. External/default/
ingress attachments and source/storage intersections refuse.
It checks owner shape and deadline, never real guest ownership, image presence,
combined capacity, private staging or engine effects.

The explicit native consumer additionally admits at most one compiler-normalized
read-only project source bind per selected workload. The authored source mode is
`host-mounted` with root `.`: content changes remain live, including atomic edits
of descendants inside a selected directory. A selected regular file may change
in place; replacing that file itself changes the selected identity and refuses.
Writable source binds and custom source roots remain unsupported. Source-bearing
projects cannot combine live source with persistent storage. The separate storage
candidate requires an explicitly pinned guest witness tool before provider admission.
This does not create an immutable snapshot or publish a new source revision.

Source consumption requires the provider pool to already contain the exact
explicitly approved unfiltered project share. The consumer never approves that
whole-tree writable share, changes pool mounts or enrolls a project implicitly.
A pool's share set holds its primary root plus up to seven additional roots; a
graph selects only the share whose root equals its reviewed source. The set
changes only through the journaled stopped-pool `runtime project-share add|remove`
update (`provider::share_update`, modeled by `tests/models/tla/multi-root-share`).
Individual workload binds are read-only and `rprivate`. Selection pins the source
root, every selected path and its ancestors by device, inode, type, UID and full
mode; aliases, hardlinked selected files and permission changes refuse. Startup
and active observations recheck those host paths, the existing provider share,
virtiofs mapping and configured/runtime bind around engine work. Host editors are
not locked: these are bounded replacement checks, not an atomic host filesystem
fence. Descendant edits under a selected directory follow the approved live-share
policy; its whole tree can include local configuration.

Source-bearing native graph receipts use a closed v3 source binding; image-only
v2 receipts keep their prior fields and serialization. This graph v3 is separate
from the foreground publication-owner v3 and does not change the v2 ready/control
envelopes. Retained inspection/startup cannot recapture or adopt a new selected
path. Exact owned cleanup continues after the host source is moved or deleted:
it verifies the original provider share and read-only container bind, stops and
removes only the original resource inventory, and never deletes host source data.
Dead-owner recovery of source-bearing graph v3 remains outside this increment;
the separately qualified image-only recovery admission must refuse that version.

The maintained macOS ignored control
`native::runtime::tests::live_source::approved_live_source_preserves_host_edits_and_cleanup_after_selected_source_moves`
requires a caller-created synthetic `live-fixture/project` and isolated sibling
`native-home`. Prepare its provider through the existing explicit development
`--project-share PROJECT --unfiltered-source` contract, then load a pinned Linux
ARM64 Bun image. The fixture verifies a run-bound private inode/mode manifest and
exclusively claims the invocation before graph effects; it does not enroll shares.
Set `HACK_NATIVE_SOURCE_TEST_FIXTURE`, `HACK_NATIVE_SOURCE_TEST_PROJECT`,
`HACK_LOCAL_TEST_ROOT`, `HACK_LOCAL_TEST_IMAGE` and a fresh 32-character hex
`HACK_NATIVE_SOURCE_TEST_RUN`. Source files are public synthetic data under private
ancestors. The control requires live HTTP reads after host edits and atomic
descendant replacement, an `EROFS` container-write refusal, source-withdrawal
inspection refusal and normal exact cleanup preserving host data. It publishes
no host ports. Compile the exact test before the caller's 300-second watchdog;
uncertain failures retain the graph/pool for inspection and never replay cleanup.
Its filesystem admission controls run without a provider. This does not qualify
whole frontend parity, dead-owner recovery or performance.

`provider::graph::native::selection` selects only the exact absolute native project
root and reads bounded, stable regular `.hack/hack.project.json` and optional
`.hack/hack.local.json` files. It forwards raw authored text and owner-supplied
environment metadata through the typed compiler request; it does not parse authored
policy, decrypt values, search ancestors or fall back to Compose. Selection binds
the candidate's real project/branch namespace, preserves the ingress deadline, and
rechecks file/directory identities, content, absent local input and legacy conflicts
before and after private preparation. Linked-worktree local inheritance explicitly
refuses until its primary-worktree verification is qualified; opted-out inheritance
preserves the owning compiler's checkout-local semantics. This is read-only input
selection and private preparation, with no durable enrollment or runtime ownership.

`provider::graph::native::run` is an explicit library consumer for pinned images
with optional preapproved read-only live source; persistent-storage intent remains
a separate, inactive path. It retains the development guest mutation lease, requires an
admitted Internet or explicitly restricted outbound pool, verifies existing immutable
images and shared graph/allocation capacity, and reserves a distinct
`native-graph-runtime` journal in `run/native-graphs` before effects (v2 for
implicit-bridge image-only graphs, v3 for source-bearing graphs, and v5 for the
image-only two-bridge subset; the separate inactive storage contract uses v4).
Create/start
intent is durable and never replayed or adopted. Network create intent precedes the
first network effect; each immutable bridge ID, labels, driver and internal policy
is verified before container work. Containers bind all selected bridge IDs and
service/extra aliases; running endpoints must match each owned bridge membership.
The same authored selection and
ingress deadline are checked before staging, creates, starts and observations.
Omitted shutdown grace uses a bounded ten-second runtime default. Optional private
delivery uses the existing static launcher and tmpfs through separate v2
`native-environment-allocation` records in `run/native-environment-leases`, binding
namespace, native review, run, workload and container without persisting values.

Native `inspect` and `cleanup` require the original guest incarnation and boot,
exact resource labels, immutable IDs, names and images. Foreign network members or
changed network policy refuse before cleanup effects. Cleanup preflights every
stop, retains terminal observations before deletes, removes each verified empty owned
bridge after containers, and retires private payloads
only after the bound container is absent. Failed/uncertain attempts retain their
reservations. Cleanup retries preserve committed stop/removal progress: terminal
instances are not stopped again, and fully Removed inventories are inspected without
rewriting their receipt. A restarted stopped instance or reappearing removed resource
refuses before any cleanup effect. Shared admission counts native and Compose attempts together; a build
with native support accepts validated, fully removed same-owner history from an
older boot for capacity purposes only. Active, malformed or foreign old-boot
records still refuse; they grant no inspection, cleanup or restore authority. A build
without native input support refuses retained native journals before more graph
work. Existing Compose v1 codecs, bindings and paths retain their contracts.

On macOS, `provider::graph::native::foreground` adds an explicit library owner for
this same subset. Its private `native-graph-owner` record and authenticated v2
`native-graph-control` status/cleanup protocol bind the native review, exact
process incarnation, directory, socket, file and retained per-run lock. Direct
run/cleanup and foreground publication exclude each other under that lock.
New publications use a closed version4 owner with `host_boot_uuid`, captured by
the native read-only `kern.bootsessionuuid` sysctl. Its fixed 37-byte response must
contain a nonzero ASCII UUID and terminal NUL; the reader canonicalizes lowercase.
Persisted UUIDs must already be lowercase. Unavailable or malformed readings refuse,
without a timestamp or shell fallback. Live authentication rechecks the session
together with the exact nonzero process incarnation and filesystem identities;
it does not compare process birth against mutable calendar boot time.
The closed version2 live-owner decoder remains available without a boot qualifier.
Version3 remains strictly qualified by its original `host_boot_micros`; it receives
no inferred UUID or migration. Each version rejects the other versions' qualifiers.
Native runtime receipts are v2 for implicit-bridge image-only graphs, v3 for
source-bearing graphs and v5 for the closed image-only two-bridge subset; the
authenticated control/ready wire remains v2.
Compose receipt and owner formats remain unchanged. This provenance alone grants
no dead-owner recovery authority. V5 permits same-incarnation inspection and
exact cleanup, while dead-owner recovery remains limited to the qualified v2
implicit-bridge inventory.
The inactive read-only recovery selector admits only a complete Ready journal and
a dead version3 or version4 publication on the same qualified native host boot. It captures the current
private owner bytes and inode; its raw SHA is a selector for later independent
admission, not an external identity anchor from before that capture. After a
durable intent, the saved inode and digest refuse replacement. Cleanup progress
retains the original Ready selectors and exact inventory. Pending writes refuse;
retired paths require the intent's preceding phase and unchanged archived inode.
`graph native recovery-selection --run-id ID --json` exposes only the closed
selection: run, original value-free Ready receipt, raw receipt/owner hashes and
the original boot qualifier. Version1 selections retain version3 calendar micros;
version2 selections carry version4 `host_boot_uuid`. Neither rewrites original
owner bytes, inode or digest. Version2 dead owners remain ineligible. Version3
recovery conservatively refuses if its calendar qualifier has drifted.
The receipt contains review hashes, workload readiness,
resource IDs/images/networks and terminal observations; it contains no environment
keys/values, command argv, source bytes or publication process/path metadata. The
selector creates no intent and connects no provider. It grants no cleanup or
frontend recovery authority.

The UUID boundary addresses calendar correction without weakening reboot refusal.
[XNU calendar updates adjust boot time](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/kern/clock.c#L674-L752),
while the [read-only boot-session sysctl](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/kern_sysctl.c#L2735-L2762)
is [generated at boot](https://github.com/apple-oss-distributions/xnu/blob/main/iokit/Kernel/IOPMrootDomain.cpp#L3846-L3861).
Unrelated legacy filesystem chronology still uses its existing calendar helper.
Injected-reader and codec regressions qualify the ownership fences without changing
the host clock or rebooting. They do not establish actual provider recovery.

The separate explicit library recovery entrypoint re-admits both raw selectors
and commits a bounded 64 KiB recovery intent before cleanup. It retains the
publication gate, original operation lock and cleanup provider lease through
matching Removed resources, private-environment absence and publication
retirement. A metadata-only current slot inventory is bound into the intent;
changed or missing records refuse. Bounded read-only guest slot enumeration
cross-checks the validated native and Compose host records before cleanup and
again before publication retirement. Unknown guest slots refuse even when host
records are empty; no payload contents are read or inferred from missing records.
Durable phases precede each exclusive archive move; original Ready
hashes and inventory remain fixed while cleanup phases advance. Completed retry
checks absence rather than repeating retirement. Pending writes, unexpected
replacements or missing original and archive paths retain a refusal. Public
frontend recovery and actual dead-owner acceptance remain separate gates.
The distinct macOS command `graph native recover-live-owner --run-id ID
--expect-receipt SHA --expect-owner SHA --json` exposes only this explicit
cleanup entrypoint. Both hashes select the original read-only recovery envelope;
source, private stdin, review, action and timeout options refuse. Existing live
control and direct-cleanup ownership gates remain strict. This command does not
retire frontend start/ready/source artifacts or enable ordinary `up` takeover.

Guarded native cleanup checks its retained authority before and after every
engine observation, removal request and admitted stop batch, including failed
calls. The stop batch sends at most four HTTP stops at a time from one shared
queue and joins every worker, so 14 or more services do not open one engine
connection each at once. A connect that fails or times out sent no request, so the
batch retries it with capped backoff inside the batch deadline and a 30-second
window from that stop's first connect failure. A retry starts only with at least
250 ms left; otherwise the stop reports its last connect failure, so a retry cut short by
the request timeout cannot turn "never connected" into an uncertain timeout. Once one
stop exhausts the window,
the batch treats the engine as unreachable and later connect failures return at
once. Any other stop failure is never retried. Cleanup
checks authority before each journal publication. It also
checks each private-environment absence and retirement call. A lost guard refuses
before the next request or journal transition; an already attempted effect remains
durable evidence for an explicitly admitted retry. This prerequisite introduces
no dead-publisher cleanup entrypoint.
Cancellation fences startup before admission and subsequent effects. Cleanup
retains stop failures by admitted workload name, and retires the publication only
after exact cleanup succeeds. Replies bind their requested action and immutable
admitted membership. A cleanup reply crosses the already authenticated connection
after retirement and requires unchanged parent/lock identities, absent publication
paths and the exact durable removed journal. Changed current membership and
unknown native failure-observation fields refuse. Failed or abandoned publications preserve evidence;
they never authorize adoption, restart or dead-owner recovery. This owner has no
ordinary frontend selection yet and does not implement reactive health or hooks.

The optional feature exposes this bounded consumer through a distinct public CLI:
`graph native plan --source-file FILE --json`, then
`graph native run --source-file FILE --expect-review SHA --json`.
Selection, and so `plan`, `frontend-plan`, `run` and `serve`, refuses a selected
workload image that is not a `sha256:` content ID (a tag or `repository@sha256:`
digest) with the lowering's closed `native_graph_admission` code, before any state.
`graph native inspect|cleanup --run-id RUN --json` use its versioned native journal. On macOS,
`inspect` refuses `native_graph_unreserved` before guest access only when the run's journal
directory is exactly absent under private state directories and no foreground owner is
published for the run. It is a point-in-time observation, not proof that no consumer can
still start. A partial, public or present journal keeps the ordinary receipt refusal. These commands
are explicit bounded prerequisites, not full ordinary project parity. Their project
network does not publish ports or grant host-service access. Normal native `hack up`
continues to require the full source/storage/routing/host and foreground-owner contract.

On macOS, `graph native serve` accepts the same source, reviewed identity and private
stdin options as `run`, and keeps the owner in the foreground until TERM/INT or
`graph native control --run-id RUN --action cleanup --json`. Its first stdout line is
the v2 `native-graph-foreground-ready` envelope, binding run, review and admitted
receipt; its final JSON receipt follows owned shutdown. Authenticated `control`
with `--action status` returns the exact admitted snapshot. Direct cleanup refuses
while this owner is published. Serve/control on other platforms refuse before
reading private stdin or using the provider. These explicit candidate commands
do not activate ordinary native `hack up`.

The Bun native-source process adapter validates this separate wire format and
authenticates status and checks its admitted readiness conditions before the
readiness callback. The selected status request bounds draining after its owned
child exits, even if descendants retain output pipes. Cancellation or owner exit
during that handshake prevents publication and waits for owned process shutdown.
The caller must still recheck selected input before publication and inspect the
durable native journal after exit; process completion alone does not prove cleanup.
Its separate `native-authored-project-run` v2 artifact records the original native
receipt in excluded private storage. It never supplies a Compose plan ID or grants
cleanup authority; retirement requires unchanged file identity and matching Removed
evidence. Native startup admission additionally holds an exact process-owned lock
through the foreground lifetime and publishes a separate hash-only
`native-authored-project-start` v2 intent before spawning the consumer. Ready
publication must match that unchanged intent. Failed or interrupted starts retain
it and refuse a new start, including after ready-file retirement. Only a caller
that authenticated the exact durable Removed journal can retire the intent;
missing ready files, expired timeouts and dead processes do not grant cleanup or
replay. The strict Compose v1 reader and its artifact path remain unchanged.
The macOS Bun frontend selects these owners through explicit native backend
foreground `up`, owner-mediated `down` and `down --recover`, saved-run `ps`,
single-service `logs --follow`, finite `logs --no-follow` and noninteractive `exec`; installed live provider
acceptance remains the gate.

Finite `graph logs` reads can reuse the selected build's runtime service when
it advertises `graph.logs`. Each request opens one observer and checks the
container ID, start time, guest boot and graph generation around the read.
A pending journal or dependency rebind refuses the snapshot. For multiple
services the CLI joins up to two reads at a time and prints in name order
after checking the final selection. The service keeps no snapshot between
requests. The one-shot command uses the same reader when the service lacks
this operation. If a reply is lost after dispatch, the client reports the
uncertain read so a second selection cannot silently return another container's logs.

Live logs use a separate `graph logs-follow` reader over the existing Engine relay.
It pins the admitted container and start generation through `ObservedGuest`, without
a mutation lease or the serial foreground control loop. A stdin lifetime pipe ends
the reader on frontend death. Bounded HTTP/multiplex decoding and output writes
apply backpressure; stream EOF plus stopped/absent selection ends normally. A
five-second stopped-service idle cutoff reports `native_log_stopped_idle` and
does not claim a complete tail. Unexplained EOF
or a changed generation reports a named refusal. These reads grant no cleanup
authority. See [the command contract](../../docs/reference/native-authored-commands.md)
for flags, output limits and remaining live Mac acceptance.

Held startup admission can also publish the exact public source envelope in that
excluded storage. It captures profiles, overlay and closed names-only metadata
before asynchronous work, binds the source inode and bytes to its admission, and
refuses source removal while startup or ready evidence remains. It does not parse
authored policy or acquire values. Ready publication accepts a synchronous owner
guard after the final asynchronous authority checks, immediately before linking
the mapping; the consuming caller must supply its process and cancellation guard.
Guard returns must be `undefined`. Accidental asynchronous or other return values
refuse publication, and rejected promises are consumed without printing their details.

The `serveNativeAuthoredProject` owner connects these boundaries without
Compose normalization: shared input preparation, native source review, durable
startup intent, compiler-selected private source keys over stdin, authenticated
readiness and guarded run publication. The review must match the canonical
project/branch namespace before intent reservation or private delivery. It holds
admission through foreground exit and preserves the first parsed runtime receipt
before status or input freshness checks; that observation grants no ready authority.
It checks this original binding against a fresh native journal inspection before
retiring mappings, intent and source. Missing, changed or live cleanup evidence
retains the attempt and refuses replay. Input acquisition shares the original Bun
startup deadline; it does not renew that budget for each subprocess. This component
is selected only by explicit native backend foreground `up` on macOS. Detached,
JSON, recovery, subset and other lifecycle requests refuse before input acquisition.
Its fake driver tests and effect-free compiler interop do not qualify the installed
frontend, provider or full authored corpus. See the separate
[command contract](../../docs/reference/native-authored-commands.md).

Shared Bun input preparation accepts the native source's explicit compiler branch
context. It binds that branch into resolve and environment planning without
implicit Git or global-domain discovery, matching the native source's local hash.
Omitting this context preserves the existing Compose preparation behavior.

Native-source plan and inspect requests have a separate opt-in pipe-lifetime
bound for those exact read-only arguments. They reject private stdin and other
actions; the default client and Compose requests retain their prior behavior.
A closed native snapshot parser binds inspection to its reviewed source and,
after readiness, the original admitted owner, boot and resource identities.

The stable, absolute source file is a public v2 envelope with
`kind: "native-graph-source"`, `project`, optional canonical `branch`, 32-hex `run`,
optional `profiles`, and compiler-owned `env_metadata`. Its `overlay` is `"inherit"`
(also the omission default), `"base"`, or `{"named":"NAME"}`; null refuses. The source
and authored files are rechecked before private preparation and effects. It returns
a native `review_id`; Compose plan IDs and normalized-input fields are not accepted.
The envelope may carry `image_pins` (HACK-3008): a map from an authored image
reference, a tag or a `repository@sha256:` digest, to the `sha256:` content ID the
caller found or pulled for it. The runtime pulls nothing for a native source. A pinned
workload runs the content ID. Every entry must name the authored image of a selected
workload (`native_image_pins` otherwise), a content ID is never pinned again, and a
reference that no entry resolves still refuses with `native_graph_admission`. The
review then carries `image_pins_hash`, the hash of the map, so `run|serve
--expect-review` refuses any other pins for the same authored files. Without the
field, or with an empty map, the review is byte for byte what it was. The CLI sets
the field for a native-format project: it resolves each tag and repository digest with
`runtime ensure-image` before its plan stage
([image references](../../docs/reference/native-authored-commands.md#image-references)).
Optional `run|serve --environment-stdin` receives a bounded private pipe envelope with
`version: 2`, `kind: "native-graph-environment"`, `review`, `run`,
`lifetime_seconds` (1..300), and selected source-keyed `services`. Public selection
and review comparison happen before reading this descriptor. The old private v1
Compose codec remains strict and cannot decode this envelope. Values never enter
source files, arguments, stdout or journal records.

The Bun project frontend selects this consumer only through the explicit native
backend macOS slices: foreground `up`, owner-mediated `down` and `down --recover`,
saved-run `ps`, single-service `logs --follow`, finite `logs --no-follow` and noninteractive `exec`; `run`,
`restart`, detached startup and service subsets still refuse. Installed live
provider acceptance of those slices remains the gate, and full network acceptance
and the source/storage/routing/host contracts remain separate qualification gates.

Run its pure regressions with
`cargo test --locked --manifest-path packages/runtime-core/Cargo.toml --features native-config-plan project::native::tests`.

The test-only `node-kill-harness` feature adds supervisor pause points after the
job claim commits but before the fixture spawns, and after the child is reaped but
before its result is persisted. `tests/node_kill_harness.rs` arms each point, sends
SIGKILL to the real paused supervisor, and checks quarantine without replay, retry
identity and node-restart recovery. Run it with
`cargo test --locked --manifest-path packages/runtime-core/Cargo.toml --features node-kill-harness --test node_kill_harness`.
An optimized build refuses the feature with `compile_error!`, no release script
enables it, and CI checks that the release candidate carries no harness marker.
Source jobs share the claim point; their exit-to-persist window inside the provider
is not covered by this harness.

The optional `shared-mcp` feature builds `hack-mcp-adapter`, an experimental native
stdio relay for the explicit shared MCP socket backend. Build it with
`cargo build --locked --release --manifest-path packages/runtime-core/Cargo.toml --features shared-mcp --bin hack-mcp-adapter`.
It takes `--socket PATH --backend-id ID`, verifies a private socket and same-user
peer before sending cwd/environment, and never launches a backend or replays a
request. Its buffers are bounded; handshake frames have a five-second deadline.
The initial connection has a separate five-second deadline. A temporary 128 KiB-stack
worker isolates blocking connect; timeout exits the adapter and terminates the worker
without transferring context or retrying. A full accept queue is refused immediately
on the tested macOS host and times out within the bound on Linux.
Socket-write and stdout-consumer stalls fail after five seconds without progress.
The stdout worker retains at most one 16 KiB chunk, does not change caller file
flags, and supports temporary backpressure. Idle socket reads wait for readiness.
The relay is not wired into installed client configuration. Automatic startup,
crash recovery, and broader resource qualification remain
open. Set `HACK_MCP_ADAPTER_TEST_BINARY` to the freshly built absolute executable
path to run `bun test tests/mcp-native-adapter.test.ts`; otherwise those integration
tests explicitly skip.

The experimental runner `bun scripts/run-mcp-socket-backend.ts PRIVATE_DIRECTORY
BACKEND_ID [IDLE_TIMEOUT_MS]` retires after 60 seconds with no connected clients;
`0` disables retirement. Connected clients, including quiet sessions, prevent it.
The library keeps explicit lifetime by default (`idleTimeoutMs: 0`) and exposes a
`closed` promise that resolves only after command cleanup and owned endpoint/claim
retirement. A reconnect before retirement starts cancels the deadline; after it
starts, new connections are refused. This does not yet provide automatic restart
and does not change installed client settings. Native-owner recovery is described below.

`hack-mcp-owner` (also behind `shared-mcp`) supplies an experimental native
ownership lease for an explicitly launched backend:

```sh
cargo build --locked --release --manifest-path packages/runtime-core/Cargo.toml --features shared-mcp --bin hack-mcp-owner
# PRIVATE_DIRECTORY must already exist, be canonical, user-owned and mode 0700.
hack-mcp-owner --directory PRIVATE_DIRECTORY -- /absolute/path/to/backend PRIVATE_DIRECTORY BACKEND_ID
```

It takes an exclusive nonblocking OS lock on a private zero-byte `.mcp-lease`, then
replaces itself with the selected command. There is no resident launcher. The backend
inherits `HACK_MCP_LEASE_FD` and `HACK_MCP_LEASE_DIRECTORY`; it must retain that descriptor
through cleanup and must not pass it to work processes. Bun source and compiled
backend execution and Bun-spawned command isolation are covered by integration tests.
Other runtimes/spawn mechanisms require their own descriptor-inheritance verification.
The lock inode remains for reuse, including after failed exec or abrupt owner death;
never remove or replace it while a backend could be running. Public, nonempty,
symlinked or hardlinked lease files are refused. Manual same-user replacement of the
lock or ownership directory is outside this cooperative locking contract.

An owned backend writes a bounded private `.mcp-receipt.json` containing only the
version and directory, lease, claim and socket identities (decimal device/inode
strings). After acquiring the OS lease, the next native owner can retire a matching
stale socket and empty claim. It removes the receipt last, so cleanup can resume
when the socket or both socket and claim are already gone. Normal backend shutdown
also removes its owned receipt. Existing unwrapped backends remain unchanged and
do not acquire recoverable ownership merely by creating a socket.

Missing, malformed, oversized, aliased or mismatched receipts, foreign sockets and
nonempty claim directories are refusals; recovery never uses a PID as authority.
A crash before receipt publication remains a refusal. Process-kill/restart tests
and intermediate-cleanup-state tests qualify this sequence, not host-power-loss
durability or malicious same-user filesystem replacement. Descriptor handoff env
variables are internal to the trusted native launcher, not user configuration.
Automatic client startup, replay and installed-client migration remain disabled.

Session activation waits for ownership publication to finish. While it is pending,
the backend buffers at most 256 KiB plus a newline per connection without parsing
or acknowledging context. Publication failure closes those clients; successful
publication processes buffered input in order. The existing five-second handshake
budget includes this wait. Connection admission defaults to 128 accepted sockets
(including pending sessions); the library's positive-integer `maxConnections` option
can set the limit. Overflow is closed before protocol activation, and disconnects
release slots. This is a connection/input bound, not a total backend memory budget.
The publication-ordering tests use an isolated subprocess with a controlled publisher;
the native-owner tests separately exercise real receipt writes and recovery.
The standalone runner registers shutdown handlers before asynchronous startup; a
stop requested during publication closes the backend without announcing readiness.
Set `HACK_MCP_OWNER_TEST_BINARY` to the freshly built absolute owner executable to
run `bun test tests/mcp-native-owner.test.ts`. Optionally set
`HACK_MCP_BACKEND_TEST_BINARY` to a freshly compiled standalone backend; otherwise
the real-backend integration invokes its source with Bun.

Private Rust implementation for the v5 candidate (local `_docs/docs/plans/v5/README.md`). The library owns
candidate identity, bounded Compose review and enrollment, native source synchronization,
immutable source-job admission, durable host fixture jobs, and the
experimental Apple Silicon `hack-vmm` lifecycle. The installed Hack, existing Docker contexts, and existing project runtimes are separate.

For an explicit relocatable Apple Silicon bundle alongside the supported CLI, see
[opt-in native candidate installation](../../docs/guides/native-candidate.md).
The default checkout launcher retains its existing identity and state boundary.

On macOS, `hack-local project sync-source --watch` wakes on native source changes.
If FSEvents stays quiet for 15 seconds, the watcher requests one bounded source
inventory through the same review and capture path. An unchanged revision produces
no new sync acknowledgement. The next idle interval starts when waiting resumes.

Build with `./scripts/build-hack-local.sh`, then run `./hack-local info` and
`./hack-local runtime probe`. The development guide (local `_docs/docs/plans/v5/development.md`) describes
pinned package preparation, ownership, resource admission, lifecycle commands, and manual tests.
The default private build includes native HTTP graph probes (local `_docs/docs/plans/v5/native-http-probe-20260915.md`)
and requires Zig 0.15.2 plus a host C compiler.
[Provider pins](provider-pins.json) record the exact package inputs for the native runtime
(`hack-vmm` provider archive backed by `libkrun`, `libkrunfw`, and `hack-vm-agent`, plus the
pool's guest Docker engine, Alpine network tools, Caddy, the host Buildx client
and the Direct VM builder's Linux BuildKit archive).
The `hack-vmm` provider archive is built deterministically with
[`scripts/build-vmm-provider-archive.ts`](../../scripts/build-vmm-provider-archive.ts) from
[`provider-patches/hack-vmm.json`](provider-patches/hack-vmm.json); see
[`provider-patches/README.md`](provider-patches/README.md). Pin updates are qualified by hand
on Apple Silicon macOS before release.

For Direct VM builds, setup with download consent caches the pinned Linux
archive. For an offline checkout, run
`./hack-local runtime prepare-oci-builder --archive <pinned-buildkit-tar-gz> --json`.
The separate `--builder` setup option supplies the pool's host Buildx client.
Direct startup verifies the archive and extracts only `buildctl`, `buildkitd`
and `buildkit-runc` into a temporary guest root. The builder gets a snapshot
of the reviewed context and local OCI layouts for the selected base images.
It exits before the runtime imports the checked export as one read-only
EROFS disk. A cold start can rebuild a missing cached image. A live
restart requires the original build inputs and selected image.

Before a Direct VM uses a set of images, the runtime verifies each unique
read-only disk against its expected size and SHA-256 digest. It checks up
to two disks at a time, starting with the largest. It checks the paths and
file identities again after both readers finish. A changed disk stops the
launch. The order of guest devices stays the same, and the runtime still
serializes imports and receipt writes.

`runtime setup` (`provider/setup.rs`) installs the three provider artifacts and then
the pinned host BuildKit client, the image builder. The provider, the engine and the
guest network tools are prepared in a private staging home and published together
with one rename. The image builder is not part of that tree: after the provider set
is published or reused, setup adds it with the manual preparation function
(`artifact::prepare_builder`), which writes only the builder's own directory and
record under the provider lock. A home that is already complete therefore gains the
builder without its provider or engine being staged, published or prepared again; a
pool may be running from them. Setup adds the builder only with download consent or
the offline `--builder` file. Without either, a complete home is left unchanged and
the result says `builder: "not_prepared"`; with it the result says `installed`, and
`reused` when the builder was already prepared. A builder that is there but does not
verify is reported as `builder: "changed"` and never touched: setup still exits 0 for
a complete home, and never deletes or overwrites the builder, with or without a
source. The user removes its directory and record and runs setup with consent. The
builder's record always carries the tree digest the pin describes
(`artifact::pinned_tree_digest`), not a digest read back from disk, and preparation
finishes an interrupted run (a published directory without its record, or a leftover
`buildx.pending`) only for exactly what it would have written itself.
`runtime prepare-builder` stays for
offline and manual use. A build in a home without the builder refuses with
`builder_not_prepared` and names the setup command; the read-only
`runtime setup inspect --json` reports `builder.state` so the CLI's setup and doctor
can say so before a build does. The setup tests (`provider/setup/tests.rs`) use a
local server and fixture pins and never reach the network.

The image builder and the pure Dockerfile
image-reference scanner (`provider/build_scan.rs`) back `runtime build-image`
(`provider/image_build.rs`), which builds one Compose-style image in the guest engine
from a private request file. Its build key, receipts, leases, the `runtime down`
build fence, cancellation and timeout rules are documented in that module. Egress
pools give dockerd a fixed default bridge (`10.213.255.0/24`, `icc=false`) that only
BuildKit `RUN` steps use; `guest-build-network.sh` isolates it from the guest, the host
gateway and link-local metadata, and the engine client refuses any container create
that does not name an owned network or `none`. Cold builds need free guest storage
(at least 6 GiB, or twice the key's last image), successful builds prune BuildKit
cache to 4 GiB, and `runtime reclaim-build-images` removes only owned, superseded,
unreferenced images (`provider/image_build/reclaim.rs`; model
`tests/models/tla/native-build-retention`). Native `up` calls the build operation
for Compose `build:` services unless `HACK_NATIVE_BUILDS=0` turns builds off. The client reaches
the engine through a private relay (`provider/image_build/client_relay.rs`): the pinned
provider's macOS socket forwarding can loop forever when a host client closes a forwarded
connection while the guest is still sending, which saturated the guest and stopped every later
agent and engine request. The relay always drains guest bytes, forwards a client's end of
stream only as a half-close, and closes a provider connection only after the guest ended it.

Three Cargo features build guest helpers with Zig: `native-http-probe`,
`native-stream-relay` and `environment-launcher`. For each one, [`build.rs`](build.rs)
runs `zig version` and fails the build unless it prints exactly `0.15.2`; any other
release, newer ones included, is refused. The HTTP probe and stream relay also build
a host test driver with `cc`. `--all-features` turns on all three, so every
all-features `cargo clippy` or `cargo test` run needs Zig 0.15.2 on `PATH`. That
includes CI's optional-feature lint and test steps and the toolchain service's `rust`
and `rust-check` tasks. The default `bun run check:local` and `bun run test:local`
turn on no features and do not need Zig. Root `mise.toml` and `.tool-versions` pin
Zig 0.15.2. The toolchain image installs the `mise.toml` pins and runs its tasks
under `mise exec`. CI downloads a checksum-verified 0.15.2 archive.

### Rust test processes

Both Candidate core CI hosts use **cargo-nextest 0.9.151**, downloaded from its
pinned release and SHA-256 verified, for default and all-feature tests. Each test
runs in its own process: on macOS the two-call close-on-exec setup briefly permits
another test's spawned child to inherit a socket and delay EOF. Retries are zero.
The admission-pool test group retains the old mutex's serialization of whole-host
disk-handle scans. Ignored helpers remain ignored and their owning tests still invoke
them explicitly; `cargo test --doc` runs separately because nextest omits doctests.

On Linux, Candidate core sets `HACK_LINUX_CENSUS_ISOLATION=1` to run each
interrupted-create and process-census fixture in a separate Docker PID namespace
with its own `/proc`. A same-user process with an unreadable or deleted executable
can otherwise make an absence check inconclusive, even with one process per test.
The wrapper mounts the Cargo build profile read-only at its original path so
the installed-candidate test invokes the compiled `hack-native`. Docker failures
fail the test. Local runs use the host by default. To reproduce CI isolation
on Ubuntu with Docker and the pinned nextest, set the same variable and
`HACK_RUST_TEST_RUNNER=nextest` when running `bun run test:local`.

Use the existing `run_isolated` helper for a fixture that asserts a closed
descriptor number is invalid or waits for EOF on a macOS socket pair. This
also isolates those assertions when stock Cargo runs tests in one process.
For a TCP transport failure in a test, keep the loopback listener from
`provider::test_socket::closing_loopback_tcp` alive through the assertion.
It shuts down connections before replying. Dropping a port-zero listener releases
its port while the test still uses the address, and macOS can silently drop
connection attempts to a TCP socket that is bound without listening. A test
that stalls an HTTP reply can hold that connection open while its server
accepts the retry.
Candidate core runs the rest of each scheduled test suite and its doctests after
a test failure. A failed qualification pass still stops subsequent repetitions.
The job runs independent later checks and summarizes failed step IDs. Setup
dependencies and the kill-harness check still require their input artifacts.
Focused target selections such as `bun run test:local --lib` or `--test <name>`
skip doctests, matching Cargo; explicit `--doc` selection runs through Cargo alone.
The wrapper accepts Cargo build, feature and target options; nextest-specific
options such as `-E` need a direct `cargo nextest` invocation. Documentation-only
selection refuses repetition or report settings intended for nextest qualification.

An unmatched name filter exits **4** with pinned nextest 0.9.151 ("no tests to run"),
where stock Cargo exits **0** after running zero tests. Check filter spelling;
this wrapper keeps nextest's nonzero result, including in CI.

macOS tests that create a per-run owner root in `/private/tmp` remove it through
`OwnedTmpRoot`; see "Per-run owner roots in `/private/tmp`" below.


`bun run test:local` checks `cargo nextest --version`, matching Cargo's lookup for
the test run. If that resolves the pin, it uses nextest; a missing or different
version prints one fallback line and uses stock `cargo test`, leaving the
contributor's installed version alone. The macOS fallback sets one libtest thread
to prevent cross-test descriptor inheritance. To opt into the pinned runner,
install it with `cargo install --locked --version 0.9.151 cargo-nextest`.
CI and qualification reports/repetitions require the pin and never fall back.
`bun run test:local --all-features` retains the
Zig prerequisite above. The toolchain container's existing `rust` task continues
to use stock Cargo on Linux, where the descriptor creation primitives are atomic.

For bounded hosted qualification, dispatch `ci.yml` at the exact branch/commit
with `full=true` and `rust_repetitions=20`. Only macOS repeats: 20 default suites
and 20 all-feature suites, each followed by doctests. A failed iteration stops
the job immediately; this is a consecutive-pass experiment, not retry policy.
The `candidate-rust-results-*` artifacts retain each pass's counts and duration.
Discovery JSON and stock libtest lists retain ignored-test counts separately:
nextest's JUnit report contains executed tests, not ignored fixtures. The CI profile
terminates a hung test after ten 60-second intervals, above the existing 500-second
fixture budgets, so a hang fails with evidence. Qualification dispatches allow up
to 300 minutes; ordinary Candidate jobs keep their 45-minute limit. Record measured
test-step times as well as the pass count before treating the loop as qualified.

Source binaries embed their build checkout. If a copied Cargo target directory
retains a different checkout identity, use a fresh `--target-dir` for checks and
tests; Cargo reporting a cached binary as fresh does not qualify that identity.

`provider/` separates bounded child processes, artifact verification, admission, private ownership,
native process/disk identity, guest protocol, and lifecycle decisions. Guest requests use a bounded
connection to the existing socket; they cannot silently start or recover a VM. Failed operations
retain their phase and receipts. Recovery preserves disks and labels an unclean exit explicitly.
When the guest agent stops responding (three pings over about 13 seconds start no reply),
`runtime down` and `runtime recover` stop this home's recorded provider after verifying its PID,
start time, user and executable, without guest quiescence, and record `recovered-unclean`; a
guest that answers keeps the normal clean stop, and `recover` still refuses it. Both refuse with
`provider_busy` while a native image build holds its fence; finishing or canceling that build
(Ctrl-C its `hack up`) releases the fence, also when a build process was killed.
`runtime down` of a running pool also refuses, before any effect, while a graph run's receipt
is live (`runtime_down_live_runs`, with the run ids in `live_runs`) or the receipts cannot be
read (`runtime_down_runs_unreadable`). Only a pool that really runs is refused (owner record
`running`, recorded provider alive, observed under the lease): a provider that died under the
pool and a stalled `quiescing` stop get the down they had before. `runtime down --force` stops the pool under such runs
and reports them in `interrupted_runs` (HACK-2477). In code, `provider::down` takes
`LiveRuns::Refuse` or `LiveRuns::Interrupt` explicitly. Both the refusal's stderr line and
the forced stop's name, per run, what recovers it (`provider::after_forced_stop`, HACK-2715):
`hack up` for a ready Compose run, the explicit `graph recover-cleanup` for one caught starting or
stopping; `hack down`, then `hack up`, for a native-authored graph2 run in any phase, whose own
live owner's stop or dead-owner recovery accepts a run of an ended boot of the pool
(`runtime::cleanup_journal`, `journal::load_for_recovery`; a start caught mid-way only from an
ended boot); `hack down` alone for such a start caught mid-way with a container or network
whose create it never recorded, which clears it only if that member is absent
(`HackDownUnlessUnrecorded`); and nothing for a native run with persistent data, a live source, a
custom topology or a managed environment, which refuses with
`native_graph_ended_boot_unsupported`, data kept, before any recovery state is written (`hack
down` still sends its live owner the stop first; it needs no pool). `graph native boot --run-id RUN --json` reports, read-only
and without a running pool, whether a run's receipt belongs to an ended boot and whether that
cleanup admits it. Graph admission counts an ended boot's native run by its present containers
(by recorded id or exact name) instead of refusing it, the storage checks read every boot, and
such a run is not live for `runtime down` or the idle check, nor in a stopped pool's
`live_runs`. A native foreground owner reads the pool record about once a second and, after
two readings that its boot ended, exits with `native_graph_pool_ended` and no cleanup effect,
keeping its publication for the dead-owner recovery; a start fails at its next check. A record
that still says `running` while the provider it names is proven gone (a crash, `process-exited`)
also counts as an ended boot (`journal::boot_of`); the native `hack down` runs `runtime recover`
on such a pool first. `runtime
down --force` waits up to 10 seconds, after the stop and outside the lease, for the owners of
the native runs it interrupted (the owner lock probe) and reports them in
`interrupted_owners` (`exited`, `running`). `runtime down` waits up to 5 seconds for a held
provider lease before it refuses `provider_busy`. A cleanup bound to a run's receipt (its
owner's or the recovery's) waits for a briefly held lease as the Compose owner's does.

The `hack-vmm` provider seeds a machine's disks during its first start from expanded
`*-template.ext4` files created from verified compressed templates and reused across pools.
Until a pool adopts its disk identities, those expanded files are verified against content
digests derived from the pinned provider archive: before create and before each start for any file
the provider would reuse, and after the first start, before disk adoption, for the files it expanded and
cloned. Because expansion and cloning happen within one start, a first-start expansion is verified only
after the guest has booted from it. Size, owner and mode checks are not integrity; the content
digest is. A mismatch refuses with `disk_template_untrusted` and changes no files. Before a start,
removing the refused file lets the provider re-expand it from the verified compressed template. After a
start, the boot is stopped as a failed boot without adopting its disks. `runtime recover --json`
then proves the provider stopped and idle, takes the VM lock, finds no process holding the
disks (the disk-handle scan below), and renames the unadopted `storage.raw` and `overlay.raw`, plus any owned expanded template that
failed, into an `untrusted-first-boot-<n>` directory beside each. It deletes nothing and keeps
the compressed templates, and it returns the pool to `stopped-before-engine`, so the next start
expands and clones again and verifies before adoption. Those disks were never adopted, so they
held no project data. Adopted disks, a prepared-base activation, and a template that is
hard-linked, foreign-owned, group/world-writable or not a regular file still refuse with
nothing moved (HACK-2376). This also covers a first start cut off by the provider timeout
(`provider_timeout_uncertain`). A refusal before the first move records nothing, not even the
provider process, so a retry checks the templates again. Before the first move recovery writes
`untrusted-first-boot.json` beside the owner record, and an interrupted set-aside resumes from it.
The disks must be regular files of this user with one link. Every attempt syncs the directories
it moved files between, and the intent is removed only after the owner records
`stopped-before-engine`. The next start also removes a completed intent first, before admission, and refuses with
`recovery_required` while one is unfinished.
The same applies when the failed boot's provider was recorded and is proven dead
(`failed-boot-stopped` after a template refusal): recovery sets those disks aside instead of
adopting them on the stopped path. Repeating recovery on the resulting pool changes nothing.

A boot that fails after its provider process was recorded writes `failed-boot.json` beside
the owner record: the failure's code and message, the recorded process, and
`process_absent`, which says that the cleanup after the failure confirmed the provider
stopped (not that the provider had exited by itself). A command prints most failures by
code alone, because a message can name a path; the record keeps the message so that a code
many causes share, such as `provider_state` for any I/O error, can be told apart afterwards
without reproducing the failure. The file is private to the home.

While a boot is adopted, after the engine has answered inside the guest and before the pool
is recorded as running, the engine is checked once more from the host: `GET /_ping` through
the provider's forwarded engine socket. That forward can lag behind the provider's ready
signal, and a connection it accepts in that window is never answered. So the check makes up
to three attempts, each on a fresh connection to a socket path that is validated again for
that attempt. The boot fails when all of them failed, with the last attempt's error, or at
once when the path is refused as unsafe (not this user's socket, a symlink on the way, or an
ancestor that is not a directory); a socket file that is not there yet is tried again
(HACK-2475: a single unanswered connection used to fail the boot after three seconds). Each
attempt has three seconds for its whole reply. A forward that never answers fails the boot
after about 9.2 s. The check does not identify which process answers on that
socket; it checks that the path is this user's own socket in the pool's directory.

Guest control readiness does not mean exposed bridge sockets have bound: the guest agent
starts expose listeners concurrently before signalling ready, while the `hack-vmm` launcher
removes stale expose socket paths before binding fresh ones. Freshness depends on that
ordering, because private socket metadata alone does not identify its binder. Fresh boot waits
up to 10 seconds plus 1 second per bridge slot for all declared bridge sockets, before disk
adoption and the full boot audit. Each poll checks the retained provider identity before and
after the socket observation.

The socket directory must be a directory owned by this user with no group or other access.
It is opened without following a symlink and checked through that descriptor; otherwise the
boot refuses with `bridge_socket_directory`. Missing nodes can converge.

The VM process binds exposed sockets with its active umask at that moment. Because `libkrun`'s
macOS passthrough `init` clears the process umask (`umask(0)`) early in each boot, sockets
bound after that can be created with group or other permission bits on a busy host (HACK-2375).
A same-user, single-link socket with group or other bits therefore has those bits removed. The
mode is set through the verified directory, which only this user can change. The entry is read
again just before the change and must still be the same socket inode; the change never follows a
symlink; and the socket is read back as that inode, still private. Only audits that hold the
provider's mutation lease repair: fresh boot, a warm start and leased operations. Lease-free
observation (status, log follow) changes nothing and refuses a world-accessible bridge socket
as before. A process running as this same user that replaces the entry in the instant between
that last read and the change is outside this check, as it is for the disk templates: such a
process could equally rewrite the pool's disks. The guest agent and exposed engine sockets
(`agent.sock`, `docker.sock`) get the same check and repair in those leased audits when present,
as do any auxiliary sockets listed in `bridge::OTHER_PROVIDER_SOCKETS`. Native never connects
to auxiliary sockets, so an entry of another type, user or link count there is left unchanged
instead of refusing the boot. Each repair is recorded against the running
provider process (`socket-repairs.json` beside the owner record), and `runtime up` and
`runtime status` report it as `repaired_sockets: {count, names}`. The field is absent when
nothing was repaired for the current provider. A repair is recorded as soon as it is made, also
when a later check of the same audit refuses. Recording is best-effort and never changes a
start, an audit or a stop.

A different type, user or link count, or an unreadable identity, still refuses immediately
and is never repaired. Only a complete private socket set observed before the deadline
succeeds. The wait never removes or connects to sockets. Running-pool audits remain
immediate. The existing failed-boot path stops only
the verified provider, records its absence and retains `failed-boot-stopped`, without
claiming a clean guest shutdown. Socket failures and provider-verification failures during
the wait name `runtime recover --json`, using the same executor and identical
`--candidate-root` argument as the failed start. For an installed executor this argument is
the private `HACK_NATIVE_HOME`; for the checkout-local executor it is the source checkout
(the `hack-local` launcher supplies it). Do not substitute the `.hack-local` state directory.
A project may not yet
have a mapping for ordinary `hack down`. The clock-driven real-socket regression reproduces
the ready-before-bind ordering without a VM. A fresh-boot sequence regression runs the
actual waiter before audit/adoption and refuses timeout, unsafe sockets and provider loss
without adopting disks; host effects are injected and actual provider scheduling is not qualified.
HACK-2175's live gate is ten consecutive Mac Ctrl-C scenarios including pool stop/start.
The wait adds no signal handler: interruption retains the existing `booting` receipt
and stop/recovery rules, so that live gate also qualifies the extended startup window.

A start interrupted before the pool records its provider process (for example, `up` is killed)
leaves the pool `creating` or `booting`, and `up` refuses. Each start clears the previous
provider's already-dead identity before `booting`, so this covers every start, not only the
first. `runtime recover` resolves those states only after proving that no process executes the
candidate's provider binary. An interrupted create that never recorded its machine deletes only
this pool's own machine record and returns to `initializing`. A start that created no disks
returns to `stopped-before-engine`. A launched start becomes an unclean stop after the
provider's own PID record is verified (and the provider stopped if alive), or after it has
exited, and after its VM lock is free, the disk-handle scan finds no holder of its disks and
its sockets accept no connection. Recovery never
adopts disks: a first start's disks stay unadopted until the next boot's template, size and
format checks accept them. Missing adopted disks, a partial launch and other phases still
refuse for manual inspection. `down` treats a stopped pool with no recorded provider as already
stopped.

Prepared bases are an opt-in way to format a **fresh** pool's disks. Without a request, startup is
unchanged and fresh pools use the stock templates. A base is a pair of templates cloned from a
sanitized seed machine's disks, published into an explicit, private store with a strict
`hack.prepared-base/v1` receipt. The receipt pins the `hack-vmm` provider archive, agent rootfs, engine,
network-tools identity and disk capacity, and records content digests and a sanitization record.
Publication stages under a random name and renames the complete base into place without replacing
anything. Activation binds a fresh pool only (no machine disks, no plain templates, no prior
activation) to exactly matching pins. It records its intent first, then clones each template into
the pool's provider home and verifies the clone's content before placing it. Because the VM provider formats
disks during the first start, the activated templates are verified in place of the stock pins
before and after that start, and removed only after disk adoption. Recovery rolls back only files
this activation provably created, and only before the first start. Every pool operation requires
the pool's held provider operation lock, which the caller keeps from activation through the first
start, disk adoption and consumption. The activation record is bound to its pool. An interrupted
record write is removed only when it validates as this pool's next write; a torn or unassociated
pending file is kept and blocks the pool's prepared-base operations until someone inspects it.
Receipts and records are read without following links or blocking, and only as regular files. The
base-scoped network-tools owner is `prepared-base:<id>`.

`runtime prepared-base build` makes a base from a disposable seed pool in `<store>/.work/<nonce>`
(cloned providers; no project share, sockets, graphs or credentials): it installs network tools
under the base owner, then a reviewed guest script proves there are no containers or volumes, stops
the engine, and removes the owner marker, engine id, logs and runtime residue before publication.
`runtime prepared-base verify` then boots a separate disposable verifier from the *published* base,
re-proves its content digests on its own clone, and reads both disks read-only before any guest
setup. A host-side allow-list must account for every entry; only a passing inventory is recorded
(`<store>/.verified`). The publisher's sanitization claims are never treated as proof.

`runtime up ... --prepared-base prefer|require [--prepared-base-store PATH]` asks for the newest
verified base bound to the pool's pins and capacity when the pool is created. The installed
candidate defaults to `<home>/prepared-bases`; a development checkout needs an explicit store.
`prefer` keeps the stock templates and records a typed reason when no usable base exists or a base
fails activation; `require` refuses before anything is created. Ambiguous pool state (an unowned
template or an unprovable interrupted record) refuses in both modes. `runtime status` reports the
selection, activation and any deferred consumption. Stores are locked shared while a pool clones
and exclusively to publish, record a verification or remove a base
(`runtime prepared-base status|remove`), so no base disappears mid-clone. Each seed build or
verification runs in its own work root under `<store>/.work`, holding a lock there for as long as
its process lives. A root whose lock is free was abandoned by an interrupted build or verification:
`status` lists it, and the next `build` or `verify` tears it down first (its own machine, alias and
directory), keeping any root where a provider still runs. A pool never depends on its base after
the first start. Prepared bases change only how a pool's disks are first formatted,
so they speed up creating a pool (the first one, or one recreated during recovery), not starting
graphs inside a running pool. macOS APFS only: elsewhere `prefer` keeps the stock templates and
`require` refuses.

Protocol version 1 describes this development client. It is not a promised release API. This is
a bounded experimental application graph executor, not a qualified native Linux container adapter. The checkout-owned `node serve`
service and independent supervisors implement the WU04 contract (local `_docs/docs/plans/v5/wu04-contract.md`).

Journal connections wait up to two seconds for SQLite contention. SQLITE_BUSY or
SQLITE_LOCKED refuses with the closed code `journal_busy` and a fixed hint. A refused
transaction is rolled back, so the journal records nothing. For a mutation the hint is
"Node journal is busy; retry with the same operation ID." and the unchanged request with
that operation ID applies at most once. Reads and other paths without an operation ID use
"Node journal is busy; retry the unchanged request." Reconciliation may already have
removed the owned container before a refused commit; that cleanup treats an absent
container as success, so the retry is safe. The `node serve` scheduler skips a tick that
meets contention and tries again on the next one.

Its [versioned schema](node-protocol-v1.schema.json) precedes any TypeScript consumer. The
Compose subset (local `_docs/docs/plans/v5/compose-subset.md`) defines the importer and refusal boundaries. The
work-unit ledger (local `_docs/docs/plans/v5/work-units.md`) separates implementation from live qualification.

The submit_source request adds the immutable_source_jobs_v1 capability to the same node journal.
It requires an acknowledged working-tree revision, a separately published immutable snapshot and
an exact local image ID. Admission retains the source writer lock through the journal commit.
Execution rechecks the immutable tree before container creation and inside the container before
the requested program. Input is read-only; /output and /tmp are bounded writable tmpfs mounts,
with no network or managed credentials. This interface is in live qualification and does not
establish real-project readiness.

Restore history is diagnostic, not execution authority. Restores retain at most
8 recent previous receipts within a 1 MiB history file and mark truncated history
explicitly. Legacy `restore-1` through `restore-8` directories migrate only after
the replacement is durably published. Interrupted matching writes and partial
legacy retirement can resume; foreign contents fail closed. Current state, run
identity and named data remain outside history retirement. Archive/export retains
the bounded window rather than a complete lifetime log. Use the current candidate
for migrated private state; older experimental candidates do not understand this
history format. Stable v4 uses its separate state and is unaffected.

## How a `hack-vmm` provider update is built and qualified

[`provider-pins.json`](provider-pins.json) pins the `hack-vmm` provider archive,
the guest Docker engine, Alpine network tools, Caddy, and the BuildKit client by
version, SHA-256, and exact `size_bytes`. Hack builds the `hack-vmm` provider archive
(patched `libkrun`, `libkrunfw`, and the static `hack-vm-agent` binary, paired with
`hack-image-store`) deterministically using
[`scripts/build-vmm-provider-archive.ts`](../../scripts/build-vmm-provider-archive.ts)
and the recipe in [`provider-patches/hack-vmm.json`](provider-patches/hack-vmm.json);
see [`provider-patches/README.md`](provider-patches/README.md).

1. Review every change to `libkrun`, `libkrunfw`, `hack-vmm`, `hack-vm-agent`, the
   guest rootfs, or the guest engine against the runtime's contracts (machine
   configuration, vsock control protocol, disk templates, socket permissions, and
   egress/network policies).
2. Rebuild and verify the `hack-vmm` provider archive with
   `scripts/build-vmm-provider-archive.ts`, then update each changed pin's SHA-256
   and exact compressed `size_bytes` together in `provider-pins.json` and the
   embedded pin constants in `packages/runtime-core`. Keep `max_bytes` as a sanity
   ceiling. Update the expanded template digests in `disk_template::PINNED`, the
   network-tool packages if the guest Alpine release moves, and the audit lists in
   `config_audit.rs`. Guest commands search the guest's own directories before the
   engine share, so confirm no top-level engine binary shadows a guest system tool
   (`guest_search_order`).
3. Qualify the updated bundle on an Apple Silicon Mac in a fresh, private root:
   verify archive hashes and code signatures, `runtime setup` and `runtime probe
   --profile development`, prepared-base build and read-only overlay verification,
   offline pool startup, exact disk identity across stop/restart/down/up, network
   modes, the dependency-socket relay (bidirectional transfer and repeated
   connections across restart), Rosetta translation, HTTPS routing through Caddy,
   a web-plus-database project with SQL readback, and unclean-provider crash
   recovery. Compare timing and idle-footprint measurements against the baseline.
4. A home prepared under an incompatible pin refuses with `provider_pin_changed`;
   document that in release notes so users prepare a fresh candidate home. When a
   host-only library update keeps guest inputs identical and lists the prior pin as
   an in-place predecessor (`artifact::Predecessor`), `runtime setup` upgrades
   existing homes in place (`upgrade_available`).

## Provider owner receipt compatibility

An installed executor can [verify a running provider from a retained bundle](../../docs/diagrams/retained-provider.svg).
The installer pins the version receipt in the channel's selection record.
The receipt must bind the exact native home by device and inode and pin the
SHA-256 of that version's `bundle/hack-vmm`. A shared version must also name
the original home owner in both records. The runtime checks these private
records independently of which version the launcher currently selects.
An executor pinned under the channel's `versions` directory refuses a newer
provider, even if an online upgrade has selected it. A separate manual build
has no channel version and still requires all the installation and live proofs.
The live PID, native start time, UID, executable, machine and disks must still
match. The same bundle proof applies to clean-stop reserve admission. A new
boot clears the old process identity and uses the active provider.

Published next.38 always stages the agent named in `machine.json`. When
next.38 owns or shares the installed home, fresh creation and legacy
migration save its verified agent path for stopped rollback. This also
covers a home whose first machine is created after upgrading. A restart
does not rewrite an existing record. Keep the referenced bundles and
their installation records intact.

On a [cold boot after an upgrade](../../docs/diagrams/upgrade-cold-boot.svg),
Hack verifies the saved path against the same home and installation records
if it differs from the current agent. A newer saved agent can serve as
evidence after a quiescent rollback between versions that support per-boot
selection. Only the current executor's verified agent runs.
The current pin comes from the installation receipt or the selected bundle's
`SHA256SUMS`. A stable archive installs the guest checksum beside the agent
in `assets/native`. A runtime-only build uses the sibling `.vmm` manifest.
A source checkout can also use a standalone development agent.

The candidate launcher `hack-v5` pins its adjacent executor. To test a
runtime-only build with a separate CLI, invoke `hack-cli` directly with
the same absolute `HACK_NATIVE_BINARY` and `HACK_NATIVE_HOME` for every
operation, including stop. Matching guest bytes do not prove provider ownership.

The machine and agent digests bind this boot only. The provider verifies
the machine again under its lifecycle lock and installs the verified current
agent bytes as `/init` only after proving the old worker absent. This leaves
the saved agent path and retained disks alone. Guest setup independently
checks `/init` before using the storage. A running pool keeps its own agent.

The provider owner receipt is `<state root>/run/smolvm/owner.json`, the `Owner`
struct in [`src/provider/state.rs`](src/provider/state.rs). This section describes
what the code does today. There is no migration step, schema negotiation or
compatibility window beyond what follows.

- **Unknown fields refuse.** `Owner` and every receipt type nested in it (`CleanStop`,
  `ReclamationPolicy`, `ProcessIdentity`, `DiskIdentity`, `NetworkIntent`,
  `BridgeIntent`, `DependencySocketIntent` and `ProjectShareIntent`) use
  `#[serde(deny_unknown_fields)]`. A binary also cannot read an enum value it does not
  know, such as a new `Profile` or network mode. `state::read_bounded` turns any
  decode failure into `invalid_receipt` ("Invalid provider receipt; refusing
  adoption.") and changes nothing. Every runtime command that loads the owner goes
  through this read, `runtime recover` included.
- **Missing fields are accepted.** Every field added after the first prerelease is an
  `Option` or has `#[serde(default)]`, so a newer binary reads an older receipt.
- **`version` does not change.** Fields were added while `version` stayed `1`. Any
  other value refuses as `foreign_state`. The version number does not tell a reader
  whether it understands a receipt.
- **Some fields are always written.** `previous_guest_boot_id`, `reclamation`,
  `profile` and `network` are written on every save, as `null` or their default
  value when unset. `clean_stop`, `project_share`, `application_bridge`,
  `dependency_sockets` and `amd64_emulation` are written only when set
  (`amd64_emulation` only when `true`).

Schema history: every current field except `clean_stop` was present in
`v5.0.0-next.1`. `clean_stop` was added by
[#344](https://github.com/hack-dance/hack/pull/344) and first shipped in
`v5.0.0-next.6`. The owner schema is unchanged from `v5.0.0-next.6` through
`v5.0.0-next.8`. `amd64_emulation` (Rosetta 2 x86_64 translation for the pool's VM)
was added after `v5.0.0-next.8`. What this means in practice:

- **Upgrade works.** A `next.6` or later binary reads receipts written by `next.1`
  through `next.5`. Those receipts have no clean-stop marker, so their stopped pools
  do not get reserve-aware restart admission until the next clean `down` (see
  [Stopped normalized foreground restoration](#stopped-normalized-foreground-restoration)).
- **Downgrade after a clean `down` is refused.** A `down` that completes cleanly
  records `clean_stop` (`finish_quiesced_stop` in
  [`src/provider/lifecycle.rs`](src/provider/lifecycle.rs)). After that, `next.1`
  through `next.5` refuse every runtime command that loads this receipt with
  `invalid_receipt`, `runtime recover` included. Only a newer binary removes the
  marker: by writing any phase other than `stopped` (`phase`) or by starting a new
  boot (`Owner::begin_boot`). A later clean `down` writes it again. Those older
  binaries can read a receipt without the marker, such as a running pool's or one
  whose last stop was not a completed clean `down`. The [candidate guide](../../docs/guides/native-candidate.md#manual-candidate-upgrade-and-rollback)
  treats a prior binary refusing newer state as an unsupported downgrade. Keep that
  state as it is and do not edit the receipt.
- **A translation pool cannot be downgraded.** A pool started with
  `runtime up --amd64-emulation` records `amd64_emulation: true` before any provider
  effect and keeps it. Binaries from before that field refuse its receipt with
  `invalid_receipt`; they would also refuse its provider configuration, which now
  enables Rosetta. Pools that never opted in write no new field and stay readable.
- **Future fields follow the same rule.** Under this code, adding an always-written
  field means every earlier binary refuses every receipt the new binary saves. Adding
  a field that is written only when set means earlier binaries refuse only the
  receipts where it is set.

These rules apply to upgrades sharing an installed native home, manual bundles
selected with the same `HACK_NATIVE_HOME`, and successive builds of one checkout
that share its `.hack-local`. Independent homes have separate owner receipts.

## Named-volume integrity qualification

The ignored fixture
`foreground::native_test::same_boot_absent_relay::absent_relay_cleanup_retries_preserve_data_and_live_sibling`
uses a caller-owned running development pool and a pinned image containing
`/bin/sh` and `sleep`. Set `HACK_LOCAL_TEST_ROOT` to that private candidate home
and `HACK_LOCAL_TEST_IMAGE` to the loaded `sha256:<config digest>`. Compile the
all-feature library test with `--no-run`, then invoke its exact test name with
`--ignored --exact --nocapture --test-threads=1` under a 300-second external
watchdog. It starts two unique control-only graphs, lets one managed relay exit
normally, and checks explicit same-boot recovery after interrupted intent,
container removal, completed cleanup, and publisher retirement. Persistent data
and the live sibling must survive; substituted endpoint/lock/directory, receipt
bytes, and completed-retry process evidence must refuse. It removes only its own
graph resources on success, including an interrupted explicit volume removal and
idempotent retry, and never restarts the pool. On failure, inspect its
retained graph evidence before another attempt. This fixture does not qualify
application authentication, dependency listeners, browser routing, or publication.

The two ignored tests under
`foreground::native_test::same_boot_absent_relay::bridge_normalization` use the same
300-second external watchdog and a caller-owned capacity-two development pool.
Set `HACK_LOCAL_TEST_NATIVE` to the absolute current `hack-native` binary to run
the final positive recovery through its public CLI. The read-only ignored
`removed_fixture_has_no_engine_resources_or_selected_guest_helpers` child audits
an exact `HACK_LOCAL_GRAPH_RUN` afterward, including engine absence and the
selected guest process identities.
Their pinned image additionally supplies BusyBox `httpd`; the target has two
HTTP-probed services on an internal network. They qualify an exited bridge plus a
never-launched reservation, and separately a second originally live bridge that
exits after normalization selection. Exact pending-fence writes, socket unlink,
owner unlink, registry removal and completion are interrupted and retried. A
replaced reservation refuses. Named markers and a live **unbridged** sibling must
survive; both owned graphs are removed through guarded cleanup on success. These
fixtures do not qualify simultaneous bridged siblings or application/browser
acceptance. Inspect failed-run resources before allocating another fixture.

The ignored foreground-owner fixture
`foreground::native_test::stop14::fourteen_services_retain_named_data_across_cleanup_and_restore`
qualifies normal retaining cleanup of thirteen running services and one completed
job, then restores all fourteen with the original named-volume identity and marker.
It uses no application source, credentials or host listeners. It does not inject
a partial stop or qualify successor-boot recovery.

Prepare a separate development pool with the managed provider, engine and network
tools and load a pinned local Linux ARM64 image containing `/bin/sh`. The pool
must have no graph attempts. Set `HACK_STOP14_TEST_ROOT` to its private candidate
home, `HACK_STOP14_TEST_BINARY` to the matching current-source native CLI, and
`HACK_STOP14_TEST_IMAGE` to the loaded `sha256:<config digest>`. Compile the
all-feature library test with `--no-run` first, then run this exact ignored test
with one test thread under a 240-second external watchdog. Failure retains the
graph, data and foreground owner for explicit inspection; do not rerun it against
that pool or replay an uncertain stop. Success removes only its graph resources;
stop the owned pool separately with the managed runtime command.

The ignored fixture
`foreground::native_test::partial_stop::exact_partial_stop_recovers_only_on_immediate_successor_boot`
requires another fresh, prepared pool and the same pinned shell image. Set
`HACK_PARTIAL_STOP_TEST_ROOT` and `HACK_PARTIAL_STOP_TEST_IMAGE`, compile the
all-feature library test first, and run the exact ignored test with one thread
under a 300-second external watchdog. A test-only socket accepts one exact
container stop request and closes without a response; all other selected stops
use the verified guest engine. It verifies pending cleanup and refuses same-boot
and stale-receipt recovery, then performs one managed boot rollover and exact
receipt-selected recovery. Target and stopped-sibling volume identities and
markers must survive. Success removes only the two owned graphs and stops the
pool; failure retains their sources, data and owner evidence for inspection.
This is a controlled transport failure, not a reproduction or diagnosis of an
unexplained real-world stop timeout.

The ignored Apple Silicon macOS fixture
`owned_named_volume_integrity_survives_container_restart` writes a synthetic
64 MiB corpus into one owned named volume. It fsyncs files and directories,
atomically replaces one file, and checks independent block and whole-file hashes
against a Rust-generated manifest across two managed container-only stop/start
cycles. Provider boot/process/disk, container and volume directory identities must
remain unchanged. A disposable one-byte corruption must fail the verifier at the
expected block and also change the independently read whole-file digest.

Prepare a new mode-0700 candidate home outside repository and application homes
using the [native candidate setup](../../docs/guides/native-candidate.md). Only the
preparation operation lock may preexist; prior runtime or graph state is refused.
The fixture boots its own isolated development VM, publishes no host ports and
uses no application source or credentials. Set these explicit inputs:

- `HACK_VOLUME_INTEGRITY_ROOT`: the new, prepared candidate home.
- `HACK_VOLUME_INTEGRITY_IMAGE`: an exact Linux ARM64 Bun image content ID
  (`sha256:<config digest>`) containing `/usr/local/bin/bun`.
- `HACK_VOLUME_INTEGRITY_IMAGE_ARCHIVE`: its local Docker image archive.
- `HACK_VOLUME_INTEGRITY_IMAGE_SHA256`: the archive's SHA-256, distinct from the
  image content ID or registry manifest digest.

Compile the test first with the same Cargo selection and `--no-run`, so compilation
does not consume the runtime deadline. Run once under a 300-second external
watchdog that forwards ordinary cancellation to the exact owned test process;
do not force-kill a VM or replay uncertain effects:

```sh
mise exec -- cargo test --locked --manifest-path packages/runtime-core/Cargo.toml \
  --target-dir .hack-local/target --jobs 2 --lib \
  provider::graph::shutdown::native_test::integrity::owned_named_volume_integrity_survives_container_restart \
  -- --ignored --exact --nocapture --test-threads=1
```

Success verifies graph resource removal and stops the VM. Assertion failure retains
the fixture volume for inspection and attempts managed shutdown; external
cancellation can skip unwinding, so inspect owned state before any recovery. Hash,
identity and phase evidence is private candidate review data, not tracked source.
Same-boot reads may use guest page cache: this fixture does not qualify VM-shutdown
durability, crash/power-loss safety, framework concurrency or application readiness.

## Foreground graph dependency owner (candidate macOS path)

Compose foreground graph owners run outside the terminal process group even
without hooks; `process::publisher_command` gives each host port/route publisher
its own group. Terminal group SIGINT cannot retire a publisher ahead of the
owner's authenticated cleanup. Portable process tests exercise a real group
signal; a macOS cross-check is compilation evidence, not real-VM acceptance.

### Per-run owner roots in `/private/tmp`

Each foreground run gets a short private owner root, `/private/tmp/hkgf-<24 hex>`
(hash of state root and run), and each relay owner process gets
`/private/tmp/hkro-<24 hex>` (hash of state root, owner, boot, run and the owner
process's identity). The path is fixed and short because macOS limits a socket
path to 104 bytes; the retired socket name inside `hkgf` already reaches 88.

The runtime does not delete either root today, on exit, cancellation or a crash.
That is deliberate for `hkgf`: its `operation.lock` inode, retirement journal and
retired socket/owner names are the evidence that restore, `--remove-data` and
dead-owner recovery read, and those paths refuse when the root is gone. Only the
explicit absent-publication recovery (for a publication lost entirely, for example
across a host reboot) proceeds without it: it creates a lock-only replacement root.
What a root left behind does to the next start:

| Left behind | Next start of the same run |
|---|---|
| `hkgf` with only the lock and retirement records (clean exit) | Reused: a new publication binds when the lock is free and `control.sock` and `owner.json` are absent. A pending missing-lock intent still refuses. |
| `hkgf` with `control.sock` and `owner.json` (crash) | New publication refuses; `hack down --recover` retires the dead owner from these files. |
| `hkgf` with files but no lock | Only the explicit missing-lock retirement recovers it. |
| `hkgf` absent | A new publication creates it; restoring a retained run refuses until explicit absent-publication recovery runs. |
| `hkro` of an earlier process | Never reused: each owner process derives a new root. Recovery reads it through the receipt's recorded control root. |

So leftovers accumulate: one `hkgf` per run and one `hkro` per owner process.
Removing a root is safe only once nothing can read it again: for `hkgf`, after the
run's receipt is gone (not merely stopped with retained data); for `hkro`, after
the receipt no longer records it as its control root. That product cleanup is not
implemented yet and needs real-VM evidence for crash and cancellation paths.

Tests that create an owner root hold an `OwnedTmpRoot` guard (`src/owned_tmp_root.rs`),
which removes it even when the test panics and refuses any path that is not one of
these two shapes. A source check, run on every platform, fails when test code names
an owner root without the guard or an auditable `// owner-root: <reason>` marker.
Native tests that start real owners still leave the roots their product runs create.

Same-boot dead-owner cleanup also accepts the unchanged ready receipt and Pending
relay enrollment left when an older publisher exited before cleanup. The old
coordinator must be EffectStarted for the exact dead owner, graph, operation,
effect and saved bridge/environment inventories. Recovery pins its bytes in a
new version3/4 intent (present/absent relay respectively); version1/2 recovery
records remain unchanged. After an audited later boot, the frontend
selects `recover-cleanup` followed by publication retirement. Its new version2
intent pins the legacy Ready/Pending coordinator; ordinary version1 predecessor
recovery records remain unchanged. The old coordinator is retained without an ACK or
admission replay. Publisher shutdown keeps the native PID/birth/UID/executable
and socket/inode proofs; guest effects follow confirmed publisher exit, held
dead-owner witnesses and independently rechecked inventories. Changed evidence
refuses. This does not add VM-loss detection or infer authority for an unrecorded boot.

If an interrupted foreground owner leaves private dependency socket paths after
the provider has stopped, normal `hack up` still refuses to adopt or replace them.
`hack-local runtime dependency-socket-recovery --json` selects only owned, unlistened
socket inodes in that stopped pool and returns an exact SHA-256 selection. After
review, `hack-local runtime recover-dependency-sockets --expect-sha256 <hash> --json`
retires just those inodes. The operation holds the provider lock, journals its
selection before the first unlink, and can resume a partial unlink against the same
identities. A live listener, changed inode, nonprivate path, unconfirmed stopped
state or changed provider identity refuses recovery. VM disks and graph data remain.
This is cooperative same-user recovery for a stopped pool, not adoption of an
unreceipted active relay or proof of application readiness.

For an already-running VM whose retained graphs are all stopped, the separate
`hack-local runtime quiescent-dependency-socket-recovery --json` command selects
legacy unreceipted socket inodes without rebooting. Explicitly apply its selection
with `hack-local runtime recover-quiescent-dependency-sockets --expect-sha256 <hash> --json`.
This mode holds a pool publication gate before foreground retirement locks and the
provider lease. It pins the exact provider receipt, host/guest boot, every retained
graph receipt and volume identity, and requires absent compute, no foreground
publisher, no dependency assignment and no untracked guest containers. It rechecks
that proof before each inode-selected unlink and journals the selection separately
from stopped-pool recovery so partial retries retain their original scope.
An incomplete journal, live listener, replacement path or changed proof refuses
recovery. Owner bytes, source-rebind witnesses, retained data and the running VM
remain unchanged. This is explicit cooperative legacy cleanup, not proof of the
original socket creator or a security boundary against another same-user process.

TERM and INT are checked during initial graph startup, including readiness waits
and before new service effects. Cancellation enters owned cleanup while preserving
persistent data. Checks occur between bounded operations; an in-flight operation
is not interrupted or retried, so its remaining duration contributes to shutdown
latency. Cleanup runs after the startup cancellation check has been disarmed.

After confirmed foreground cleanup and clean owner retirement, explicit
`graph cleanup --run-id <id> --remove-data --json` can remove retained data. The
operation holds the foreground publication lock, rechecks retirement and resource
ownership, and records volume identities before removal so an interrupted attempt
can resume against the same resources. Completed same-boot recovery is supported
with exact completion and archived publisher evidence; the removal intent pins its
proof source so a retry cannot switch to a different recovery generation.
Active owners still handle their own cleanup;
stale owner artifacts, uncertain cleanup and changed identities refuse removal.
Ordinary volume identity is captured when removal is admitted; shared caches also
retain their existing provenance and shared-resource protections. Persistent data
is never removed merely because startup was cancelled.

Compose review recognizes a bounded local HTTPS declaration: `caddy` lists up to
eight unique DNS names, `caddy.reverse_proxy` is exactly `{{upstreams PORT}}`, and
`caddy.tls` is `internal`. The plan records normalized hostnames and the target port
as `routing`; arbitrary directives, partial declarations and interpolated values
remain refused. Execution requires explicit internal route enrollment: each
selected route must have `Healthy` readiness and a matching native HTTP probe on
its declared upstream port. The graph receipt persists the exact normalized
hostnames and upstream port; this records intent, not an active publication.
For an enrolled route, explicit bridge publication must use Unix transport, the
same upstream port, and the complete declared hostname set after normalization;
omitted, duplicate or additional names and host TCP publication are refused.
Unrouted services retain the existing explicit bridge publication behavior.

The library's `foreground::serve_with_routes` accepts an explicit reviewed
service-to-bridge-slot map. It owns publisher children, checks readiness against
the exact run/reservation and live child, observes exit through kqueue, reaps old
publishers during restore, and completes cleanup before acknowledging retirement.
This is a source-qualified supervision API, not native forwarding or TLS proof.
`graph serve --route-slot service=index` explicitly selects publication slots for
reviewed routes. `service=auto`, used by the candidate frontend, reserves the entire
requested set under the provider mutation lock and persists it together; exhaustion
does not leave a partially allocated set. Other graph actions do not accept this flag. Relay control-owner
identity is now run-scoped so distinct foreground graphs no longer select the same
control root by construction. These CLI/identity changes are source-qualified;
two concurrent routed graphs still require native acceptance. A bounded native
reference control qualifies one graph with two networks and two declared hostnames:
both forward real HTTP over Unix publication, followed by authenticated cleanup,
foreground exit and independently verified resource absence. This does not qualify
real application routing, TLS, two routed graphs, restore, publisher-exit/partial
startup failure, owner-crash recovery, scale or performance. No global Caddy
configuration or trust installation is performed by this contract.

The bundled candidate frontend uses a detached, pool-bound HTTPS helper with one
durable lease per ready graph. The helper is launched from the exact candidate
executable and pins the runtime and Caddy artifacts. Disconnecting an application
does not release its lease. Release independently checks that application's graph,
bridges and hostname claims; the last release closes admission before retiring
the HTTPS processes. Finalization receipts bind the complete helper generation and
lease identity so recovery for one application cannot retire another's listener.
Missing or inconsistent owner evidence refuses automatic adoption. A killed helper
can leave children and receipts requiring explicit recovery; this is not automatic
crash reclamation. Compiled candidate and native multi-application checks remain
separate from the finite lifetime model and injected process tests.
An interrupted initial helper creation before intent publication also requires
explicit recovery. Small release and retired-generation receipts are retained for
retry; automatic receipt collection is not part of this implementation.

The graph compiler accepts up to 32 owned networks and records each
service's ordered attachment selection. Endpoint inspection uses the declared
primary network and verifies every attachment; changes to secondary attachments
invalidate multi-network publication generations. Legacy single-network receipts
retain their generation format. Native multi-network and HTTPS application
qualification remain separate acceptance gates.

`graph dependency-plan --dependencies FILE --json` reviews an explicit, non-secret
JSON selection and returns `dependency_plan_id`. The selection schema is:

```json
{
  "version": 1,
  "plan": "<64 lowercase hex graph plan ID>",
  "artifact": "/absolute/path/to/reviewed/hack-relay-guest",
  "artifact_sha256": "<64 lowercase hex artifact digest>",
  "dependencies": [
    {
      "service": "web",
      "binding": "database",
      "slot": 0,
      "guest_port": 5432,
      "host_pid": 12345,
      "host_port": 15432
    }
  ]
}
```

Replace the placeholders with reviewed values. The selected host process must own
an exclusive IPv4 loopback listener. Review pins its native process/listener
generation; changing the configuration or replacing a listener invalidates the
returned dependency plan ID. The guest artifact digest is verified before runtime
creation. No credential is a valid configuration field. Keep generated selection
files outside the reviewed project: writing a new file into its inventoried source
after planning invalidates the executable plan. `graph serve` validates executable
inputs before creating relay owners and revalidates again at graph admission.

An optional `host_executable` absolute path on each binding pins the exact
same-user executable as well as the PID and listener. The frontend can obtain the
current PID with `graph dependency-discover --host-port PORT --executable PATH
--json` after lifecycle hooks, then place that PID and executable in the reviewed
selection. Discovery refuses a missing, ambiguous, wildcard, shared or
wrong-executable listener. It does not authorize a port by itself; `dependency-plan`
and `serve` recapture the selected process and socket generation.

For a listener started by a process the frontend owns, `graph dependency-discover
--host-port PORT --ancestor-pid PID --json` returns the one same-user exclusive
listener on that port only when it is the selected owner process or descends from
it within eight ancestry links, with its executable, depth and the owner's native
start time. A listener outside that tree refuses as `host_endpoint_owner`; a
missing or ambiguous one as `host_endpoint_identity`. The frontend then selects
`host_executable` and `host_supervisor_depth` plus `host_ancestor_pid` and
`host_ancestor_start_micros`; review refuses any other anchor at that depth.

Run `graph serve` with the usual `graph run` project/file/plan/run/readiness options,
plus `--dependencies FILE --expect-dependencies ID`. It remains foreground, prints
one compact `graph_foreground_ready` JSON line after startup, and prints its final
receipt on exit. Keep that process supervised. This is not detached startup.

An active ready foreground graph supports explicit
`graph refresh-dependencies --run-id RUN --json`. The private control connection
authenticates the live owner, which derives the current plan and receipt generation
and rechecks them before effects. Refresh follows only originally admitted
`host_executable` selectors whose replacement has the same executable, host port
and unchanged same-user supervisor identity. Fixed-PID drift, missing or ambiguous
listeners and replaced supervisors refuse. The admitted service/binding/alias/port
and shared-slot layout cannot change through this operation.

Refresh retires affected grants before replacing their relay generation; successful
completion retains application container and volume identities. An unchanged
selection is a verified no-op. The public response contains `ok`, `run`, `plan`,
`owner`, `namespace`, the current 64-hex `generation` and bounded unique `changed_slots`;
it contains no credentials. A partial transition retains its journal and fences
admission rather than replaying effects. Inspect the owner and use owned retaining
cleanup/restart for recovery; never remove managed evidence to bypass refusal.

The native frontend requests refresh once before `exec`/`run` selection or private
environment preparation, with a 180-second request budget. A lost or malformed
reply refuses command admission without replay. Read-only `ps`/`logs` do not initiate
refresh. Authenticated relay traffic can notify the owner of endpoint drift, causing
a bounded refresh attempt without idle polling. The first affected application
request can fail and is never replayed; subsequent traffic requires a verified
replacement. Restart preflight remains an immediate ownership check.
This operation does not renew startup environment allocations or adopt a new
supervisor, and source/unit checks alone do not qualify real tunnel recovery.

For read-only project mounts, publish the reviewed project with
`project publish-source --project DIR --file FILE --expect-plan PLAN --json`, then
pass its returned revision as `--source-revision` to the graph command. Graph
admission uses that immutable publication and verifies its namespace, source
selection, runtime incarnation and guest content under the runtime mutation lease.
It does not require a mutable `sync-source` acknowledgement. Source-job submission
retains its separate working-tree acknowledgement requirement.

With the experimental `environment-launcher` feature, `graph serve` accepts
`--environment-stdin`. A trusted caller supplies one JSON envelope over an inherited
pipe or local stream socket and closes it to signal EOF. Files, terminals, TCP
sockets, missing EOF, duplicate fields and oversized input refuse. Never put values
in selection files, arguments, logs or source control. The envelope fields are
`version: 1`, the exact reviewed `plan` and `run`, `lifetime_seconds` (1–300), and
`services` mapping service names to their declared bare/null environment keys.
Only explicit values are delivered; no host environment is read implicitly.

Input is bounded to 256 KiB total, 32 services, 256 keys and 32 KiB encoded payload
per service. The five-second input deadline requires EOF. The delivery lifetime
starts before input reception and is never renewed by compilation or staging.
Missing/extra service keys, ownership conflicts and expiry refuse before relay
construction; fresh admission revalidates project inputs. The existing guest tmpfs
and startup launcher deliver values under the selected UID/GID. Cleanup retains
value-free allocation identities and verifies the selected tmpfs has been retired.

Envelope `version: 2` additionally requires a nonempty `files` map from service name
to one to four members, each `{"name", "target", "mode": "0400", "content_b64"}`. A
version 1 envelope with `files`, a version 2 envelope without them, and unknown or
duplicate member fields refuse, so an older runtime refuses file delivery instead of
dropping it. Names use the service-name alphabet. Targets are absolute, normalized
container paths outside `/proc`, `/sys`, `/dev`, `/run` and `/var/run`; within one
service they are unique and never nest. Each member holds 1 to 16 KiB of decoded bytes,
and the encoded values plus every member of a service share the 32 KiB payload budget.
A service may receive files without values. Members are decoded into zeroized memory,
staged in the same per-container tmpfs allocation as `values.json` (directory `files`,
root-owned 0700; each member owned by the container's numeric UID with mode 0400), and
bound read-only at their targets. A compiled mount or tmpfs target that equals,
contains or sits under a member target refuses before effects. Members carry no
separate deadline: they live as long as the allocation, which is the container's, and
are retired with it by the existing allocation cleanup. A service with values keeps the
launcher contract: a numeric user, a non-empty selected process and an exec-form
`CMD` health test. The selected process is the image or Compose `Entrypoint ++ Cmd`
(with no entrypoint, `Cmd` alone), and a `CMD-SHELL` test becomes the exec form
Docker runs (the image `SHELL`, default `/bin/sh -c`). Executables may be bare
names such as `docker-entrypoint.sh`: the launcher resolves them through the
container's PATH after applying the environment, as Docker does. Host-dependency
services get the same materialized process behind their release barrier. Every
wrapped service is checked before any runtime state is reserved; a refusal keeps
its code and lists each service and closed field (`entrypoint`, `healthcheck`,
`user`, `stop_signal`, `mounts`) in `process_refusals`. A files-only service keeps its own process and needs only a numeric image
or Compose user. Live-owner restore and normalized serve-restore deliver fresh members
into new allocations. `graph exec` and one-off runs refuse envelopes with files; files
already in a running container are never re-delivered or renewed.

Expiry prevents new staging or execution; it does not revoke an already-running
process's environment. Ordinary environment-bound restart/restore still require
fresh-delivery support. This interface does not provide AWS credential acquisition,
SDK refresh or configuration-file compatibility. The internal fresh-delivery restore
entry point accepts the original ingress deadline, preserving it through compilation
and staging; it does not renew an expired allocation.

For a control-only foreground graph (no host dependency bindings), select the exact
`plan` and `generation` returned by `graph owner-status --run-id RUN --json`, then
use `graph owner-restore --run-id RUN --expect-plan PLAN --expect-generation GENERATION
--environment-stdin --json` with a fresh private envelope on stdin. The live owner
validates input, source and generation before cleanup without data removal, then
recreates compute using new environment allocations. It retains its control socket
and checks owner liveness during restore. Generation and expiry are rechecked under
the cleanup mutation lease. Nonempty host bindings refuse before cleanup. A lost
reply is not permission to retry: inspect current state and make a new explicit
selection. Failure after cleanup can leave stopped or failed retained state requiring
recovery. The ignored native test
`foreground::native_test::private_owner_restore_preserves_data_and_retires_values`
qualifies the control-only small reference fixture through the actual CLI/socket.
Actual application restore and host-dependency replay remain separate open gates.

The CLI uses the shared bounded parser in `provider::managed_environment` directly.
Its private forwarding format binds exact plan/run and an
absolute same-host, same-boot monotonic deadline; conversion can shorten but never
renew the original lifetime. It uses the same clock as Rust `Instant` (Apple uptime
raw, otherwise monotonic), a fixed 64 KiB zeroizing output buffer, and the existing
duplicate/key/service validation. Transport callers must authenticate the peer and
operation before decoding and erase the raw input. This format is not a persisted
credential or authority to restore; the authenticated foreground request also binds
the expected current execution generation.

Guest environment storage has a shared ceiling of 512 concurrent allocations,
each with a 64 KiB tmpfs limit (32 MiB
combined filesystem capacity, excluding kernel overhead). Partial paths also consume
capacity. Graph admission checks the complete requested batch under its runtime
lease before graph effects; staging checks again. Verified retirement frees guest
capacity, while immutable intent history retains its separate 4096-entry bound.
Graph cleanup uses that same history capacity, counting active and archived
records together, so repeated restores cannot exceed a smaller cleanup-only
ceiling after allocation succeeds. Matching ownership, container bindings and
unambiguous records are still required.
Retired graph history is compacted under the engine mutation lease where no retained
effect identity still binds the run's environment inventory: right after an ordinary
(non-relay) `graph cleanup` commits, and in every graph restore (foreground
`owner-restore` redelivery and fresh-owner `serve-restore`) after all prior slots are
re-retired and the acknowledged stopped receipt is superseded on disk, before the new
generation allocates. Enrolled relay cleanup (`graph cleanup` of a relay-owned graph,
or owner shutdown) does not compact, because its acknowledged effect is re-verified
against the inventory; its last generation stays active until the next restore or
archive. Each compacted record must match a receipt container that is absent and a
guest slot that is absent, or nothing is written. Exact intent digests move into one
value-free per-run tombstone in `run/environment-lease-tombstones`, bound to the VM
incarnation, and only then are the active records unlinked. Prior boots fold into one
sealed summary each; the current boot keeps per-slot reservations (at most 16384, about
1170 generations of a 14-service graph in one boot). A retired slot or any slot of a
sealed boot is never recorded, delivered, retired as live or counted again. Restore and
cleanup therefore scan only the active generation, and repeated restores no longer
consume the 4096 active-record budget; tombstone reads still grow with the current
boot's per-slot reservations until the next boot seals them.
Pending, live, changed, misbound or foreign-incarnation records refuse compaction,
and other runs' records are untouched. A refusal never fails or reverts the cleanup
or restore that triggered it: the records stay active as exact evidence and the next
cleanup, restore or archive retries; a run that keeps refusing eventually meets the
active-record budget's `environment_recovery` admission refusal. An interruption is
resumed by the next compaction or by archive; exact residue reads as retired, changed
residue refuses. Tombstones are retained permanently as slot-ID reservations, like
standalone retention exports: archive and prune do not remove them, so the directory
holds one file per environment-attached run: about 160 bytes per current-boot
retired slot plus one summary per sealed boot, capped at 4 MiB and refused, never
truncated, beyond that.

The three ignored owned-VM tests in `provider::graph::environment_crash_test`
(`managed_driver_loss_preserves_cleanup_and_requires_fresh_restore`,
`cleanup_driver_loss_recovers_uncommitted_absence_and_retires_leases` and
`interrupted_environment_archival_exports_and_prunes_without_replay`) kill an owned
helper child at a fault point and check recovery. They need a caller-owned, freshly
started Development pool and a loaded pinned Linux ARM64 Bun image that provides
`/usr/local/bin/bun` (for example `oven/bun:1.4.4-slim`). Set `HACK_LOCAL_TEST_ROOT` to
the pool's candidate home and `HACK_LOCAL_TEST_IMAGE` to the loaded
`sha256:<config digest>`. Build the library tests with `--features environment-launcher`
using the pinned Rust and Zig 0.15.2 (`cargo test --features environment-launcher --lib
--no-run`), then run each exact test name with `--ignored --exact --nocapture
--test-threads=1` under a 300-second external watchdog. A failure prints the helper
child's output. The archival test cleans up without the trailing compaction, the state
an enrolled relay cleanup or a refused compaction leaves, because archive moves only
records that are still active.
No retained evidence is automatically deleted to admit new work. This environment
budget does not increase the runtime's separate container, CPU or memory limits and
does not establish 32-branch qualification.
Owned ingress buffers/values and prepared payloads are zeroized, but complete host
memory erasure is not claimed: scoped compilation still makes ordinary string copies,
and the JSON parser can use internal scratch storage for escaped strings.

Reviewed public Compose environment values populate Docker `Config.Env`, including
empty values and interpolation from the explicit non-secret input map. Omitting a
public override preserves image defaults. Bare/null keys use managed delivery;
managed values never populate Docker environment metadata, and conflicting ownership
is refused. The caller must classify values correctly rather than place secrets in
the public input map.

Container verification compares the exact pinned-image defaults plus public
overrides, independent of order; missing, changed, duplicate or unexpected entries
are refused. The private launcher replaces inherited values only inside the process.
If an image already defines a managed key, its public image default remains visible
in Docker metadata; the delivered private value does not.

A second CLI uses `graph owner-status --run-id RUN --json` or ordinary
`graph cleanup --run-id RUN --json`. Cleanup for an enrolled startup goes to its
pinned private owner; missing or replaced ownership requires explicit recovery and
never falls back to ordinary unenrolled cleanup. A disconnected status client does
not terminate the owner. TERM/INT requests cleanup; a signal during startup is
handled after the bounded startup operation returns, before publishing readiness.

The selected graph services must enable init and use an explicit numeric UID/GID.
A binding may optionally include `aliases`, up to eight exact canonical DNS names.
Every Compose `extra_hosts` name must select exactly one binding for its service,
with `host-gateway` as its declared target. Unsupported targets or incomplete alias
coverage refuse before owner creation. Interpolation uses only the supplied input
map, including literal `:-` defaults and `:+` alternatives; it never reads ambient
host environment values. Reserved localhost aliases and mounts overlapping
`/etc/hosts` or `/etc/nsswitch.conf` refuse for named routes so project mounts cannot
replace the selected name-resolution files.

Aliasless bindings retain `127.0.0.1`. Named bindings use `127.0.0.(slot+2)` and
publish those exact addresses through container extra hosts. Applications keep the
original hostname and selected port; the relay does not terminate TLS or rewrite
Host/SNI. Separate bindings can therefore use the same destination port. Ports below
1024 require an isolated graph network namespace, the explicitly lowered capability
profile (`CapDrop: ALL` plus the reviewed `CapAdd` set, never an implicit engine
default) and the container-only `net.ipv4.ip_unprivileged_port_start=0` setting. An isolated native
fixture verifies nonroot port 443, original Host/SNI, certificate rejection and
cleanup. Actual application hostname/TLS acceptance remains open.

Each service may select multiple named bindings. Slots are unique across this owner,
and listener address/port pairs are unique within each service. One application/health gate opens
only after all of that service's selected listeners have been provisioned for the
same container generation. Startup or cleanup failures preserve uncertain evidence.
Explicit cleanup errors keep the owner available for retry; an already-started
uncertain mutation still requires its existing independent confirmation path.

The current owner handles one graph attempt. Detached ownership, enrolled
restart/restore, owner-death recovery and real
application qualification remain open. Private stable lock directories are retained;
they are not evidence of a live owner. Earlier experimental single-binding startup
receipts are explicitly refused by the named-binding schema; use the corresponding
older candidate for their cleanup. Stable v4 state is separate and unaffected.


### Dependency cache bindings

An installer service can declare `hack.dependencies.cache-volume`,
`hack.dependencies.lockfiles`, and `hack.dependencies.runtime-files`. The selected
named volume must be declared and mounted by that service. Cache initializers need
`completed` readiness; successful container start alone is insufficient. A verified
source publication and pinned image are required before cache admission.

For named volumes nested beneath a read-only source mount, capture/publish/verify
include empty mountpoint directories in the hashed source manifest and archive.
Ignored directory contents remain excluded, and the host checkout stays unchanged.
Conflicting files or symlinks and excluded source roots refuse publication; graph
admission also rejects older artifacts missing the required mountpoint directories.

Compatible graphs share a cache only when repository scope, logical volume, image,
Compose configuration, declared input contents and resolved public execution inputs
match. Linked worktrees use their verified common Git directory as repository scope.
Declare installer scripts in runtime files when their contents affect installation.
Explicit missing lockfiles and symlink inputs refuse admission. Source changes outside
the declared inputs do not independently change cache identity.

Cache provenance is separate from the cache fingerprint. New graph receipts record
whether a cache was created by this run or adopted, together with its observed
volume identity. Legacy receipts without provenance remain usable but provide no
evidence of fresh initialization. Successful initializer evidence requires a verified
container exit and unchanged cache identity; start or graph readiness alone is not
sufficient. Restore preserves historical evidence rather than renewing it for a
cache-hit execution. These records do not enable automatic eviction or reclamation.

Ordinary cleanup retains data. `graph cleanup --remove-data` releases a shared cache
reference rather than deleting that cache; graph-owned persistent volumes retain their
existing explicit removal behavior. Storage inventory reports shared references and
never presents reference release as physical deletion. The current runtime limits
admission to 64 cache volumes; automatic cache collection and byte/age retention are
not yet implemented. Application installer locking, interrupted installation and real
package installation still require qualification independently of these bindings.

Explicit package egress can be requested when creating a separate candidate pool:
`runtime up --profile development --allow-host registry.example.com --allow-host packages.example.com`.
Low-level omission preserves legacy isolated creation and existing intent; normal
native development selects `--internet` explicitly. The opt-in host mode accepts
at most 32 canonical DNS name inputs;
existing pools preserve their intent on omission and refuse a changed configured
host set. The `hack-vmm` virtio-net provider resolves names during creation.
The candidate validates and pins that initial public-address configuration before
boot, then audits its retained configuration. That audit is **not** a static runtime
allowlist: the provider also permits DNS descendants of each configured name and learns
addresses from permitted DNS answers for a bounded TTL (60–3600 seconds).

Every candidate provider invocation for this mode enforces the strict egress floor
in its clean environment. The provider's strict floor
blocks private, gateway, loopback and metadata destinations even when learned from
DNS; the weaker local default is not used. This launch policy does not retroactively
change an already-running provider. Source review and configuration checks require
fresh native allowed/denied destination controls before credentials are delivered.

Outbound Docker bridges require recorded internet or approved-host capability. Their
internal/outbound property is recorded and checked through inspect, restart,
restore and cleanup; existing external Docker networks are never adopted. NAT is
enabled only for explicitly networked pools, without an implicit host-gateway
mapping. Existing internal graph networks remain internal. Egress is an IP/DNS
policy, not TLS identity or per-port authorization: applications must still verify
TLS, and shared CDN addresses do not provide hostname-level isolation by themselves.
Credential delivery remains a separate managed-environment contract. This source
integration requires a native allowed/denied destination qualification before
claiming real package installation support.


For active dependency-cache services, project `.npmrc` configuration is reviewed
separately from source selection. Only HTTPS registry locations, exact registry
`${ENV_NAME}` token references and `always-auth` are accepted; literal credentials
and unrelated npm options are refused without including values in errors. Capture
adds the canonical template to the immutable source artifact, and admission verifies
the template against the reviewed plan. Mount permissions remain a separate graph
contract; capture does not grant writable source access.
The original host file is never copied wholesale or modified. Registry configuration
changes invalidate the plan and dependency-cache identity. Required token values
must arrive through service-scoped private environment delivery and are excluded
from public container environment configuration and published source artifacts.


A reviewed foreground selection may explicitly contain `dependencies: []` for a
managed-environment service that has no host dependencies. It still binds the plan
and retains the foreground owner/control lifecycle. No dependency sockets or guest
relay helper are required in this mode; persisted control-only receipts distinguish
it from incomplete legacy relay state. Independent cleanup verification refuses
both surviving guest paths and dangling links rather than reporting them absent.


A service may use up to the graph's existing 4 GiB memory ceiling, allowing a
bounded dependency installer to request 3 GiB. Combined service reservations still
must fit 4 GiB and four CPUs; increasing one service does not increase the aggregate
budget or bypass host/VM admission.

Named volumes support the standard long-form `volume: {subpath: relative/path}`.
The path must be a canonical relative directory (no traversal, empty components,
interpolation or control characters). Multiple targets can select distinct
subdirectories of one shared dependency cache; they still count as one volume.
Their reviewed layout participates in cache identity and exact container config
verification. Source mountpoint placeholders remain part of the immutable source
publication; source directories are never made writable.

Before any graph container is created, required subdirectories are prepared only
in a freshly created, empty, independently verified owned volume. Existing/shared
volumes are validated without repair. Interrupted preparation can resume only
with a matching private host-side pending record, the same owned volume creation
identity and directory inode, no container references (including stopped containers),
and an otherwise empty tree containing only the reviewed directories. Preparation
holds a bounded guest directory lock; completion is durably recorded before any
graph container creation. Completed records never authorize repair of missing data.
The create-before-record gap, torn journal writes, symlinks, unexpected contents,
and identity changes refuse recovery. Records are retained while volumes exist;
ordinary owned-volume deletion reclaims its matching record only after verified
volume absence. Shared caches keep their records. The private journal inventory
is bounded to 256 entries; cache-wide GC remains a separate gate.
No helper container is created. Subpath mounts disable Docker
copy-up; newly created directories use root-owned mode 0755. Applications requiring
other ownership or image-populated volume content need a separate explicit contract.
Root-only volume mounts without subpaths keep their existing behavior. Native
workspace installation and engine subpath confinement require separate qualification.

An image that declares `VOLUME` targets is admitted on a Compose-file graph only when
each declared target is covered by exactly one explicit mount, and that mount is a
whole (no subpath), writable named volume owned by the same graph receipt. A missing,
duplicate, read-only, bind, subpath, tmpfs or dependency-cache cover refuses with
`graph_image_volume_uncovered` before any container is created; a foreign OS,
architecture or image identity still refuses with `graph_image`. Start, restart,
restore and one-off share the same predicate, and it reads only reviewed
configuration, so plan and receipt identities do not change. The engine therefore
never allocates an anonymous volume for a graph. Because these covers have no subpath,
Docker copy-up gives a freshly created, empty owned volume the image directory's
contents, owner and mode; a retained, non-empty volume is mounted unchanged. Copy-up
runs before a read-only mount applies, so a read-only cover would still receive image
content, which is why it refuses. No
capability is added: an image entrypoint that starts as root and changes ownership
(`chown` followed by a user switch) still fails under the dropped capability set, so
declare an explicit numeric `user:` matching the image's data user instead. A graph
may own at most 16 volumes, dependency caches included, beside 32 networks and 32
services.

Fresh `graph run` or `graph serve` may explicitly select
`--release-initializer-cache <service>` (repeatable). The service must be a reviewed
dependency-cache bootstrap initializer with completed readiness. This optional
policy releases guest page/dentry caches after the first verified successful
initialization of a cache created by that graph; it never deletes package files.
Default behavior is unchanged. Adopted/legacy caches are ineligible, and restore
and restart retain historical outcomes without repeating the release.

The graph receipt's `initializer_cache_release` records selection and the outcome.
Before dependents start, the runtime verifies initializer and cache identities,
other graph journals, and the complete bounded Docker container inventory under
the Engine lease. Other containers or active graphs cause an explicit safe skip;
malformed or uncertain ownership refuses the operation. This conservative policy
may skip release even for an unrelated stopped container.

A durable `pending` record precedes synchronous `sync` and guest `drop_caches=3`.
The recorded elapsed duration includes validation, quiescence checks, intent
persistence and the effect, ending before the final acknowledgement write.
The guest exec timeout is seven seconds and the host response budget eight seconds;
normal ownership checks are additional. The pinned agent kills the entire exec
process group on timeout/disconnect. Kernel-blocked work can still delay exit, so
an uncertain response never counts as success or triggers a retry. Pending evidence
blocks subsequent graph admission, restart/restore, and archival, including after
ordinary cleanup. Explicit `graph reconcile` can mark an uncertain effect
`aborted_boot_change` only after the owned guest has independently verified a
different boot; it never marks the release successful or replays it. Same-boot
uncertainty remains fenced. The effect does not change
provider reclamation defaults, capacity limits, or provider pins. Guest-cache
release alone does not prove host backing reclamation or a performance gain.

The pinned Bun 1.3.14 application fixture needs an explicit package-manager
compatibility setting: `BUN_INSTALL_STREAMING_MIN_SIZE=999999999999` in the
installer service's Compose environment. Native Linux ARM64 qualification
reproduced Bun's tiny-first-chunk streaming extraction failure and verified
buffered extraction of identical archive bytes. The [upstream fix](https://github.com/oven-sh/bun/pull/34861)
describes the defect. This setting allowed the real dependency install and web
edit/restore/revert workflow to pass with the original 2 GiB installer limit.
It remains specific to this pinned fixture; buffering changes memory behavior
and must be included in capacity and performance comparisons.

### Automatic disk trim limitation

Candidate `hack-vmm` launches keep automatic periodic guest disk trim disabled,
including across restart and recovery; ambient environment values cannot enable it.
A timer cannot know that no other pool operation is under way, so the pool trims only at
known points, each under its verified operation lease:

- explicit image reclaim, after it frees at least 256 MiB;
- after a cleanup that removed a container, volume or image;
- `runtime down`, right before the guest stops.

The last two trim only when free guest space has grown by at least 256 MiB over the
lowest value seen since the last trim. `run/smolvm/disk-trim.json` keeps that value, a
scheduled trim, and the last trim's duration and error code. A cleanup never trims under
its own lease, because its caller may still owe a reply. It schedules the trim and starts
a detached `--internal-disk-trim-worker`, which trims under a separate lease 20 seconds
after the last such cleanup, and after any scheduled memory return. Like a scheduled
memory return, the trim is cancelled when a project start or other work begins, or when
the pool stops; a running image build also prevents it. The freed space stays on record,
so the next cleanup that removes something, or the stop, trims instead.

Each trim runs `sync`, because ext4 discards removed blocks only after its journal
commits, then `fstrim /storage`. The free-space reading and the trim share one 30-second
limit. A failed or timed-out trim never fails the removal or the stop. Later removals in
the same boot do not retry it; the stop does. While a trim runs it holds the operation
lease, so a command that waits less than that for the lease, such as `runtime down`
(5 seconds), can be refused as busy.

The pinned libkrun answers a discard by punching holes and keeps the disk file's length,
so the exact retained disk-size identity still matches; every lease and stop checks it.
Trimming does not relax disk identity checks or repair previously shortened files, and
does not change the separate memory-reclamation policy.

### Memory reclamation

`hack-vmm stack up` sets `SMOLVM_BALLOON_RECLAIM=1` on a Direct VM's worker, so
`libkrun` unmaps and purges pages that the guest reports as free. The caller can
turn it off with `0`, `false`, `off` or `no`; the CLIs and this runtime forward the
value on Direct requests only. Pools ignore it and use the policy in their receipt.

Managed pools set `SMOLVM_IDLE_RECLAIM=0` even for old receipts with an idle
threshold. The VMM also refuses to start its CPU-idle monitor on machines labeled
`hack-local.owner`. Quiet CPU does not prove the absence of a live run, session,
or pending start. All managed-pool guest memory release stays behind the
provider's lease-fenced `memory_return` coordinator (`operation.lock` + durable
boot-bound `memory-return.json` dispatch fence) and uses the zero-fork
`CAP_MEMORY` `Request::MemoryReclaim` RPC (falling back to the verified shell
script only when an older guest agent lacks `CAP_MEMORY`).

Managed pools run two bounded lease-fenced release paths by default, plus one
opt-in experiment:

- **Post-down idle reclaim (default ON)**: when a cleanup connection transitions
  the pool from live runs to idle, `memory_return` schedules a 15-second
  debounced `drop_caches=3` + `compact=1` release, cancelled by any new work
  admission (`StartHold` / `OwnedGuest::connect_mode(..., true)`). The worker
  reserves a stop handle before dispatch so even a start during the guest
  call can cancel the stop while preserving the reclaim fence. After the guest
  confirms release, the same worker waits 15 minutes without either lock.
  It keeps an open handle to `idle-stop.pending`. A start unlinks the file,
  so even a new timer on the same boot cannot revive the old one. Under the
  stop lease, `stop_idle_pool_if` rechecks the handle, boot, reclaim fence and
  pool users before the usual trim and shutdown. Sleeping projects count as
  live. A worker that exits leaves no timer another process can replay.
- **Quiescent cold-phase release (default ON)**: immediately after a cold image
  import (`image_load.rs` / `image_ensure.rs`) or a non-reused BuildKit build
  (`image_build.rs`, when not canceled) drops its image/build fence,
  `reclaim_after_cold_phase_if_idle` takes a non-blocking `operation.lock`,
  verifies zero live runs, zero pending recoveries, zero open exec sessions,
  and zero active builds, persists a durable `phase = "dispatched"` fence, and
  releases already-clean cold import/build page cache without `sync(2)`
  (`sync_first = false`, `drop_caches = 1`, `compact = true`, 8-second budget)
  so dentry/inode slab caches remain warm for the imminent container start and
  dirty-page flushes cannot stall admission. Already-present image imports and
  build receipt reuse skip this path completely.
- **Opt-in single-project post-start experiment (`HACK_NATIVE_POST_START_RECLAIM=1`,
  default OFF)**: when a work-admitting `OwnedGuest` transitions a pool from
  zero live runs to exactly one `ready-observed` run, `OwnedGuest::drop`
  schedules a strictly one-shot 20-second delayed release bound to that run ID
  and VM boot. At dispatch time it re-checks `pool_users::sole_ready_run`, zero
  active builds, and read-only verified `MemoryStats` requiring zero guest
  memory PSI (`psi_some_avg10_x100 == 0` and `psi_full_avg10_x100 == 0`) and at
  least 128 MiB of reclaimable page cache (`cached + buffers`), then releases
  clean unmapped page cache only without `sync(2)` (`sync_first = false`,
  `drop_caches = 1`, `compact = true`) while keeping dentry/inode slab caches,
  mapped binaries, and anonymous memory intact. Note: on guest kernels without
  `/proc/pressure/memory`, `hack-vm-agent` reports `(0, 0)` for PSI.

Only standalone, unlabeled `hack-vmm` machines can opt in to the unleased monitor.
It is off by default. `SMOLVM_IDLE_RECLAIM` is measured in whole minutes (`2` is
120 seconds); `HACK_VMM_IDLE_RECLAIM_SECS` overrides it in seconds. A zero
threshold or `SMOLVM_BALLOON_RECLAIM=0` disables the monitor. Even on standalone
unlabeled VMs, the monitor skips reclaim when guest `/proc/pressure/memory`
reports non-zero memory pressure (guests without PSI report `(0, 0)`). It can
still drop caches and compact memory during quiet workloads, so use it only in
isolated experiments.

A fresh boot also starts one best-effort job in the guest
([`guest-memory-return.sh`](src/provider/guest-memory-return.sh)), in the agent's
background mode, after the engine answers and before the pool is recorded as running.
Once per boot it asks Linux to release unused clean pages of the read-only `dockerd`,
`containerd` and `docker` files with `fadvise -a dontneed`. Earlier,
[`guest-runc-cache.sh`](src/provider/guest-runc-cache.sh) makes the same request for
the original `runc` and `docker-init` files before binding their verified tmpfs copies.
Missing or refused advice is harmless. Neither step drops the pool's entire page cache.

The background job sets the guest kernel's free page reporting to 16 KiB blocks (order
2) instead of the default 2 MiB, so freed memory in smaller pieces is handed back to the
host. And it compacts guest memory (without dropping caches) after the guest has been
quiet for three 10-second windows in a row (30 s, each under 15% of one CPU busy), giving
up on a busy cycle after 10 minutes, then sleeps in 60-second idle-watch intervals and
re-arms compaction after later activity settles back into quiet windows. The 30 s wait
is nominally longer than both the 15-second post-down cache-drop debounce and the
20-second opt-in post-start settle window (the guest quiet clock and host timers run
independently), returning freed fragments promptly once activity settles.
Neither setting returns memory alone on this runtime; together they do. Boot does
not wait for the job and ignores its result: a guest kernel without either setting, a
refused write or a guest that never goes quiet is recorded and nothing fails. It runs at
most once per boot (a marker under `/run/hack-local`), checks the pool's owner token and
boot ID before it does anything, and writes nothing under `/storage`. The warm start of a
pool that is already running does not boot and does not start it. To see what it did,
read `/run/hack-local/memory-return.status` in the guest: one line such as
`memory-return-v1 order=2 compaction=done windows=5`.

### Guest memory peak (a record only)

A fresh boot starts a second best-effort guest job
([`guest-memory-peak.sh`](src/provider/guest-memory-peak.sh)) at the same point and under
the same rules: background mode, result ignored, owner token and boot ID checked first, at
most once per boot, nothing written under `/storage`. Every five seconds it reads memory in
use (`MemTotal` minus `MemAvailable`, minus the memory balloon) and keeps the highest value
for the boot in one line at `/run/hack-local/memory-peak.status`, together with counters
the kernel keeps since boot: memory stall time (`/proc/pressure/memory`), OOM kills and
major page faults. A sample can miss a short peak; those counters cannot miss a guest that
ran short of memory.

The balloon is subtracted because the provider inflates it to most of the guest once the
pool has been idle for a while and releases it seconds later. Balloon pages are not
available to the guest, so an idle guest using 0.2 GiB used to record a peak near its
whole size. The size comes from `nr_balloon_pages` in `/proc/vmstat` (or, on a kernel
without it, inflations minus deflations), in the kernel's base pages. Their size is read
once from the sampler's own memory map (`KernelPageSize` in `/proc/self/smaps`); on a
kernel that does not report it, a sample taken while the balloon holds anything counts
as taken but cannot raise the peak, so the pressure counters are still recorded. The
balloon is read before and after the memory figures and the larger reading is
used, so a balloon that moves during a sample can only lower that sample. A reading that
is not a plausible page count is ignored, and one larger than the sample caps at it.
A sample is read with shell builtins, so the loop starts one process every five seconds
(`sleep`).

`runtime down` reads that line once from a running guest, after its live check and before
the stop. Once the stop has succeeded it appends the reading to `guest-memory-peaks.json`
beside the pool's owner record: the last five boots, each with boot ID, guest size, vCPU
count, the reading, and the graph runs the home recorded at that time with their plan IDs.
The read is bounded at two seconds and is best-effort, and the record is written only
after the stop and its own state writes, so it cannot take the time or the disk space the
stop needs. A guest that does not answer, a line that does not decode and a record that
cannot be written leave `down` and its result exactly as they were. A record at that
name that is a symlink, has a second link or is not private to the user is left in place
and nothing is recorded; the write goes through a temporary file of its own and removes
nothing that was there before. A VM that ends without `runtime down` leaves no
reading for that boot. `runtime status` reports the record as `guest_memory_peaks` when
there is one.

Nothing reads the record to make a decision. It exists so that guest sizes can be chosen
from measured use later; no start changes size because of it.

### Hot reload on shared source

With the provider's host-to-guest change notifications on, an edit made on the host under a
shared directory reaches the guest in about a tenth of a second: the new content is readable
and a file watcher inside a container fires. The price is paid at boot. Before the guest
starts, the pinned provider reads every entry under every mounted host directory to build a
baseline, and the launch waits for it. It reads them once more in the background right after
boot, and nothing after that. If the read before the guest starts takes longer than the
provider allows a boot to show no progress (30 seconds), the provider ends the start.

Measured on Apple Silicon with one host directory mounted, nothing
running in the guest, host load 7 to 29). "Cold" means another 300,000-entry tree was read just
before, so the host's file cache did not hold the mounted one; "warm" is the next boot.

| Mounted tree | Entries | Provider boot, cold | Provider boot, warm |
| --- | --- | --- | --- |
| Synthetic (no links) | 1,001 | 0.38 s | 0.16 s |
| Synthetic | 20,000 | 0.96 s | 0.42 s |
| Synthetic | 80,000 | 1.74 s | 0.80 s |
| Synthetic | 280,000 | 6.03 s | 6.03 s |
| Installed dependencies, 1 copy | 33,775 | 2.03 s | 0.46 s |
| Installed dependencies, 2 copies | 67,549 | 3.27 s | 0.84 s |
| Installed dependencies, 4 copies | 135,097 | 5.34 s | 3.87 s |
| Installed dependencies, 8 copies | 270,193 | 8.81 s | 7.98 s |
| A real 11-service project's checkout | 275,999 | 22 to 27 s, or the start is ended | not measured |

An entry count is only a proxy for the scan time: the real checkout is 2.5 to 3 times slower
per entry than the copied dependency tree of the same size. The host keeps about 263,000 file
entries cached (`kern.maxvnodes`), so a larger tree is never warm.

A boot whose shared project directories hold more than `hot_reload::ENTRY_LIMIT` (100,000)
entries in total therefore starts `hack-vmm` with host-to-guest hot reload disabled. At that size the
scan took 3 to 5 seconds cold for dependency trees and about 9 seconds for the slowest tree
measured, which leaves a margin of three to the provider's limit. Below the limit a pool boot
waits for the scan and hot reload works; above it the boot does not wait and hot reload is off.

- **What "off" costs.** The share is the same and the guest reads and writes the same files.
  Measured with the switch set (`probe-hr-effects`): file watchers in the guest never fire for
  a host edit; an edited file read as its old content for up to about 5 seconds (edits made
  2.3 s and 8.3 s after a first read became readable at 5.2 s and 10.2 s), while a new file
  showed at once; and lookups of names that do not exist are no longer cached (3,000 lookups
  took 0.12 s every time, against 0.12 s and then nothing with notifications on). With
  notifications on, the same edits were readable and their events arrived 40 to 90 ms later,
  on a 1,000-entry and a 135,000-entry tree alike.
- **The count.** Immediately before `machine start`, the runtime lists the pool's project
  shares (nothing is opened and links are not followed) and stops one entry past the limit,
  so the number of entries it visits is bounded by the limit whatever the checkout holds.
  Entry types normally come from the directory listing itself; a file system that does not
  supply them costs one metadata lookup per entry. The bound is on entries, not on time. The
  provider follows links and the count does not, and entries that vanish or cannot be listed
  are not counted, so the count is a lower bound of what the provider reads.
- **The setting.** `HACK_NATIVE_HOT_RELOAD` is `auto` (the default), `on` or `off`, read by
  `runtime up`; any other value is refused before any effect. `on` keeps the notifications
  whatever the size; `off` drops them whatever the size. The CLI gives runtime subprocesses
  a closed environment, so it hands this setting to `runtime up` explicitly and refuses
  a mistyped value itself, before the runtime starts.
- **Tuning the skip list.** `hack-vmm`'s host watcher skips VCS metadata, package dependency
  trees and framework caches by default (`.git`, `node_modules`, `.next`, `.turbo`, `.vite`,
  `.nuxt`, `.svelte-kit`, `.parcel-cache`, `.cache`, `.bun`, `.DS_Store`, and editor swap
  files), while keeping `build`, `dist` and `target` active. Projects can tune the list per
  share via `.hack/hot-reload-ignore` (regular file, up to 64 KiB, opened without following
  symlinks, one literal rule per line, `#` comments allowed) or pool-wide via
  `HACK_NATIVE_HOT_RELOAD_SKIP` (comma-separated rules validated fail-closed at `runtime up`,
  recorded on `owner.hot_reload_skip`, and forwarded to `hack-vmm` as `HACK_VMM_HOT_RELOAD_SKIP`).
  A bare folder name matches at any depth (`target`), a leading `/` or `./` or internal `/`
  anchors to the share root (`/build`, `apps/web/dist`), and a leading `!` re-enables hot
  reload for matching paths (`!.cache/generated`). Last matching rule wins across defaults,
  `.hack/hot-reload-ignore`, and `HACK_NATIVE_HOT_RELOAD_SKIP`.
- **Direct VMs.** `direct-vmm project up` reads the same two settings for its own boot. It
  marks each bind in the stack manifest with `hot_reload_root`, the project directory, and
  the stack worker watches those shares. Read-only binds are included; named volumes are
  not. `off` leaves the marks out. Skip rules are relative to the project directory, also
  for a bind of one of its subdirectories. The entry count does not apply, because
  `hack-vmm` does not read the tree before a macOS boot. An in-place restart keeps the
  watcher of the running VM.
- **The record.** The choice is made at every boot and written to the owner receipt
  (`hot_reload`) only when it is not the plain default: off, or forced on over a large share.
  `lifecycle::command` sets the provider's switch on every invocation from that record.
  `runtime up` and `runtime status` report `hot_reload` with `state` and, when recorded,
  `reason` (`large_share` or `setting`), `limit` and one sentence for the user. `hack up`
  prints its own sentence from `state`, `reason` and `limit`, once per start. An older build
  refuses a receipt that carries the field, as for every new receipt field.
- **A stalled start.** When the provider ends a start for lack of boot progress, the runtime
  reports `provider_boot_stalled` with a fixed message instead of `provider_command_failed`.
  The receipt stays `booting`, as for any failed `machine start`; recover the pool before
  retrying.
- **The provider's own words.** When a provider command fails, the error carries the last
  line of the provider's stderr in `provider_line`, cleaned where it is produced
  (`provider/provider_line.rs`): escape sequences removed; the native home, the pool's short
  home and its temp root, every shared project root and the user's home replaced by fixed
  words; long hexadecimal identifiers, whatever follows an `=` (unless it is a short number or a
  fixed word such as `on` or `false`), bearer tokens and URL credentials replaced; printable ASCII only; at most 200 characters. The line is looked for
  in the last 16 KiB of what `process::capture` keeps of stderr (its first 64 KiB). The CLI
  shows it after its own validation and redaction, for `provider_command_failed` and
  `provider_boot_stalled` only; the message that holds the raw stderr is still never shown.
- **`localDirectories` does not shrink the share.** It mounts a volume from the VM disk over
  the container path; the host directory, if it exists in the checkout, is still read by the
  provider. Removing the host copy is what brings a checkout back under the limit.

### Where guest commands find their programs

Every command the runtime runs in the guest gets one search path (`agent::GUEST_PATH`): the
guest's own system directories first, the engine share (`/opt/hack-engine`, mounted read-only
from the host) last. A utility name such as `cat`, `sha256sum` or `stat` therefore always
resolves to the guest's root files, also when the share holds a file of that name. That
matters most before the guest has checked the engine binary it is served: a wrong or stale
share cannot put a file of its own in front of the utilities that check it. The one cleanup
command that releases the guest's cache has a system-only path.

Only names the root files do not have resolve to the share, which is how `dockerd`,
`containerd`, `runc` and the other engine binaries are found. Before each boot the runtime
checks that no entry in the guest's search directories has the name of a file at the top of
the engine tree and refuses the boot (`guest_search_order`) if one does, because the guest
would find that entry before the engine's. The check resolves each search directory inside
the root files the way the guest does (links followed inside the tree, `..` stopping at its
root) and counts any kind of entry, so it refuses more than the guest's shell would pick.

The engine's own children inherit this search path: what `dockerd` starts (`containerd`,
the shims, `runc`, the `iptables` tools) is found the same way, system names first.

The check reads the host's copy of the root files, which is what the guest boots from. It
does not see a file that a root process inside the guest writes into a search directory
while the VM runs; only the guest's root can do that, and the order change is not a
defence against it.

### Starting a stopped pool: the steps and their size

`runtime up` on a Development pool whose disks exist but whose VM is not running (after a
host reboot or a `runtime down`) runs these steps in this order. The times are one
measurement, three boots of about 3.1 s each on an Apple Silicon host under moderate load,
pool only, with a scratch build that timed each step. They show the order and relative
size of the steps, not a guarantee. A Research pool admits differently: three qualifying
samples fifteen seconds apart before the lease and none under it, so its start is longer
by those pauses.

| Step | About | Note |
| --- | --- | --- |
| First admission sample | 50 ms | host memory, pressure, swapouts, thermal state, disk |
| Provider and engine trees proven by content | 940 ms | fills the one-second admission window |
| Startup lease, rest of the window, second sample, then both trees compared with their proof | 115 ms | only the rest of the window is slept; measured before the tree comparison was added |
| Root files proven by content | 180 ms | measured under the lease; the proof now runs in the admission window beside the tree proofs, and only a metadata comparison is left here (below) |
| Pre-boot sample, configuration audit, template check | 75 ms | |
| `machine start` | 210 ms | the provider starts the VM |
| Guest setup | 680 ms | about 430 ms is the guest hashing the engine binary over the share |
| Network tools in the guest | 100 ms | |
| Executable cache (`runc`, `docker-init`) | 300 ms | measured when each binary was read over the share twice; it is now read over the share once, by the copy, and the cache's own copy is hashed before it is made executable and again where it is executed |
| Engine start | 390 ms | until the engine answers |
| Everything else | 60 ms | identity checks, disk adoption, pings |

In this measurement the content proof of the provider and engine trees added nothing to
the start: it ran between the two admission samples, which must be at least one second
apart, and finished inside that second. Only the rest of the window is slept, so a proof
or a lease wait that takes longer than the window lengthens the start by the excess. A brand-new
home adds `machine create`, the provider's first-start disk template copy and the root
files copy, about 5 s in the same measurement.

The trees are proven before the lease, and only the lease keeps another `runtime` command
from rewriting them. So the first thing the start does with the lease, after the second
sample, is compare each tree with its proof: if the tree's metadata digest and its
record's content digest are what the proof saw, on a filesystem where metadata is trusted
(APFS), the proof stands; otherwise the tree is proven by content again under the lease,
and a tree that no longer matches refuses the start with `artifact_digest_mismatch`.
The recheck itself writes nothing, and a refusal comes before the admission record, any
later owner record update, a HOME alias repair under the lease and any provider command.
What the start did earlier stays: a HOME alias it repaired before admission, and the
lease file's own bookkeeping. The comparison is one metadata walk per tree and reads no
file content. It is not part of the boot measurement above. A unit bench
(`bench_one_metadata_walk_of_a_prepared_tree`, an unoptimized test build on a busy Apple
Silicon host, not a boot) timed one walk at 11 to 20 ms for a tree with the 936 entries
of the pinned provider tree and under 1 ms for the engine tree's 8 entries. On any other
filesystem both trees are hashed a second time under the lease, which the table does not
show either.

A cleanly stopped pool's root files are held to the same rule (`lifecycle::rootfs_proof`):
a pool whose owner record is the `stopped` phase with the marker a completed `down` writes.
Their content proof runs before the lease, read-only, on a thread beside the tree proofs,
so it fills the admission window too. If the host cannot start that thread, or the proof
fails in any way, the start has no early proof and proves the root files under the lease;
it is never refused for that. The step after the tree comparison is the same comparison
for the root files, against the owner record the lease now fences: if the readiness
marker and the pin are the ones that record names, the metadata digest is what the proof
saw and the filesystem is one where metadata is trusted, the proof stands. On another
marker or pin, or a metadata difference, on such a filesystem the root files are proven
by content again at this step, and root files that no longer match their pin refuse the
start with `artifact_digest_mismatch` there: before the admission record, any later owner
record update and any provider command. If the root files are no longer on such a
filesystem, this step hashes nothing and refuses nothing: their content proof, and any
refusal, are where the result is used. The recheck itself writes nothing either way. The
root files are compared once more where the result is used (`prepare_rootfs`), after the
admission record, the owner record updates and `machine update --rosetta` when
translation is being enabled: one more metadata walk, no file content read, and the
content proof at that point if anything differs, or if this step left it to that point.
Root files that changed after the recheck are refused there, after those effects. The
digest of that last comparison is the one the boot's witness records. From there to `machine start` nothing looks at the
root files again, as before. On a filesystem where metadata is not trusted no earlier
proof could be accepted, so none is taken, no thread is started and nothing is rechecked:
such a start hashes the root files once, where it always did. A start with no earlier
proof is unchanged: the first boot of a new home copies the root files and proves them by
content in `prepare_rootfs`, and so does any start whose earlier proof could not be made
(an owner record that is not a clean stop or has no pin, an alias, an unreadable entry,
or root files that did not match before the lease). Its refusal, if any, is at that point
too, after the admission record, as it was before the early proof existed. The table's 180 ms
was measured before this change and the root files comparison was not timed on its own.

#### Skipping the rest of the admission window

The table's second and third rows are a wait: the two admission samples of a Development
start must be at least one second apart, and a start whose own checks are quicker than
that sleeps the rest. On a stopped pool whose tree proofs take a tenth of a second, that
sleep is most of the time before the VM boots.

A home therefore keeps a record of one earlier host sample that passed every Development
predicate on its own (`provider::admission::opening`). The record is the file
`run/smolvm/admission-opening.json` under the home, beside the owner record. It holds
three fields and nothing else: the OS boot session (`kern.bootsessionuuid` on macOS, the
kernel's `boot_id` on Linux), a time on a clock that keeps counting while the machine
sleeps (`CLOCK_MONOTONIC` on macOS, `CLOCK_BOOTTIME` on Linux), and the sample's swapout
count. It is written atomically, under the provider lease, readable and writable by the
user only.

Not every passing sample is recorded. Exactly two things write the record, both under the
provider lease and only into a pool that already has its owner record (an unowned pool
root holds nothing but the operation lock, which the source admission of a first project
start checks):

- a Development start records its own passing sample under the lease, once both
  comparisons under the lease have passed and the pool's owner record exists (before the
  last root files comparison, in `prepare_rootfs`);
- `runtime down` of a running Development pool takes one sample beside the stop, on its
  own thread, and records it after the stop if it is back and passes. A pool that is
  already stopped takes no sample. The stop never waits for the sample and cannot fail on
  it.

A sample that Hack itself sees failing removes the record: a sample under the lease that
fails a predicate, cannot be taken or shows another swapout count, a first sample refused
before the lease (if the lease is free), and a stop sample that fails or is not back when
the stop is done. A retry right after a refusal therefore waits its window and qualifies
on its own two samples.

The record does not carry the disk basis a sample was judged on (a stop samples on the
basis of a pool that owns no disks yet; a start on the basis it selected). That is
acceptable because the record never stands in for a judgement about this start's
resources: the start's own two samples are each judged on the start's own basis, and the
record contributes only "the host passed at that time and has not swapped out since".

Under the startup lease, when part of the window is still to be slept, the start reads
the record. It skips the sleep only when all of this holds:

- the record is from this OS boot;
- it is at least one window (one second) and at most the bound (60 seconds) old, both
  when it is read and again once the sample under the lease exists, on the same clock: a
  slow probe or a host that slept in between cannot stretch the bound;
- the sample the start now takes under the lease passes every predicate, as it always
  must, and shows the record's swapout count and the count of the start's own first
  sample.

The record replaces the wait and nothing else. The start still takes both of its own
samples, `admission.json` still records the two, and the pre-boot check is unchanged.
Anything else is a miss: no file, a file that is not a private regular file of this user
(a link, a second name, another owner, group or world access), contents that are not an
object of exactly the three named fields (a list of the three values is not a record),
another boot session, a record too young or too old at either judgement, a clock or boot
session that cannot be read, a swapout count that differs, or a sample under the lease
that does not pass. A miss costs the wait the start had before, and nothing more
than one discarded sample when the miss is only found after sampling: the start sleeps
the rest of the window measured from its own first sample and takes its sample then,
chained to that first sample. A record never refuses a start and never stands in for a
sample.

What the record itself costs, from a unit bench (`bench_the_sample_and_record_of_a_stop`,
an unoptimized test build on a busy Apple Silicon host, no VM): the host sample that
`runtime down` adds took 13 to 18 ms, the record write about 8 ms (it syncs the file and
its directory), and the two together, as a stop runs them, 22 to 27 ms. Reading and
judging the record at a start took about 0.02 ms.

What this gives up: without a record the two samples are at least a second apart. With
one they can be milliseconds apart, and the evidence that the host held for a second is
a sample up to a minute old. A host that failed and recovered in between is not seen,
unless it swapped out, which the count catches. That is the same kind of gap two samples
already leave, stretched to the bound.

`HACK_NATIVE_ADMISSION_REUSE_SECONDS` sets the bound in whole seconds, from 0 to 600;
the default is 60 and `0` turns reuse off (records are still written). Any other value,
including one above 600, refuses `runtime up` with `admission_reuse_setting` before
anything else happens; a larger value is not reduced to 600. The runtime
reads it from its own environment. The CLI gives runtime subprocesses a closed
environment, so it hands this setting to `runtime up` explicitly, `0` included, and to no
other command. It applies the same rule itself: a value the runtime would refuse is
refused by the CLI with `E_CONFIG_INVALID`, before the runtime starts and before a
restart stops anything. Unset or empty in the CLI's environment hands over nothing, so
the default applies.

Research is unchanged. It keeps its three samples fifteen seconds apart before the
lease, never reads the record, and neither its start nor its stop writes one.

To measure how often the wait is skipped: the `vm.ensure` timing span carries the boolean
attribute `admission_reused`, `true` when a record replaced the wait and `false` when the
start waited. A start whose sample under the lease was not accepted leaves it out: a pool
that was already running, a Research pool, or a start refused before or at that sample.

The order of the admission steps, and what can change between them, is modelled in
[`pool-start-admission`](../../tests/models/tla/pool-start-admission/COVERAGE.md);
[its statechart](../../docs/pool-start-admission-statechart.md) names each step.

### Starting a pool that is already running

`runtime up` on a pool that is already running and owned by this home (every warm frontend
`up` and `restart`) takes a named fast path, `lifecycle::running_start`. It allocates
nothing, so it skips the host admission windows, which guard memory, swapout, thermal and
disk headroom for a VM allocation (a one-second window for Development, two
fifteen-second pauses for Research). Under the startup lease it re-checks the receipt, the
provider identity, disk identity and size, the request (bridges, dependency sockets,
network, project share and translation), the owner registry, dependency sockets, network
tools and the provider configuration. One behaviour changes: a running Research pool used to
be sampled on the fresh-pool budget and could be refused on a busy host; it is now reported
like any running pool.

Provider trees are proven by content once per boot. A successful boot records a witness
(`run/smolvm/provider-trees.json`) bound to its provider process: for the `hack-vmm` provider tree, the
engine tree and the guest rootfs copy, a metadata digest taken around the content proof and
the content digest it was proven against. Later commands of that running pool, including
retained preflight, accept a tree whose metadata digest and content anchor are unchanged
(paths, types, modes, owners, inodes, link counts, sizes, modification and status-change
times, symlink targets) and prove it by content again on any difference. A stopped pool, a
new boot and `runtime repair-provider-tree` always prove by content. Warm starts now also
check the guest rootfs copy, which the running path never did.

Before reusing a cached metadata digest, Hack lists every directory and compares
the names and entry metadata with the snapshot. Adding a file can leave the parent
directory's size, link count and timestamps unchanged within one clock tick. The
comparison includes the readiness marker so a new or replaced marker must pass
validation before Hack excludes it from the digest. A cache hit skips hashing and
reading symlink targets.

Two limits on when the witness is used (decided for HACK-2092; the owner can revisit them):

- **Qualified filesystems only.** The witness is accepted only when all three trees are on a
  filesystem whose change-time behaviour was qualified: APFS today, checked with `statfs`
  at each tree root, with device checks in the metadata walk. Any device change within a
  tree disables the witness, including a mount of another APFS volume. APFS keeps nanosecond
  ctime that user space cannot set back, and stores through a shared mapping update it
  (both observed on Apple Silicon). On any other filesystem, or when the
  type cannot be read, every start proves the trees by content and no witness is written.
- **Bound to the runtime build.** The witness names the build that recorded it: the runtime
  version plus a hash of source, compiler identity and build options embedded at compile
  time, including dirty source inputs. Replacing the executable on disk does not change an
  already running image's identity. A build with different inputs proves by content once,
  then records its witness.

The witness is read without blocking, so a FIFO or other special file at its path is
refused like any unsafe receipt and the trees are proven by content. It is written through a
temporary under the lifecycle lease and replaces the committed witness only by rename; a
temporary left by an interrupted write is removed by the next write under the lease only
when it is a regular file owned by this user, mode 0600, with one link. Any other entry is
left in place and prevents publication; full content hashing remains available.

Both proofs guard against drift (damage, cleanup tools, interrupted writers), not a
same-user adversary who knows the scheme: the content anchors and the witness are writable
by the same user. `tree_witness` lists what the metadata check gives up relative to the
content proof (writes that keep size and ctime, such as raw device writes, clock changes,
shared-mapping stores not yet reflected in ctime, and filesystems without fine ctime).

### SHA-256 with the CPU's instructions

The content proofs above hash a few hundred megabytes at every cold start and stop. The
runtime, the guest relay and the configuration compiler use `sha2` 0.11.1, which hashes
SHA-256 with the CPU's instructions where the CPU has them and in software otherwise; the
digests are the same either way.

| Target | How the instructions are found | Without them |
|---|---|---|
| macOS on Apple Silicon | always present; no check at run time | not applicable |
| Linux on arm64, including the guest | `AT_HWCAP` once per process | software |
| Linux and macOS on x86_64 | CPUID (`sha` and `sse4.1`) once per process | software |

`runtime status` reports the choice of the process that answered as
`hashing: {"sha256": "hardware"}` or `"software"`. Two checks keep software hashing from
coming back unnoticed. `src/sha256_guard.rs` stops a build for arm64 or x86_64 that sets
`sha2`'s configuration flag for its software backend; the guest relay and the configuration
compiler carry the same guard. A unit test (`sha256_backend`) fails when the CPU has the
instructions and the build would not use them. Both rest on how `sha2` 0.11.1 selects its
backend, so the dependency is pinned exactly; read its `src/sha256.rs` again before moving
the pin. To measure a build, run
`cargo test --release --lib sha256_rate_of_this_build -- --ignored --nocapture`.

### Step store

The CLI resolves the store base to a canonical path, following symlinks. The
runtime refuses symlinked ancestors of the path it receives and keeps its
format in a separate subdirectory, currently `hack.store-1/`.

Rotation publishes a `SET_ASIDE` marker with the canonical base and timestamp
before renaming the root, and reopening a live root clears a stray marker.
After opening, best-effort cleanup keeps the newest marked archive for up to
seven days and removes older or expired copies. It removes only owned
directories with the matching marker, and only when both the archive's own
`lock` and the `hack.store-1/lock` a store opened inside it would hold can be
taken without waiting. An archive without its marker is kept indefinitely
rather than guessed at.

Cleanup checks ownership and avoids symlinks before probing the P1 `VERSION`
in the old flat layout or a `store.old-<digits>` sibling, and takes that
layout's own lock without waiting. If another process holds it, the open still
succeeds and the flat layout is left for a later open. Migration removes the flat
directories first; renames `VERSION` to `VERSION.migrating`, after which a P1
process sees no published flat store; then removes `key` and `lock`; and
removes `VERSION.migrating` last, so any interruption is finished by a later
open.

`record()` and `put_cas()` can fail if a directory sits at the write path or
a shard has the wrong mode or is a symlink. Writes leave that damage in place.
Callers must ignore cache write errors and keep the step's result. A CAS lookup
reads the whole object (up to 16 MiB) to verify it.

Some damage makes every open fail until a person fixes it. This includes a
damaged top-level layout entry (such as a non-directory `records`), a
wrong-mode `lock`, a mode-000 `VERSION`, and a foreign-owned or hard-linked key.

The store has no eviction yet. Files left in `tmp/` by a crashed writer stay
until garbage collection (slice P8).

### Never wait in a blocking `flock`

On macOS, releasing an exclusive `flock` wakes only one blocked waiter and queues
the others behind it, so a woken waiter that keeps a shared lock strands the rest
with no bound. The step store (`src/store/`) therefore never blocks in `flock`: it
tries every lock with `LOCK_NB`, closes and retries 1 to 5 ms later until a time
deadline, and then reports the store busy. The deadline bounds lock waits.
Cleanup of old copies runs after the store opens under a shared lock, outside
that deadline. Every other `flock` in this crate is
non-blocking too; keep it that way for any lock that several openers may wait for.

### Extending a stopped pool's approved hosts

`runtime network extend --allow-host pkg-npm.githubusercontent.com --json` adds
explicit hostnames to an existing approved-host pool without replacing its disks
or starting it. It requires the retained provider process to be absent, its PID
record and database identity to match, the VM lock to be free, the disk-handle scan to
find no holder,
and existing disk/configuration/owner-registry checks to pass. Isolated and
host-gateway pools cannot be converted through this command.

The managed pinned-schema adapter journals the exact old/new owner and provider
record before a SQLite transaction, then commits the owner policy. Normal startup
refuses an outstanding network-update journal. Repeat the same extension to
reconcile a complete journal whose state is exactly before/before, before/after,
or after/after; foreign edits and the impossible after/before state refuse.
Malformed or incomplete staging files require inspection rather than automatic
adoption. DNS resolution is bounded, and only canonical public host addresses are
accepted. Existing hosts/CIDRs and unrelated provider fields remain unchanged;
this does not bypass disk recovery or authorize runtime startup.

### Temporary files in writable services

Services with writable image roots (the Compose default, or `read_only: false`)
use the image's ordinary `/tmp`; the candidate does not overlay it with a small
RAM filesystem or impose `noexec`. This permits package extraction and temporary
executables without imposing an unrelated 16 MiB limit. These files remain in
the container-owned writable layer and are discarded with container removal;
source-bind protections and named-volume persistence are unchanged. Explicit
`read_only: true` services retain the bounded 16 MiB `rw,noexec,nosuid` `/tmp`
tmpfs contract.


Compose services without `pids_limit` retain Docker's default PID policy; the
candidate does not impose an implicit 64-task cap. Linux counts threads as tasks,
so that cap can prevent Next.js/Bun workers from starting even without an OOM.
Explicit supported PID limits remain enforced and verified (maximum 128).

Fresh managed environment for noninteractive exec uses `graph exec-selection`
followed by one `graph exec --environment-stdin --expect-plan SHA
--expect-container ID --expect-generation SHA` request. Selection includes owner,
namespace, run, service, boot and generation; clients must compare it with their
saved project mapping. The bounded v1 private input selects exactly one service.
Values travel through an upgraded Engine stdin stream to the exact current
launcher already mounted in that service, never Docker Env, arguments or journals.
The launcher checks an ingress-derived expiry and consumes stdin to EOF before
executing an absolute command. This does not renew startup environment allocations
or host-dependency grants. Older mounted launcher versions refuse fresh execution
until an explicit restart with the matching candidate. Transport timeout or loss
is uncertain completion, never authorization to replay or a claim that the command
was killed. Output remains caller-owned and may contain secrets.


Normal native development uses `runtime up --profile development --internet --json`:
unrestricted public outbound internet/NAT, without hostname allowlisting. The
`hack-vmm` provider still enforces its strict egress floor, preserving its
private/loopback/metadata boundary. This is not restricted package egress, TLS
verification, or application authorization. It adds no inbound ports, host gateway
alias or cross-VM network. Internal Docker networks remain internal.

The development profile's guest allocation is 6 GiB; guest allocation plus
2 GiB is a provisional provider-footprint estimate, not a hard operating cap.
Startup requires the unchanged 10 GiB free-plus-file-cache estimate: 6 GiB guest,
2 GiB provisional provider overhead and 2 GiB host reserve. Development admits
observed normal or warning macOS memory pressure only with that headroom, normal
thermal/performance status, and unchanged swapouts. It samples once before
acquiring the startup lease and once under the lease, before creating ownership,
aliases, disks or provider capacity. The sample under the lease starts at least
one second, on a monotonic clock, after the first one finished. The start's own
checks and any lease wait count towards that second, so only the remainder is
slept and a start that already took that long does not pause. Each sample must
pass every check on its own, and swapouts must stay at the first sample's count
through the sample under the lease and the final pre-boot check, which remains
in place; a stale or incomplete observation refuses. Research keeps its
normal-only pressure policy, 16 GiB raw-free-memory floor and three samples
15 seconds apart.

Before new live Development effects, normal pressure requires at least 2 GiB of
estimated host headroom; warning requires 4 GiB, retaining both provisional
overhead and host reserve after the guest allocation has been charged. Either
floor increases by the measured provider footprint above the guest-plus-overhead
estimate. Critical or unknown pressure, changed swapouts, or thermal/performance
warnings refuse new effects. Cleanup retains its separate ownership checks. A
larger healthy application graph can continue operating when its excess footprint
has matching host headroom. `runtime status` reports that footprint separately;
this experimental policy does not qualify efficiency or host capacity.

Admission reports add `memory_pressure_level` (the observed sysctl value or null)
and `memory_pressure_state` (`normal`, `warning`, `critical`, or `unknown`). Apple's
exported dispatch masks are 1, 2 and 4; other or missing values refuse. The retained
`memory_pressure_normal` field stays true only for normal pressure and remains
false in an admitted warning report. Older reports containing only that boolean are
historical observations and cannot authorize the warning policy; every operation
uses a fresh typed observation.

An existing owned pool changes policy only while stopped through
`runtime network internet --json`, then an explicit up with `--internet`.
The operation verifies the dead retained process, owner registry, exact disks and
provider database; it changes only network intent under the existing durable
recovery journal. Volumes and all unrelated database fields remain unchanged.
Repeating the same command reconciles exact old/new commit sides; foreign changes
and incomplete journal staging refuse. Running pools and mismatched startup
requests refuse without changing policy. Host allowlisting remains opt-in through
`--allow-host`, mutually exclusive with `--internet`; there is no automatic policy
migration, restart or disk replacement.

### Stopped normalized foreground restoration

A normalized foreground graph that has completed owned cleanup to
`stopped-data-retained` can start a new foreground owner with its existing run
and retained volumes. Obtain `graph restore-selection --run-id RUN --json` after
the candidate VM is running, then use `graph serve-restore` with the same reviewed
normalized input, original Compose hash, namespace, plan, run, and returned
`--expect-generation`. Supply the ordinary serve dependency plan, readiness,
source, and route selections again. Supply fresh `--environment-stdin` only when
managed values are needed; credentials and expired grants are never replayed.

The normal candidate CLI retains its scoped run mapping after confirmed `hack down`
or foreground cleanup. A later `hack up` with that candidate home verifies the
stopped owner, recorded environment/profile/AWS selections and current reviewed
source contract, then uses this same-run restore path. Mapping publication after
readiness compares the exact retained owner before replacing its record. An active,
changed or uncertain mapping refuses before new graph effects. Earlier candidate
builds removed the mapping on down; their retained volumes are not guessed or
silently adopted by a fresh up and require explicit owned-state recovery.

When the reviewed plan changed and the strict replay layout no longer applies,
`serve-restore` reconciles instead (`provider/graph/plan_reconcile.rs`): after the
same generation, absence and label checks, compute is prepared exactly as a fresh
admission would, retained volumes are projected by logical key onto their recorded
names, newly declared volumes receive unused `reserved` names in this run and are
created exclusively, and retained volumes the plan no longer declares stay in the
receipt. Run, owner, namespace and the ownership plan on every label are unchanged.
`graph source-compatibility` reports `"reconcile": true` for this path. Dependency
caches reconcile too: a cache whose freshly resolved identity (the initializer's own
definition and inputs plus every service mount of the cache volume, not the whole
Compose digest) equals the recorded binding is
kept with its provenance; a changed identity is selected like a fresh admission
(adopted by labels or created) with a freshly published source revision, and the old
shared cache is only released. A cache that a non-initializer service mounts
read-write (`dependency_cache::instance_scoped_volumes`) binds the plan namespace
into its scope, so it is never shared across linked worktrees or branch instances;
such graphs always re-prove the cache through reconciliation, and no earlier
whole-document identity is matched for them. A retained run-owned volume newly declared as a cache
refuses with `graph_plan_reconcile` and a `plan_change` diagnostic naming the service
and field. A receipt recorded under the earlier whole-document identity keeps that
cache while the review still resolves to it (`config::retain_recorded_legacy_caches`).
Receipts with live source, a carried cache scope, pending initializer cache release
or a pending source-device rebind keep the hostname/shared-source proofs; a
non-hostname edit there refuses with `graph_plan_change_unsupported`. A volume still
`reserved` in a stopped receipt was never created; selection requires it absent and
restore creates it, except a reserved dependency cache, which may already exist as a
shared cache.

Selection binds the receipt, current VM boot and verified current volume
observations. Restoration rechecks these before effects, requires the old owner
publication and lock to be retired, and verifies the historical cleanup
acknowledgment in its original boot context. A changed plan outside the
reconciliation path above, missing volume, active owner, or stale selection is refused. The prior stopped receipt is archived
before fresh dependency ownership is admitted. This does not enable file-based
`graph restart`/`restore` or normalized live-owner redelivery, and does not replay
initializer cache-release effects. Native same-run restoration and cross-boot
volume continuity require separate runtime qualification.

An explicitly recovered post-reboot graph may retain a stopped shared-source
receipt whose `source.shared.device` names the prior host filesystem device.
After **completed** selected absent-publication cleanup and separate publisher
retirement, inspect that same run with `graph inspect-source-device-rebind
--run-id RUN --json`. Review the returned original stopped-receipt hash and
qualification, then commit only that selection with `graph
recover-source-device-rebind --run-id RUN --expect-selection SHA
--accept-legacy-device-rebind --json`. This private candidate command changes no
stopped receipt, cleanup proof, retirement proof or named volume. It writes one
immutable witness for the current Owner share, requiring the same canonical
project path, inode, guest path and unfiltered access, with only the host device
number changed. The current guest's writable virtiofs mount and selected volume
identities are checked independently. The explicit acceptance records that
legacy receipts cannot establish original physical volume continuity across the
host reboot.

An exact completed cleanup and retirement for the current stopped receipt takes
precedence over older cleanup records. Pending operations, unresolved initializer
effects and mismatched receipt or retirement identities still refuse recovery;
historical records cannot authorize a later generation.

When a normal foreground shutdown has already removed its publisher endpoints,
`graph retire-recovered-publisher` confirms the current boot's acknowledged
cleanup under the publisher lock. It checks the exact stopped receipt, cleanup
effect, guest inventories, retained volumes and absent endpoints. It changes no
publisher files or graph data. A confirmed but invalid acknowledgement refuses;
historical crash-recovery receipts cannot override it.

Ordinary cleanup can be acknowledged before a later dependency-journal archival
step fails. If this leaves a dead foreground publication for the current stopped
graph, use the explicit private `graph retire-acknowledged-publisher --run-id RUN
--expect-owner OWNER --expect-receipt RECEIPT_SHA --expect-publisher PUBLISHER_SHA
--json` recovery. The SHA selectors identify the exact stopped receipt and
foreground owner-record bytes. Admission requires the current guest boot's
confirmed cleanup acknowledgement, no pending operation, independent absence of
compute by both immutable ID and reserved name, and all named volumes present.
Environment, startup, probe and bridge cleanup inventories are rechecked while
holding the publisher and provider locks, including at each publication effect.
The existing retirement journal preserves both original publication files and
resumes an interrupted socket-first rename. Active owners, replacement listeners,
stale selectors and incomplete acknowledgements refuse without falling back to
historical recovery. This operation changes no graph receipt, VM, dependency
journal or retained data; it does not authorize a restore by itself.
An old completed or cleanup-completed dependency journal is accepted as inert
evidence only; malformed, incomplete or pending rebind state refuses at each
effect boundary. Safe archival and the next restore remain separate checks.

If ordinary cleanup closed all dependency sockets but a later archival failure
left its reservation, first complete that exact publisher retirement. Inspect
`graph dependency-reservations --json`, then use `graph
release-acknowledged-dependencies --run-id RUN --expect-owner OWNER
--expect-receipt RECEIPT_SHA --expect-publisher PUBLISHER_SHA
--expect-reservation RESERVATION_SHA --json`. The final selector is the inspected
reservation fingerprint. This requires the current boot's acknowledged cleanup,
the exact completed publisher retirement, a dead reservation process matching
that publisher, the same run/Owner/boot and precisely the receipt's dependency
slots. Every selected socket must already be absent; even a matching stale socket
refuses. The selected record moves atomically without overwriting into the graph's
`dependency-reservation-retired-SHA.json` history, preserving bytes and inode.
Retry verifies that same record and proof. Changed selectors, another publisher,
pending/foreign records, occupied history and any reappearing socket refuse.
No socket, VM, graph receipt, dependency journal, data or sibling is removed.
This explicit recovery frees the claim; normal `up` still performs its own checks.

`restore-selection` then binds the witness's raw hash to the selected generation.
The source checks use only an in-memory device projection; original retention and
restore history consume the unchanged stopped receipt. The new receipt receives
the projected source after history retention, before the first new-attempt write.
The witness file remains pinned and is rechecked before that write. Once the
first new generation replaces the stopped receipt, the witness is audit history
and grants no authority to later ordinary down/up cycles. An incomplete
`source-device-rebind.pending` file, including an empty or partial write, is
preserved and refuses both explicit recovery and a new retired-publisher bind;
there is no automatic prefix-based adoption or deletion. The ignored native
synthetic-device fixture checks this same-run transition and later retained
marker reads, but only an actual host-reboot application run can qualify the
physical continuity claim.

A selected source-device witness also preserves an existing dependency cache's
namespace when the Git common directory is on that same filesystem. The runtime
reconstructs the old scope hash from the unchanged common directory path/inode
and selected prior device number, and requires every retained cache scope to
match. Only the new attempt receives optional cache-scope continuity metadata;
the stopped receipt, original cache names/fingerprints, volumes and witness bytes
stay unchanged. All package inputs, image, command, environment, host mappings
and volume layouts are still freshly fingerprinted, with strict resource equality.
This is not a fallback for changed lockfiles or an unrelated repository.

Later ordinary replays verify the immutable witness's raw hash and run/owner/share
linkage, the current common directory path/device/inode and retained scopes.
Missing, changed or pending provenance and replaced Git metadata refuse. A second
device transition requires a separately supported explicit recovery; the runtime
does not silently extend this projection. Older candidate binaries may refuse the
new optional source metadata, so a downgrade must be qualified separately.

Completed post-reboot absence recovery also retires the prior boot's completed
dependency-rebind journal. A retained foreground restore can finish this archival
for an earlier candidate: it selects the exact original ready receipt and exact
completed stopped receipt from bounded history, verifies durable retirement,
unchanged provider/boot and retained volumes, and proves old and current compute
absent under the held foreground lock and provider lease. The journal's completed
generation must match the original receipt. Original bytes remain in a digest-bound,
resumable archive; a later current-boot journal is preserved for its own cleanup.
Changed evidence, pending state or live compute refuses archival. This does not
replay old dependencies or relax the fresh graph's endpoint/readiness checks.

The ignored native regression
`foreground::native_test::retired_rebind_history::completed_prior_boot_rebind_archives_after_newer_stopped_generation`
uses an isolated capacity-two candidate, a pinned pre-archive native executable
(`7dc0811cd0179f40340e48c540699933dc099cf7`) and a current executable with
`retire-acknowledged-publisher` and `release-acknowledged-dependencies`.
The candidate must already be prepared and running with the pinned image loaded.
Supply `HACK_LOCAL_TEST_ROOT`,
`HACK_LOCAL_TEST_BINARY`, `HACK_LOCAL_TEST_LEGACY_BINARY`,
`HACK_LOCAL_TEST_LEGACY_SHA256`, `HACK_LOCAL_TEST_IMAGE`,
`HACK_GRAPH_RELAY_ARTIFACT` and `HACK_GRAPH_RELAY_SHA256`. The pinned image must
contain `/usr/local/bin/bun` for the HTTP server and retained marker. Precompile the
test, then run it under an external 300-second watchdog with one test thread.
Both executables must accept that exact candidate root; checkout-bound source
binaries must be built for it, or use relocatable `hack-native` executables with
a dedicated private root. The test stops and restarts the entire supplied pool,
so the root must contain only this fixture, with no application or sibling-owner
resources. Its host listener uses an ephemeral loopback port. Project and private
inputs live beneath that declared root and remain on failure, along with readiness
stage labels and bounded foreground failure output. The test has no fallback
`--remove-data` cleanup on unwind. Only its successful explicit graph cleanup
removes data and disposes its own input directories; the external harness must
stop the exact owned pool and preserve evidence after failure.
The prior-host-boot owner and selected dependency reservation are synthetic:
after proving the exact reservation owner dead and every recorded socket inactive
and unchanged, test-only setup projects its process timestamp and socket device
numbers. It preserves the real completed journal, socket inodes, bindings, graph
receipt and sibling reservations. Production inspection still rejects current-boot
timestamps, mismatched device/inode evidence and live owners or listeners.
It uses normal refresh, recovery, cleanup and restore paths, plus an injected
archive interruption at the owned verifier boundary. The original owner crash and
legacy archival refusal remain controls. Only the later legacy foreground owner
receives graceful SIGTERM: the test requires normal handler exit, process death
and exact dependency socket absence before independently retiring its publisher
and reservation through acknowledged cleanup. Reservation history must preserve
the original bytes and inode, with the selected active claim absent and sibling
state unchanged. A passing test proves
same-run retained marker and sibling isolation in that fixture; it does not
establish application or physical host-reboot acceptance.

An interrupted legacy HTTPS frontend can leave its exact socket, Caddy receipt
and lock alongside an unpublished shared-owner configuration. Explicit private
`runtime recover-quiescent-https --expect-owner RECEIPT_SHA
--expect-configuration CONFIG_SHA --expect-frontend-pid OBSERVED_DEAD_PID --json`
archives this combined incident without signaling processes or changing CA data.
It requires the current pool/boot, strict configuration, exact authority path,
dead recorded processes and configured executables, no shared leases or release
history for that generation, an inactive Unix socket, and exclusive IPv4/IPv6
wildcard and loopback listeners held across each move. The legacy receipt and
unpublished configuration must select the same Caddy path, binary hash and port.
Receipt/config selectors identify raw file bytes; the CA must retain its original DER fingerprint. A durable journal
and exclusive renames preserve original inodes and permit exact partial retries;
foreign targets, changed evidence and live or uncertain effects refuse. A crash
during initial journal publication may leave an incomplete journal: it refuses
retry before archival rather than guessing or discarding that evidence. Global
HTTPS evidence archival does not itself recover a project finalization token or
prove application readiness: run the explicit frontend recovery and normal
startup checks afterward.

Legacy receipts may predate a host filesystem device-number change. The strict
command refuses those records. An explicit additional
`--accept-legacy-device-rebind RUN:WITNESS_SHA:SOCKET_DEV:SOCKET_INO:LOCK_DEV:LOCK_INO`
selects the existing graph source-device witness and both current HTTPS identities.
Both old receipt devices must match its old device; both current devices must match
its current device, with each respective inode unchanged. Current owner bytes,
host/guest boot, project share, stopped graph scope and witness bytes are rechecked
before each effect. Mixed changes refuse. The journal pins the current identities;
the legacy receipt stays byte-identical. This is explicit legacy migration with
**original host-volume continuity unproven**, not an automatic identity relaxation.

Development admission distinguishes fresh capacity from a verified running pool.
A fresh VM retains the 58 GiB disk floor (32 GiB storage, 10 GiB overlay and
16 GiB host reserve). Reusing the exact owned running pool requires the 16 GiB
host reserve, with memory-pressure, memory-headroom and thermal checks unchanged.
`runtime probe --profile development --json` reports `disk_budget_basis`. Reuse
requires matching profile, creation receipt, native process/PID-file identity,
machine name and both disks' current identities and declared sizes. Every sample
and the acquired startup lease recheck the selected owner; changed ownership
refuses, and a reserve-qualified request cannot enter VM create or boot. Missing or
unproved capacity retains fresh-allocation requirements or refuses.

Restarting an exactly clean stopped Development pool also requires only the 16 GiB
host reserve (`verified-stopped-owned-pool-host-reserve`), because it reuses its
retained disks instead of allocating new ones. Clean means phase `stopped` plus the
clean-stop marker that only a completed `down` records, in the same receipt write as
that phase, after the guest acknowledged flush and shutdown of a quiesced engine and the
provider's absence was proven. The marker names the stopped boot's guest boot and engine
identity and must match both the receipt and the quiescence receipt. Every other phase
write and every new boot clear it, so an interrupted, uncertain (`stop_uncertain`),
recovered-unclean, before-engine or failed-boot stop never qualifies, even after a start
refused before boot rewrites the phase to `stopped`; a start refused before boot after a
clean `down` keeps it clean. Pools stopped before this marker existed qualify after their
next clean `down`. Clean also requires a creation receipt, rootfs pin, both disk
identities and declared sizes, the recorded executable and user, a dead recorded
provider and no pending owner update; these receipt checks are read-only, take no
provider lock and run around every sample, including `runtime probe`. The disk-handle
scan looks for processes that still hold either disk. It was an `lsof` child. On macOS it
now runs inside the runtime, and it is faster because it walks processes on several
threads (half the host's cores, at most eight).

The in-process scan inspects what the shipped `lsof` inspects for these files (vnode
descriptors, file ports, and file mappings through the same kernel query with the same
end condition), matched by device and inode, and falls back to `lsof` whenever it cannot
trust itself. It does not prove that nothing maps a disk, and neither did `lsof`. With
either method the process table is read while it changes, processes of other users are
not inspected, and the mapping query ends a process's walk at a region whose file it
cannot get as it does at the last region.

The scan falls back when its self-test fails or when it reads something it cannot use.
The mapping query is one the SDK header does not declare, so every scan first maps a file
of its own, closes the descriptor and requires the query to report that mapping with that
file's device and inode. A list that will not settle, a partial record, an unexpected
error or a process with more mapped files than the walk reads also hand the scan over.
The whole scan is then run again through `lsof` (`/usr/sbin/lsof`, then `/usr/bin/lsof`),
and only `lsof`'s answer counts.

On every other platform the scan is still the `lsof` child. A Linux scan of `/proc` was
written and removed: `/proc/<pid>/maps` names a mapped file by a path that may no longer
lead to it and by an inode that overlay filesystems report differently from `stat`, and
the `map_files` links that would settle it cannot be followed without privilege. The
`lsof` scan there differs from the earlier one in three ways: `lsof` is started by the
scan's thread instead of the caller, `/usr/bin/lsof` is tried when `/usr/sbin/lsof` is
absent, and a scan whose wait expires while it runs reports `provider_timeout_uncertain`
with the scan's own message, whatever the child was doing.

A scan writes nothing into the pool's directory, so the directory can be removed or set
aside the moment a scan returns. On macOS its self-test creates a private temporary file
in the process's temporary directory and removes it; removal errors are ignored, so that
cleanup is best-effort.

`runtime status --json` reports the method as `disk_handle_scan`, computed when status
runs: it runs the scan's own self-test and says what a scan started now would use,
`{"method": "in-process"}`, or `{"method": "lsof", "reason": ...}` with a reason of
`not_built_for_this_platform`, `query_unanswered`, `self_test_failed` or
`self_test_unavailable`. It describes the host and the build, so it is the same for every
pool, initialized or not. The self-test's temporary file is the one thing an otherwise
read-only status writes, and status waits at most 100 ms for the test: when it has not
answered by then (a stalled filesystem behind the temporary directory), status reports
`{"method": "unknown", "reason": "self_test_timed_out"}` and returns. While such a test is
still running, later status calls in the same process report the same and start no second
test, so stalled tests cannot pile up in a long-lived process. A file that cannot
be made is reported as `self_test_unavailable`. Neither fails status. Status shows what a
scan would use now: a scan that fell back for a reason of its own moment, something it
could not read, is not recorded anywhere.

Scanning every process to learn whether a VM disk is held is a consequence of not owning
the VM process: a launcher of our own would hold an exclusive lock on each disk, and the
question would be one lock attempt. This scan is the fix for today's provider and should
not be built on further.

The stop paths (`down`, `recover`) and the release checks wait at most 30 s for the scan,
which covers choosing the method, the scan, and finding, starting and waiting for `lsof`
when it is needed. A scan whose wait expires while it runs ends the stop as
`provider_timeout_uncertain`, without the marker; an error that had already arrived is
reported as itself, and both refuse. The 30 s limit the wait, not the work. An `lsof`
child that is running, or that is started after the caller gave up, is stopped and
reaped by the scan's thread; the caller waits up to 250 ms more for that, which bounds
its extra wait and not the reaping. A scan thread blocked in a system call can outlive
the timeout, and whatever it answers later is discarded.
`scripts/measure-lsof-scan.ts` re-measures a host: the runtime's scan with `--scan-binary`
(macOS), the `lsof` child without.

The reserve is used only when a start needs it. Once the startup lease is held, a
start whose every qualifying sample, including the lease recheck, also fits the 58 GiB
fresh budget drops the stopped selection: it records those samples on the fresh basis
and continues exactly as a start without a selection, with no release checks. Only a
start whose free disk lies between the host reserve and the fresh budget keeps the
selection. `runtime probe` takes no lease and settles no basis, so it reports the reserve
basis for a qualifying stopped pool whatever its headroom; the start's `admission.json`
records the basis that start used. Under the lease, before any restart effect and again immediately before
`machine start`, its release checks also require a free VM lock, no holder found by the
disk-handle scan (the same scan, waited on for at most 30 seconds because it walks every process and is
slow on a loaded host), no owned listener and an unchanged audited provider configuration. The short-HOME
alias is checked on every owner load, and the rootfs content against its pin before
boot.

Each refusal maps to a closed code: `retained_reserve_foreign_owner`,
`retained_reserve_active_owner`, `retained_reserve_dirty_owner` or
`retained_reserve_stale_owner`. A created stopped pool that fails the receipt checks
keeps the 58 GiB fresh-allocation budget, and the admission report carries
`retained_reserve_refusal` with that code; the reserve is never relaxed. A selected pool
that fails a later check refuses the start with the code. Because only a start that
needs the reserve runs the release checks, a release-check refusal, including a
disk-handle scan that times out, never refuses a start whose samples all fit the fresh budget. `machine create` requires an
authority only a start without a reserve selection obtains, and `machine start` requires
one issued only by the pre-boot admission on the qualifying basis followed by the final
leased recheck. The start sequence itself is typed: the check before any restart effect
needs the basis that only the leased settle step returns, and both `machine create` and
the pre-boot admission need the authority that only that check returns, so a start that
skips or reorders a step does not compile. Pressure, thermal, swapout and
memory-headroom checks are unchanged.

### Disposable cache quarantine

A volume can declare regenerable directories with `x-hack-disposable-cache` (at
most eight distinct, non-nested, volume-relative paths). The receipt records them
at admission. For a stopped retained graph, `graph inspect-cache-quarantine
--run-id RUN --volume VOLUME --path PATH --json` measures one declared directory
read-only and returns a `selection_sha256`. That digest binds the receipt bytes,
volume incarnation, root and target directory identities, and measured bytes.
`graph quarantine-cache ... --expect-selection SHA --json` renames exactly that
directory into `/var/lib/docker/volumes/<name>/hack-quarantine/<id>`, under the
cleanup-only lease and a lock on the volume root. It requires owned volume labels,
no container consumers (stopped containers count), and source and destination on
the same mount ID, so `mv` cannot fall back to copy-then-unlink. Nothing is
deleted. Results report `reclaimed_bytes: 0`, and the bytes stay until the volume
itself is removed. Docker disk usage, and therefore `graph storage-inventory`,
does not count them. Inspect reports the recorded `retained_quarantine_bytes`
instead.

Volume incarnation is every inspected field except `CreatedAt`, plus the
guest-observed `_data` directory identity, which each guest script re-verifies
and the post-effect recheck observes again. The `local` driver derives
`CreatedAt` from the volume directory's mtime, which the first quarantine's
`mkdir hack-quarantine` changes; it is bound into the digest as evidence only.
A volume replaced under the same name has a new `_data` directory and refuses.
A change detected after a guest effect fails as
`graph_cache_quarantine_unsettled` and leaves the record pending.

A private record in `run/cache-quarantine/` is written before the guest effect
(`pending`) and settled after the synchronized rename (`quarantined`). When the
receipt and volume are unchanged, repeating `quarantine-cache` resumes it.
Otherwise inspect reports `resolve_required`, and `graph resolve-cache-quarantine
... --expect-selection SHA --json` settles the record without moving bytes. The
record becomes `quarantined` when the recorded inode is at the destination, and
`abandoned` when the destination is absent. Records are retained, with at most 16
per run-scoped volume and 1024 in total. Unit tests drive this inspect, quarantine,
resume and resolve flow through a synthetic provider that runs the production
guest scripts on a fixture volume. The ignored native fixture
`synthetic_bad_cache_is_quarantined_and_a_retaining_restore_keeps_application_data`
covers the real engine, guest and restore path.

### Native persistent-data identity codec

`provider::graph::native::persistent_data` defines one closed, private-candidate
version-1 owner record and a pure comparison. Its persistent binding contains a
64-hex project namespace, logical storage name, 32-hex owner, exact guest owner,
boot UUID and backing-disk identity, and the default local-volume policy. An
enrolled record retains the exact volume name, UTC `CreatedAt` bytes and directory
device/inode. Runtime run, plan and generation IDs are absent, so independent
compute generations can compare the same explicitly selected data identity.

Pending intent is distinct from enrolled observation and always refuses the
comparison, even when supplied an exact volume observation. Missing observations,
unknown/duplicate fields, malformed identities, unsupported versions/policies,
and scope, guest, birth or directory changes refuse. Copied labels do not make a
replacement volume match its original birth. Guest boot/disk rollover remains a
refusal requiring a future separately owned handoff; no migration is inferred.

This codec alone is data-only. Decoding an enrolled assertion does
not prove a durable enrollment commit, fresh observation, contents or effect
authority. It is separate from dependency-cache provenance and does not qualify
persistent databases, initializer replay, SQL retention or the full NC05 corpus.
The enrollment and adapter owners establish their separate commit and observation
boundaries. Their presence does not qualify the real SQL/application gates below.

### Persistent-data enrollment owner

`persistent_data::enrollment` owns the private-filesystem lifecycle. The owner uses a stable namespace/storage slot,
independent of compute generations, under an explicitly supplied existing private
host directory outside application data. An exclusive slot/lock and pending
record are synchronized before the sole original-create attempt. Promotion
requires that attempt's captured volume identity, matching fresh observations,
and unchanged guest, root, lock and original record identities/bytes. Existing
volume names, slots, incomplete staging and pending attempts refuse; no later
invocation recreates or promotes an interrupted attempt.

The sealed transport requires exclusive creation relative to every supported writer
under an existing guest effect owner. An absence probe followed by Docker's
idempotent volume create API alone does not satisfy this contract. The native
adapter supplies the continuously held common provider lease described below;
unserialized direct guest/socket writers remain outside that authority. No
adoption, repair, deletion or global default is introduced. Existing-only retained reads acquire the existing lock, compare the
exact binding/birth/directory, and leave record bytes and generation references
unchanged. Pending or missing/foreign state cannot become enrollment by reading.

Before rename, failures retain pending or incomplete staging. After rename, a
publication/directory-sync failure is uncertain: the enrolled pathname may exist,
but the operation returns no successful durable commit. A later retained read is
a fresh data-only comparison and cannot retroactively prove that failed operation
completed, or authorize runtime effects by itself. The lock coordinates these
writers; unsynchronized same-user external mutations are not atomically frozen.
Local synchronous filesystem I/O and trusted transport deadline obligations are
not process cancellation or crash-durability proof. Real private-filesystem and
stand-in tests qualify sequencing/refusal; persistent SQL and full NC05 runtime
retention remain open.

### Native persistent-storage adapter and receipt v4

Persistent startup without an explicit witness tool remains gated before provider
connection or graph/data owner publication. The candidate can select a caller-pinned
Linux arm64 tool through paired `--storage-witness-tool` and
`--expect-storage-witness-tool` options on native `run`/`serve`. The path must be
absolute and the SHA-256 exact. There is no artifact discovery, build, download,
emulation or fallback. Source wiring is not package/ABI or live SQL qualification.
Name, labels, `CreatedAt` and directory device/inode can all alias after an empty
volume replacement; matching that tuple is insufficient. No metadata-only pass
can enable storage or establish unique physical continuity.

The explicit candidate implementation connects `persistent_data::engine` to the existing
native graph Engine. Receipt v4 carries stable data references and exact workload
mounts outside its run-owned container/network inventory. A persistent identity has
no run, plan or generation ID. Graph2 image-only receipts retain their old binding
bytes; graph3 is reserved for the separate source-bearing contract. Persistent
graph4 with a complete enrolled proof may enter the same-boot recovery candidate;
its runtime qualification remains open. Ordinary authenticated compute teardown uses the
original graph owner and never deletes, recreates or replays data or jobs.

All supported mutation paths retain `OwnedGuest` and its original provider
`operation.lock`. The adapter checks the held descriptor against the canonical
private pathname and root incarnation, in addition to the existing process,
guest boot and backing-disk checks. It holds that lease from authoritative absence
through one volume POST and final private owner commit. Supported native workloads
cannot mount a Docker socket or invoke arbitrary guest control; source/file mounts
remain refused, and private-delivery binds combined with storage also refuse in
this first slice. Existing provider Engine/guest writers use the same common lease.
External same-user Docker/guest writers are not serialized by this cooperative
contract. Docker's idempotent POST is not an exclusive creation primitive.

The private graph reservation and synchronized data pending intent precede the
sole original create. The returned name, local driver/default policy, exact labels,
`CreatedAt` and guest directory device/inode are captured and freshly compared
before enrollment. A timeout, lost lock, failed observation or changed identity
returns uncertainty without adopting a later matching row, retrying POST or deleting
data. A visible enrolled file after failed final sync is not successful completion.
An earlier graph's unconfirmed reserved data reference blocks another compute
attempt even after its compute-only retirement. Missing owner state with an
existing volume for that logical namespace also refuses; copied labels or empty
contents do not authorize enrollment.

Retained startup validates the existing owner and physical volume under the same
lease without rewriting its stable binding. Previous compute consumers must have
completed exact retirement. Explicit mounts use `NoCopy`; every image-declared
volume must be covered by exactly one admitted persistent mount, so no anonymous
volume is created. Physical mount membership is exact. Startup/final readiness,
inspection, shared active-run admission and final teardown publication recheck data.
Startup uses the original ingress deadline; read-only data observation and cleanup
validation use a bounded 40-second budget per observation group, without renewing
it per volume; final teardown validation begins a separate group after compute stops.
Compute teardown stops/deletes only recorded containers and their empty bridge.
Persistent volume deletion, pending enrollment recovery and guest/disk rebinding
are not implemented.

`tests/fixtures/native-persistent-sqlite.json` pins the Bun/SQLite programs adapted
from the existing graph SQL fixture. It separates initializer attempts from an
`INSERT OR IGNORE` seed marker/nonce, adds an app-to-database HTTP write/readback,
and keeps `CapDrop: ALL` and `no-new-privileges`. The compiler/lowerer/scheduler
regression uses synthetic observations; it does not execute SQL or prove Engine
behavior. The first real native acceptance must use a source-pinned cached Bun
image ID and two independent compute generations of this same logical data slot:

- First startup records the exact data owner/birth/directory and seed nonce, requires
  a fresh successful initializer attempt, and proves the app HTTP SQL write/readback.
- Authenticated down retires only its exact compute inventory. The volume identity,
  SQL marker, seed nonce and written value must survive unchanged.
- Fresh up uses new compute IDs and the same data identity. The initializer process
  runs again and increments the attempt table once; the seed nonce stays unchanged.
  SQL initialization is idempotent, not a cached completed-job result.
- Known initializer failure prevents dependent starts. Pending or missing owner
  state, lock loss, a copied-label replacement with changed birth/directory and
  changed guest identity refuse before dependent effects; uncertainty retains
  receipts/data without an automatic create/adoption/delete retry.

The root-witness continuation must reuse the reviewed directory-xattr contract:
an independently random name/value is persisted by the owner, then exclusively
created only during the original enrollment with `XATTR_CREATE` on a retained
nofollow root descriptor, synchronized, and independently reread with exact
descriptor/path/root checks. Retained startup only reads; missing/changed witness
refuses without repair. Whole-root/xattr copying remains outside the claimed
guarantee. The historical metadata-only checkpoint did not implement that helper
boundary; the witnessed continuation below connects its source without claiming live qualification.

These runtime/SQL gates and replacement safety are not yet qualified by this source implementation. Stock
PostgreSQL parity remains a separate NC05 gate requiring authored ownership/user
or a specifically qualified capability policy. This slice guesses no UID/GID,
changes no volume permissions, and adds no capability to make a stock image work.
# Witnessed runtime enrollment (candidate)

The separate persistent owner version2 stores its expected root xattr in the private
pending intent before the single original volume create. It captures the original
volume and root UID/GID/device/inode, seeds with `XATTR_CREATE`, independently verifies
the root, and only then publishes enrollment under the original private lock. A missing
or changed witness refuses retained reads without repair. Version1 metadata records
are not upgraded or treated as continuity proof. Ambiguous create/seed retains the
intent; publication after rename can be uncertain even when an enrolled file is visible.

Native receipt4 may describe a separate pinned guest tool installation, including the
original directory and helper identities. This control path shares the existing relay
artifact/upload boundary and uses private descriptor input under the original operation
deadline. Dependency-free legacy graphs continue to install no guest artifact. Tool
receipt parsing grants neither installation nor storage authority. Startup selects only
version2 owners, publishes the current run/tool reservation before upload, then reopens
the complete saved helper against the current receipt before every owner proof. Metadata
selection alone cannot authorize a mount. Every receipt write requires new admission.
The one-run verifier lease can read another retained data owner only while both its own
tool receipt and the target receipt remain pinned; it cannot seed that other owner.
The exact Preparing reservation is excluded from capacity accounting only while every
resource is still reserved without an ID. All other uncertain attempts continue blocking.
Each installation or proof transport publishes one exclusive synchronized
`storage-call.pending` leaf before dispatch. Only its issued value clears the exact
inode after known completion and fresh admission. Unknown replies or interrupted
publication retain this fence across fresh provider leases; neither reopening nor
a new storage attempt can replay it or create a competing verifier. No command
resumes or repairs a retained marker. Receipt2–5 wire formats do not change.

The initial process policy is explicit Bun with an empty entrypoint, UID/GID0, dropped
capabilities and no privilege gain. The maintained SQLite initializer/web/check corpus
is the first live acceptance target. Captured root UID/GID remain exact; a PostgreSQL
entrypoint or owner handoff is refused rather than inferred from unchanged inode/xattr.
No permissions are changed. The separate `hack-storage-root-witness` binary target
uses the same bounded codec/Linux kernel implementation and emits only closed replies;
its artifact, guest transport, durability and real SQLite lifecycle remain live gates.

Inspect and cleanup reopen the saved verifier without requiring a current host artifact.
Cleanup verifies content before effects and retains data and verifier dependencies after
workload removal. A complete Ready receipt4 may enter the existing same-boot dead-owner
cleanup protocol; actual owner2/root/xattr checks still precede cleanup effects. Partial
installation, pending enrollment, lost proof or unknown transport never authorizes
repair, seed replay, data deletion or migration. Receipts2–5 retain their wire shapes;
version1 metadata owners remain separately decodable and never become continuity proof.

Saved helper re-admission is read-only and requires the same complete tool reference,
guest/boot/disk, canonical private directory chain, and receipt inode and bytes before
and after transport. A receipt transition requires fresh re-admission; missing or partial
installation never triggers upload, repair or seed. Retirement consumes the issued
handle and checks the complete bounded native receipt inventory under the original
provider lease. Every saved dependency, including a Removed receipt4 that still proves
retained data, prevents deletion. No receipt archival or proof withdrawal is implemented,
so ordinary workload removal cannot retire its verifier. A separately eligible handle
can remove only its exact helper, owner file and empty original directory; an ambiguous
result has no retry, follow-up cleanup or crash-resume authority. These source and
stand-in transport controls do not qualify guest execution or enable storage startup.
Tool handles are bound to one run on its original Engine/provider lease. The first
admission binds that run for the lease's entire lifetime; another run on that lease
refuses before transport. Its constant-size volatile state is shared by all sibling
handles; claiming retirement before transport permanently revokes them, even if failure
leaves guest files unchanged. A fresh lease cannot accept an older handle and has its own
independent run authority. There is no count limit shared across operation leases.
Active tool transport also prevents retirement; uncertain transport revokes sibling
handles rather than treating guard destruction as proof that a guest command settled.
The shared artifact reader now requires a current-UID regular file with one link,
no group/world write permission, and matching held-FD/path identity and bytes. Legacy
relay graphs with dependencies use that stricter reader and its fixed
`guest_tool_artifact` refusal; dependency-free graphs do not read an artifact.
Whole-root copies retaining the exact xattr remain outside this witness guarantee.
Stock PostgreSQL remains a separate ownership/capability acceptance gate.

### Frontend-owned finite hooks

Normal native graph compile/review/plan/run/serve still refuse host intent. Explicit
`frontend-plan`/`frontend-serve` accept a private source-v3 envelope only when its
pinned finite-hook permit and active owner match the original frontend parent PID,
UID, run, project/branch and compiler semantic hash. Permit/owner bytes, incarnations
and canonical private parent are rechecked through preparation and effect fences.
Finite normalized host intent stays ephemeral in `NativeInputs`; it is not discarded
or serialized in graph receipts. Source/storage/topology admission and receipt versions2–5 are
unchanged. The TypeScript frontend owns phase intent/completion, managed hook values,
supervised host children and owner-mediated stop; Rust owns workload readiness and
exact native cleanup. See [finite hook lifecycle](../../docs/reference/native-authored-commands.md#finite-host-lifecycle-hooks)
for uncertainty and recovery limits.

The separate source-version5 frontend permit additionally binds the private persistent
process owner and, for execution, its ready document. It admits exactly the normalized
process-name selection and compiler-verified host-context or external HTTP(S) endpoint
references. The frontend uses Hack's existing mux controller and private one-use command
delivery; no command/value is serialized in graph receipts or mux argv. Standalone graph
commands still refuse all host intent. Source5 refuses live-source/storage/topology
intersections and guest/routed/TCP endpoint delivery. See
[supervised host processes](../../docs/reference/native-authored-commands.md#supervised-host-processes)
for stop/recovery and current qualification limits.

### Native guest endpoint observations

`provider::graph::native::endpoints::observe` adapts a decoded native receipt and
captured Engine inspections to the existing `GuestEndpoint` representation. It
requires a Ready receipt, the current boot, the selected started container's exact
ID/name/image/native labels and readiness, and the complete ordered declared
attachment set. Every network must match its recorded ID/name/labels/bridge policy;
container and network must agree on endpoint ID, private IPv4 address and membership.
Captured running/paused/restarting/dead/OOM flags must be explicit booleans proving
running without pause, restart, death or OOM; missing or malformed flags refuse.
The primary comes from the receipt, never from inspection order. A secondary
attachment replacement also changes the generation. The native generation domain
is separate from legacy graph generations and includes immutable receipt identity,
boot, selected service/port, StartedAt and every attachment identity. Mutable
lifecycle phases and terminal observations are excluded from the hash. Legacy
generation encoding is unchanged.

This is an observation-only foundation with no runtime or frontend caller. A parsed
receipt, captured inspection or generation hash is not a source/ownership capability,
bridge reservation, host publication or reachability proof. A later authenticated
owner must bracket current source/data/receipt/boot and live observations across
awaits under its original cancellation/deadline, then use the existing bridge and
publication owner before private value delivery. No normalized Compose receipt is
constructed. Source5 guest-service, routed and TCP delivery stays refused.

The common-corpus acceptance still requires a guest-dependent persistent host
consumer under the existing controller/private IPC, launched only after authoritative
healthy publication. It must bind run/review/boot/member/start/attachment generation,
slot and reservation; prove normal stop, cancellation, recovery, source/member drift
and foreign-owner refusal; and retain unknown outcomes. Host providers must still
start before their guest consumers, and unsupported cycles must refuse before effects.
Routed HTTPS authority and a typed TCP projection remain separate gates. Portable
captured-inspection tests qualify none of those live behaviors, installed execution,
old-receipt recovery or full NC05 corpus acceptance.

### Restart-policy publication supervision

The Compose graph foreground owner checks published and routed services every
second when their receipt admits an engine restart policy. A changed endpoint
generation requires the same container ID, owned labels, original boot and full
network attachment. The owner fences complete retirement of only that bridge,
retires its host publication and reaps its publisher before reserving and launching
a fresh bridge. Each reservation has one launch. A host port taken in the gap
refuses without endpoint values and leaves that publication retired; the owner
does not retry it automatically.

Provider lease contention before observation or retirement defers that work to
another tick, retaining the original publisher and reservation. Once a lease is
acquired, failures remain errors; admitted or uncertain effects are never retried
merely because their error happens to be `provider_busy`.

Routes retain native HTTP healthy readiness. The owner rearms a dead probe exec
with a fresh sample generation after an ownership-verified incarnation change,
using an allocation-capable engine lease only after cleanup-only observation
detects a change and releases its lease. Allocation acquisition contention or
resource pressure defers rearm; ownership and generation are revalidated after
acquisition, and subsequent errors remain failures. Idle ticks require no allocation
admission. Cleanup-only
connections continue to reject exec create/start requests.
It keeps the mounted state directory and prepares only the prior generation’s
private samples under the existing probe lock; the stopped-container reset path would
unmount state still held by a running replacement. Uncertain exec intent is not
replayed. Other native HTTP probes, host dependencies, managed environment
delivery and dependency caches still refuse restart policies.

Portable tests and finite models do not qualify engine restart behavior. Native
host acceptance must crash a policy-managed published service and routed service,
observe unchanged container IDs with new StartedAt/endpoint generations, then
prove fresh requests succeed on the original port and hostname. Also replace an
owned container with a foreign/copied-label container and occupy a host port
after retirement: no forwarding may reach the replacement, and the busy bridge
must remain retired. Stop must disarm policies and leave no publisher or relay.

### Legacy published-port cleanup acceptance

The opt-in tests under
`provider::graph::foreground::native_test::same_boot_absent_relay::legacy_enrollment`
construct the legacy Ready/Pending state through the actual failed cleanup:
they signal only their exact publisher child and observe its exit with WNOWAIT,
so the unreaped publisher makes native stop fail before its owner exits. Both
SIGINT-cleaned endpoints and SIGKILL-left socket/identity files are exercised.
A separate live-orphan variant pauses cleanup before retiring the publisher and
kills only its owned owner process. They
exercise same-boot recovery, a retry after publisher exit but before registry
publication, the audited successor-boot path, retained volume contents and a new
graph reusing the released port/bridge. No old receipt or coordinator is fabricated.
Both boot paths also interrupt the publication registry after its pending bytes
are synchronized but before rename. The predecessor path additionally interrupts
after the stopped receipt commits and before the recovery-intent completion
digest, then verifies that cleanup resumes before publication retirement. It also
interrupts after the completion digest commits and before dependency release;
the dependency-free fixture verifies publication retirement across that boundary.
It does not exercise a held dependency reservation. The macOS reservation-file
unit tests cover that tail and its capacity reuse/refusal checks. The completion
digest proves guest cleanup, not this host-side tail.
They need a caller-prepared disposable capacity-one pool, a matching all-feature
CLI, a pinned BusyBox image with `sh`, `httpd` and `sleep`, an exclusive host port
and an external 300-second watchdog. Set `HACK_LOCAL_TEST_ROOT`,
`HACK_LOCAL_TEST_BINARY`, `HACK_LOCAL_TEST_IMAGE` and `HACK_LOCAL_TEST_PORT` as for
other isolated native fixtures. The tests retain their generated data receipts
for inspection; stop the disposable pool after qualification. They are ignored
on ordinary test runs and do not qualify recovery until executed on Apple Silicon.


### Foreground lifetime and retained owner control generations

The native foreground event queue watches the exact frontend parent and every
retained publisher Child. SIGHUP is handled by both frontend and owner as a
retaining stop request, including restored/restarted owners. Frontend loss requests ordinary retaining cleanup.
A non-reaping child-exit check takes no provider lease, so healthy publishers do
not contend with launch or status. Publisher exit is reaped promptly; before
reaping, the owner pins the exact
native birth and any committed/pending registry generation. Its exact exit proof
is retained in memory across a failed registry write and durably recorded before
cleanup. A readable different birth at a reused PID proves the recorded publisher
gone, without authorizing a signal to the replacement; unreadable birth refuses.

Each new owner process derives a control generation from its native PID, birth
time and UID. Executable-path changes do not change that lifetime identity. The startup receipt binds that generation to its control directory.
Retained restore therefore cannot reuse the predecessor's unfinished coordinator,
even on the same guest boot. Missing generation selects the unchanged legacy
run/boot directory. Pre-admission recovery derives the new directory from the
exact recorded dead process, falling back to the legacy directory for old owners.
Neither path overwrites or acknowledges an old coordinator.

After graph recovery, frontend `down --recover` also recovers its captured dead
frontend finalization under the existing exact-attempt lock and side-effect
proofs. It exits zero with data retained and permits plain `up`. An external down
also produces the confirmed-stop closing line in the original foreground.


A publisher-only exit after readiness is reported as a bounded, run-bound frontend notice once
its exact direct child has been reaped. It leaves the project's compute running
and the authenticated owner available for `hack down`; it does not trigger a
long guest cleanup or automatically recreate the publisher. `owner-status`
reports retained port children as down, and ps/status preserve service rows and
show that publication state. The owner enables notices only after flushing its
readiness frame; startup reaping still records exit proof without emitting a
notice. The frontend ignores a bounded, run-matching notice before readiness so
it can await startup cleanup and report the native failure code and log tails.
It decodes notices after readiness,
including multiple frames in a chunk and partial frames across chunks. Notices
and status are presentation, not cleanup or replacement authority. Notice delivery
is best-effort: a frontend may close its stdout pipe before the owner reaps an
exited publisher. A failed notice must not prevent authenticated retaining cleanup;
native identity and journal failures still refuse. Healthy
siblings still require their current publication proof.

When a retained provider process names an earlier versioned executable, lifecycle
verification first checks the matching prepared-provider record. A confirmed pin
mismatch reports `provider_pin_changed`, rather than interpreting that path as a
changed PID file. This diagnostic grants no cross-version recovery authority;
use the release that started the pool for recovery and stop, then prepare a fresh
home for the current pin.
