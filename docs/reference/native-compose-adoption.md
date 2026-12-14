# Legacy Compose adoption

> Contributor reference: this page documents the internal Compose adoption protocol and qualification contract for Hack contributors rather than general end-user CLI documentation.

The private `acquireLegacyComposeAdoptionBinding` API verifies the existing
Compose instance and named data volumes. That acquisition remains read-only.
The separate explicit `hack config adopt` owner can switch a qualified stopped
instance to native authored selection while retaining its original resources.
`hack config adopt --dry-run` reports field provenance, compiler admission and
existing-resource counts without writing private state or active inputs.
Preview and preparation use the same mapping for the verified binding. A
retained route maps its service labels to `/routes/http/<service>` with code
`existing_routing_binding`. Any refused field makes the preview incomplete,
even if a projected candidate passed compiler validation. Neither path copies
data, creates replacement volumes, relabels resources or changes engines.

Before reporting a complete adoption preview, Hack checks the same project,
`.hack` and Git folders that preparation opens. It also checks existing
`.hack/.internal` and private adoption directories without creating any.
A mode refusal reports `unsafe_adoption_directory_mode` without paths or
source values. A preview does not reserve the checkout. Adoption checks it
again before writing.

Use `config adopt --dry-run` to check an existing project. File import
can map `dev_host` but cannot verify who owns a named volume. For a
standalone project with named volumes and no matching route, both
previews can report `dev_host_with_storage_requires_retained_route`.
Keep the current files and volumes. A supported route with matching
containers can still qualify for adoption even when file import cannot
recreate the project.

`hack config adopt`, including `--dry-run`, requires the Compose backend: the
preview reads the Compose backend's existing containers and volumes, and adoption
hands them to native configuration on that backend. With another
`HACK_RUNTIME_BACKEND` (such as `native`, the native preview's `hack-next` default on Apple Silicon macOS), both refuse
with `E_NATIVE_PROJECT_UNSUPPORTED` before reading anything and name the rerun,
for example `HACK_RUNTIME_BACKEND=compose hack config adopt --dry-run`. The
selected runtime is not changed.

## Authored identity and storage intent

The owner shares the [import preview](native-config-import.md) source acquisition:
the exact `.hack/hack.config.json` and `.hack/docker-compose.yml` pair, bounded
regular files, strict maintained parsing and private original-byte freshness.
Matching explicit canonical names in both documents are required. There is no
caller-supplied resource name or directory-name fallback. The qualified branch
selection below accepts `--branch` as a selector, never as a resource claim.
Dotenv inputs, symlinks, competing input families and source changes refuse.
Canonical managed-env layers require the version 3 path below; the bounded typed
local mapping uses version 4 and preserves the effective legacy selection.
The private adoption owner additionally accepts exact-root linked Git checkouts
verified through the existing bounded Git owner. Separate Git directories and
nested project roots remain outside this linked-checkout slice; ordinary import
preview still refuses `.git` files.

Static linked checkout receipts use private version 2. They bind the raw `.git` pointer,
administrative backlink and common-directory pointer, together with the held Git
administrative, common and primary directory identities. Pointer edits, redirected
paths, replaced directories and lost linkage refuse before publication or engine
effects. These private identities and digests never enter public reports. Existing
static directory checkout receipts retain version 1 and their original wire shape.
Canonical generated-source adoption uses version 3 in either qualified layout.
An admitted typed local file selects version 4; existing versions 1–3 keep their
wire shapes and their original local-input refusal.
One static project-owned custom bridge selects resource binding version 3.
Without dependency or health declarations it retains private manifest and
receipt version 6; the closed started/exec-health intersection selects version
10. Both owners refuse generated managed sources, typed local inputs, jobs and
unqualified network shapes. Other receipt versions do not gain this combined
authority; older readers refuse version 10 rather than reinterpret its binding.
Exactly two static project-owned named bridges select private manifest and
receipt version 11 with resource binding version 5. Every bridge declares an
explicit `internal` policy, uses the local bridge driver, and has at least one
closed service attachment. The owner binds each original bridge ID, creation
record, policy, configured bridge IDs and endpoint aliases, and complete live
member inventory. It rechecks those identities before retained effects and
final publication; stopped endpoints may omit aliases but must retain the exact
configured bridge IDs. Default, external, ingress, third-party and additional
bridges, as well as generated sources, health dependencies, jobs and other
unqualified family intersections, still refuse. This version keeps the original
containers and volumes; it does not silently replace either original bridge.
Any later newly created native generation needs its own explicit topology and
data acceptance. Earlier receipt versions retain their narrower authority.

Private manifest, receipt and resource binding version 13 admits one existing
branch instance per checkout. The authored config and Compose names remain the
base name; the exact original physical project is `<base>--<selected-branch>`.
In a linked Git worktree with `worktree.auto_branch` enabled, omission selects
the existing effective branch using the ordinary read-only Git resolver,
including its collision suffix. An explicit `--branch` selects the same saved
slug. The owner binds the raw default Git branch, selected slug, physical
project, both original input bytes, the sole canonical branch runtime fragment,
its file and directory identities, complete original container/network IDs and
volume creation identities. It verifies the fragment against the ordinary
runtime-host metadata builder and the actual Compose config-file labels and
hashes. It never creates a branch, writes an override, registers a project or
recreates resources. A changed default Git selection refuses; the original
explicit slug can still select the same saved receipt for recovery or rollback.
One checkout cannot retarget a prepared branch generation. Branch routing,
managed env, source binds, owned custom bridges, jobs, build, files, health
dependencies and other mixed families remain unqualified in version 13.
A dry run of the default linked checkout rejects these combinations too.
`--dry-run --branch` refuses until its selected preview has a separate owner.

The static retained-container slice also inspects relevant filenames in the
verified primary checkout when local inheritance is enabled. Managed-env,
dotenv, typed local settings and legacy extra-host aliases refuse without reading
their contents. The existing explicit `inherit_local: false`, CI and slim-runner
exclusions still exclude that primary scope. Inherited inputs added after
preparation refuse publication or later retained-container mutations; they cannot
be silently applied or ignored by a fresh migration. The version 3 owner below
qualifies canonical generated sources and managed layers separately.

A private read-only prerequisite now acquires managed values for a strict legacy
source capability. `LegacyAdoptionManagedEnvAdmission` binds the selected source,
verified inherited primary, overlay, declared scopes and runner exclusions.
`acquireProjectEnvForLegacyAdoption` shares the native owner's bounded raw-layer
acquisition, precedence, tombstones and existing key/decryption owner. Selected
managed syntax uses the strict importer parser and a closed field mapping;
alternate inputs and unknown scopes refuse. Metadata needs no key or decryption,
and values and freshness callbacks must remain private runtime inputs. Neither
raw values nor callbacks enter public reports; only names-only metadata is
serializable. Rechecks detect changed raw bytes
before and after value delivery; they do not freeze editors. These APIs grant no
write or engine authority. The version 3 adoption owner consumes this acquisition
with ordered generated provenance and durable raw-byte rechecks. Its maintained
managed inheritance acceptance remains separate from the static Docker evidence.

The pure `planLegacyComposeAdoption` prerequisite retains original field pointers
and positions. It reuses all preview mapping refusals, including unknown fields
in inactive profiles, then qualifies only these additional storage fields:

| Original Compose field | Existing binding |
| --- | --- |
| Nonempty top-level `volumes`, with empty/null declarations | Exact existing `<project>_<logical-volume>` name |
| Volume declaration with only a static `name` | That exact existing name, retaining the logical Compose volume label |
| Service short mount `volume:/absolute/path[:ro\|rw]` | Declared named volume, exact canonical container path and read/write mode |
| Long mount with only `type: volume`, `source`, `target`, optional boolean `read_only` | The same existing volume, path and mode |

Every declared volume must be mounted. Duplicate physical names or container
targets, anonymous/bind mounts, interpolation, path normalization, external
volumes, custom drivers/options, volume subpaths and unknown mount fields refuse.
This prerequisite produces a private identity intent, not a native candidate or
compiler acceptance. The default import command still refuses volumes and mounts.

## Existing resource verification

The version 5 retained owner, and version 10 when combined with the static
owned bridge, support the closed started/explicit exec-healthy subset above
without recreating containers. They journal the whole original
selection, starts exact original IDs in dependency order, and waits for an
authored healthy edge before starting its dependent. A started edge does not
wait for health; final successful startup still requires every explicit probe
to be healthy. Stop uses reverse dependency order; restart stops in reverse
order before starting through the same readiness gates. Partial graph selection
refuses before a journal or effect. The same ordering applies to explicit
`config adopt --stop` and interrupted stop recovery.

Each effect rechecks the held source, original resource and receipt authority.
Versions 5 and 10 require one finite operation deadline; all source, configuration and
resource reacquisitions use its remaining clock, including final verification.
Fresh bounded original-ID observations and the shared process runner use one
operation deadline and cancellation owner. Failure, drift, cancellation or
unverified final readiness retains the pending journal; only explicit verified
stop recovery can clear it. A retained operation that reaches its caller deadline
refuses with its own fixed message ("reached its caller deadline"), not the
source-or-binding-changed message, which only an observed drift issues.
`hack up`, `hack down` and `config adopt --stop` pass the Compose
startup budget as that deadline. Every adopted project command (`up --detach`,
`restart`, `down`, `ps`, `logs`, `exec`) starts one such deadline before it opens the
store, and each store inspection phase takes the time it has left, capped at 60
seconds, instead of a fixed 15-second clock. Publication file moves, rollback
restoration and scoped routing revalidation retain that live remaining budget;
copying their operation context cannot restore time already spent. When that deadline expires the command
returns `E_STARTUP_TIMEOUT` with the "reached its caller deadline" message, not
`E_CONFIG_INVALID`. An expiry-driven signal abort keeps that timeout
classification even if its timer fires in the last rounded millisecond. A timed-out
engine inspection also keeps the timeout classification when no aggregate caller
deadline was supplied. A caller's SIGINT or SIGTERM cancellation returns `E_CANCELLED`
and retains pending ownership; it is never an invalid-configuration refusal.
These rechecks do not freeze external editors or
the engine atomically. Public output remains field/count/status metadata;
capabilities and authored probe arguments are private. Prior versions 1–4 keep
their existing execution behavior, and older upgraded owners refuse version 5
before engine/key reads. Unmodified older launchers still require the previously
documented upgrade boundary. Version 5 does not authorize completed jobs;
container recreation remains unsupported.

The distinct version 7 receipt and manifest support explicitly mapped completion
jobs in a static authored pair with the original default bridge and binding version
1. Names, full container IDs, source/configuration hashes and volume witnesses stay
unchanged. Generated/managed inputs, typed locals, profiles, custom networks, routes
and host hooks remain refused for this family before resource effects or value
acquisition. Jobs require no health check and a disabled observed restart policy
(`no` or the daemon's empty spelling), with zero retries; authored restart omission
stays omitted. Version 6 is reserved for its
separate static-network work and grants no job authority.

Start and restart capture each job's prior daemon `StartedAt` immediately before
an admitted exact-ID start. The successful child and a fresh nonzero UTC timestamp
at nanosecond precision, followed by exited status and exit zero, are required
before starting dependents. Fast jobs need not be observed running. Old exit zero,
equivalent timestamp spellings, unknown facts or a fresh nonzero exit cannot satisfy
completion. The real ordered adapter alone can issue a private one-use completion
bound to this invocation's candidate, resource binding, source capability and
deadline. Injected schedulers, numeric zero, cloned or replayed completions cannot
clear the pending journal. Final publication reacquires all exact workload facts
and rechecks source, receipt, original ownership and the same deadline.

Stop and `down --recover` stop only the original IDs in reverse dependency order;
they never replay jobs. A failed start, cancellation, changed inputs or uncertain
postcondition preserves pending. Restart is an explicit new forward attempt on the
same IDs. Stopped rollback retains data and restores the held legacy pair. These
cooperative daemon observations do not prove hostile-engine resistance, clock
authentication or exactly-once business effects. The finite offline job model and
synthetic owner tests are separate from the required maintained two-worktree SQL,
interruption and cleanup acceptance.

An ordered observer or scheduler refusal can add a fixed
`legacy_adoption_refusal: {stage, reason}` to the JSON error detail. The category
identifies the rejecting boundary without exposing daemon output, resource IDs,
SQL or environment values. It does not assert which effect occurred; other
ownership failures keep the existing fixed generic error.

The maintained `native-compose-adoption-dependency-worktrees` selector exercises
an explicit exec-healthy edge and a short started edge whose target has no health
probe. It uses two original SQL volumes and checks actual ordered ID starts,
unchanged-source partial stop recovery, active-candidate raw drift refusal and
same-identity byte repair, separate rollback and
exact owned cleanup. It requires the current compiled CLI and companion compiler;
it does not qualify completed jobs or container recreation.

## Retained basic builds

The distinct version 9 owner handles existing basic build-only services with
qualified named data volumes and the existing default bridge. Context, relative
Dockerfile and target use the closed import mapping, with current local files
additionally verified. A service must omit `pull_policy`: explicit `build`
requires builder execution and cannot be satisfied by starting an old image.
The owner never builds, pulls, creates a container or substitutes an image during
the format switch or retained execution. Explicit rebuild/recreation requests
refuse. Image-only binding APIs and versions 1–5 retain their prior contracts.
Versions for custom networks, completed jobs and retained files are separate;
their combinations with this first build proof refuse, as do profiles, readiness,
managed/generated inputs, typed locals and literal-dollar build paths.
Pure preview can map a qualified custom bridge alongside a basic build; retained
build adoption refuses that intersection before opening context files, including
inactive workloads.

Included context files, the Dockerfile, optional root and Dockerfile-specific
ignore files, and their safe filesystem identities are privately pinned. The
names-only private env/local layout refusal precedes the context walk and is
rechecked afterwards; known private material added mid-walk is never opened as
an included file. A Dockerfile-specific ignore file takes precedence, while presence and bytes of
both files remain bound. The pinned `@balena/dockerignore` Moby port handles only
the qualified case-sensitive grammar: literal normalized paths, `!` negation,
bare `**`, blank lines and comments. Other globs, escapes, BOMs and ambiguous
paths refuse. Every possible adopted-owned path must be excluded by the effective
rules, including Git markers, `.hack/.internal`, `.hack/.branch` and the switched
authored files. Excluded subtrees are not read. Parent negations include
descendants: `**` followed by `!.hack` does not isolate future private outputs.
Such a context refuses unless later literal exclusions close those paths.
Root and `.hack` contexts can qualify through these exact exclusions.

The maintained `native-compose-adoption-build-worktrees` acceptance explicitly
requires Buildx's default Docker driver, `DOCKER_BUILDKIT=1` and
`compose build --builder default` for fixture bootstrap. It never creates or
bootstraps a separate builder. Its private fixed-stage evidence retains the
complete fatal-decoded synthetic COPY reply before applying the unchanged file
and hash oracle. This separates builder qualification from source/image guards;
it does not infer which builder caused an earlier failure or prove cache ownership.

One acquisition is limited to 16 builds, depth 32, 256 captured entries, 4096
directory names, 16 MiB of bytes and a 48 KiB private proof; the existing stable
file owner also limits each file to 1 MiB. Included byte, identity or mode changes,
included additions/removals, ignore presence changes and unsafe paths refuse.
Same-inode exact byte repair can restore a saved proof; it does not repair a
strict prepared authored-source timestamp or make editor races atomic.

The selected read-only Compose query supplies each original image reference.
Container IDs and birth, image IDs and birth, and current tag resolution must
match the privately saved observation, along with the existing config hashes,
mounts, network identity and volume creation identities. No image environment,
command or layer contents are read. These facts attest the current retained
image and current included source separately; they do not establish which source
historically built that image. Missing images or retargeted tags refuse before
effects. No image ownership for removal is granted by this proof.

Preparation, dry-run and saved execution use the same closed owner. Public output
contains field provenance and counts, never context hashes, image references or
private capabilities. Version 9 requires a finite remaining mutation deadline,
the whole original selection and the existing signal/process-group owner.
Starts, stops and recovery consume original IDs; source or image drift retains
pending evidence. Rollback restores the exact original authored inputs after
verified stop and keeps their original data. Older upgraded owners that know
only versions 1–5 refuse the new proof; this is not a universal old-launcher
fence. Current Moby/BuildKit ignore parity and maintained two-worktree SQL,
image/ID/birth, recovery and rollback acceptance qualify this slice separately
from pure preview and synthetic model controls. Broader Compose adoption parity remains open.

The maintained `native-compose-adoption-build-worktrees` scenario requires
explicit selection. It bootstraps two disposable Postgres images, checks the
complete `COPY .` projection for root/Dockerfile-specific and default `.hack`
contexts, and then permits only captured metadata queries and journaled original-ID
starts/stops. Format switch and saved consumption cannot reach a builder. Its
source and candidate drift controls retain pending ownership, preserve the other
worktree's SQL row, and restore both original configurations through rollback.
The fixture issues a recovery-stop transport capability only for the exact
`down --recover --json` invocation. It can stop the original IDs while the active
generation retains its interrupted start journal; publication, generation,
complete service selection and daemon checks still precede each effect. Private
per-invocation evidence records closed operation/substage names and CLI exit/code
classifications before caller assertions, without reply values or arbitrary errors.
Exact fixture image removal requires its captured new ID/birth, sole tag, fixture
label, unchanged daemon and no remaining container references. A local final
image may expose one digest for that exact repository and captured image ID;
other digest aliases refuse. The fixture privately journals the exact new
image graph after each bootstrap build. Only fixture-labelled, untagged parents
on its complete chain to the captured original base qualify for disposal, in
child-before-parent order with nonforce `image rm --no-prune`. A builder exposing
no parent qualifies only its single final object. Unexplained new images, foreign
labels or references retain the failed fixture. Only an absent `Parent` key
defaults to empty; an explicit empty parent is preserved and malformed present
values still refuse.
The known Compose project, service and version labels must match the exact
fixture project, `db` service and selected Compose release. Other label names
remain refused. Full original image inventory
and tags must be restored; inventory bounds are not relaxed for new objects.
General builder cache is retained; cache reclamation and historical image-from-source provenance remain
unqualified. Fixture source/model checks alone do not establish live builder or
data-preservation acceptance.

The version 4 typed-local slice reads optional `.hack/hack.local.json` at the
selected checkout and verified inherited primary in the same issued private source
acquisition. It accepts only `schema_version: 1` and an optional `environment`
container with `default_overlay`; an empty environment container inherits, explicit
`null` selects base, and a canonical string selects that overlay. The existing Rust
compiler resolves project, primary and checkout precedence. The final selection
must equal the actual legacy default; adoption does not silently apply a different
local selection. Unsupported routing, open, host-binding or other fields refuse
even when a later layer would shadow them. Ordinary import preview still refuses
typed locals. Existing inheritance opt-out, CI and slim exclusions omit primary
acquisition rather than reading an excluded scope.

The private projection version 2 proof binds local presence, raw bytes, device/inode,
mode, link count and owner alongside the existing Git-family and ordered generated
source proofs. In-flight reads also check timestamp stability. Saved execution and
rollback recheck without keys or decryption; an exact byte repair on the same safe
inode can restore a saved proof, while replacement, addition or removal refuses.
Public provenance contains document roles, field pointers, positions and mapping
status; local selections and digests remain private. Older upgraded owners refuse
version 4. This does not extend the selector guard to unmodified old launchers or
make editor races atomic. Original generated bytes, Compose configuration hashes,
resource IDs and named data volumes must remain unchanged. Synthetic and compiled
controls qualify this mapping separately from a maintained live typed-local SQL
adoption/recovery/rollback gate.

Bounded queries select all resources bearing the exact Compose project label,
plus expected names that could collide. Unrelated resources are not inspected.
Each service must have exactly one ordinary replica with the exact selected
`.hack` working directory and original Compose file label. Version 3 additionally
requires the exact ordered canonical runtime and managed-env file labels. Extra
replicas, one-offs, missing services, different checkouts, alternate generated
fragments and native resource markers refuse. Immutable container IDs and observed names are
retained; names are not regenerated for adoption.

Every requested volume must already exist, have matching project and logical
volume labels, and use the local driver with no driver options. Verification
captures its exact name, creation timestamp and mountpoint. The observed container
mount must use that exact name and mountpoint at the authored destination and
mode. Missing volumes refuse; a fresh empty database cannot satisfy this check.
Every volume remains anchored by a retained container ID that references it.
[Docker volume inspection](https://docs.docker.com/reference/cli/docker/volume/inspect/)
exposes names rather than immutable IDs; creation timestamps alone are not a
sufficient ownership token. Docker [refuses removal of a referenced volume](https://docs.docker.com/reference/cli/docker/volume/rm/),
so retaining and rechecking the referencing container IDs matters.

The selected Compose bridge must match its project and logical labels, immutable
ID, local bridge driver, internal policy and creation timestamp. Versions 6 and 10
require one explicitly named, project-owned, non-default bridge with one
explicit attachment per service and static, unique aliases. Every retained
original must configure that exact network ID; active endpoint membership must
exactly match the running originals. Its active endpoint aliases must equal
the authored aliases plus the original container and service names.
Stopped originals remain bound through their configured network IDs even though
Docker removes their active endpoints. A stopped owned-bridge endpoint may expose
no aliases, but cannot acquire a different configured network ID. This transient
running state is not saved in the resource binding. Other authored network
policies remain unsupported. Version 11 applies the same exact per-bridge proof
to two distinct original named bridges, checking each complete live member set
and each service's closed one-or-two-bridge attachment and aliases. Neither a
shared network ID nor a partial member observation can stand in for the other
bridge. Engine ID, resource inventories and source
bytes are rechecked, and acquisition compares two complete private observations.
Container observations bracket the active-member read. If an original changes
running state while all immutable facts remain verified, the mixed observation
is discarded within the same aggregate deadline and output allowance. Foreign
members, replaced identities and stable membership mismatches refuse immediately.
Docker keys an endpoint that is not joined to a sandbox as `ep-<endpoint>`. This
happens for a moment while any container starts or exits. Such a member is never
attributed, admitted or saved: the observation is discarded and re-read within
the same deadline, and a placeholder that persists until the deadline refuses.
This is not an atomic daemon snapshot: delayed endpoint removal can still refuse,
and fresh successful job completion remains the scheduler's separate decision.
The Docker routing environment is captured for later comparison. Queries never
request container environment or full image configuration; version 9 additionally
reads the minimal image reference, ID and birth described above. This retained-resource authority
keeps the original bridge and container IDs through stop, saved restart,
recovery and rollback; it does not authorize a later newly created native
generation to take over those identities. That transition needs a separate
topology and data acceptance proof.
Execution admission also
compares Compose configuration hashes from the saved ordered sources with the
engine-created `com.docker.compose.config-hash` label on each original container.
Those private digests never enter reports, authored files or resource labels.

Only counts, a version and `adoption: not_performed` enter the public result.
Frozen non-enumerable `assertFresh` and `resolveBinding` methods retain source
freshness and exact private identities. Callers must pass the current checkout
selection to either method. Private returned binding facts must never enter logs,
public reports, engine labels or unrelated receipts. Cancellation and failures
use fixed redacted messages and the existing bounded child/process-group owner.

## Explicit stopped transition

The separate private `openLegacyComposeAdoptedGenerationStore` owns versioned
legacy-backed generations under `.hack/.internal/legacy-compose-adoption-v1`.
Preparation self-acquires the same bounded source and resource binding, validates
the private candidate in memory with the matching compiler, and synchronizes
immutable source copies, candidate and binding before committing its receipt.
Public claims contain status and counts; private identities and callbacks are
not serialized. Orphan preparations are retained as evidence after a refused
transition. The native version-one receipt and manifest contract is unchanged.

`hack config adopt` requires all original containers stopped. It refuses unsupported typed local
settings, dotenv, unverified linked or separate Git layouts, selected profiles,
unsupported source mappings and changed source/resource ownership. It never
silently stops a running instance. Add explicit `--stop` to journal and stop all
verified original IDs before the format switch. `--dry-run --stop` qualifies that
proposed stopped transition without changing containers or files. Both authored documents must carry matching
explicit canonical project names. Implicit shell execution, unpaired-dollar
interpolation and unset/empty ambiguity remain refused; qualified array and
bounded Compose string exec words, explicit empty entrypoints, static empty
values and authored mount order are retained.

The receipt commits `switching` before either legacy input moves. The owner holds
the exact original inodes and bytes in its private generation, installs the
qualified candidate without overwriting an existing path, records its identity,
and only then commits `active`. Every pathname transition and receipt replacement
is checked and synchronized. Upgraded project discovery refuses pending
publication before it can select ancestor Compose inputs or write legacy files.
An active adopted receipt remains a selection boundary even if its candidate is
removed; a missing candidate refuses execution.

The published candidate is pinned by its content, not only its inode.
A save that leaves the bytes identical, such as an editor's
rename-over save, is accepted: the next locked operation (`hack up`, `down`,
`exec`, `--rollback`) re-pins the new device and inode in the receipt, with the
same atomic journal write, after re-reading both under the mutation lock. The
file must still be a regular private file (one link, mode 0600, not a symlink).
Changed bytes refuse every operation except rollback, with the closed
`E_LEGACY_ADOPTION_EDITED` sentence: "This project was converted with hack config
adopt and its file changed. Run hack config adopt --rollback to go back; it keeps
your edited file in Hack's adoption archive and prints its path." Only the active candidate gets this content rule; the
held originals, a staged `native.publish`, a held `native.rollback`, the private
snapshot and env inputs keep their exact pins. See the
[state chart](../diagrams/adoption-candidate-pin.mmd) and the
[model](../../tests/models/tla/adoption-candidate-pin/COVERAGE.md).

Project commands look for an adoption before ordinary discovery. The search goes up
from the start directory to the nearest project root or the filesystem root, as far
as ordinary discovery goes, with no depth limit. Ordinary discovery reads an active
adoption as native input, so an adoption the search missed would reach the native
path. From a directory with no project, however deep, a command gets the ordinary
missing-project error. Unsafe adoption state is still refused with `E_CONFIG_INVALID`.

The distinct execution owner consumes the saved binding. It never sends these
resources through ordinary native startup, which allocates a different Compose
namespace and native volume names. `up --detach`, `restart` and `down` start, restart and
stop only the original container IDs. `down` retains those containers, their
network and volumes as data anchors. `ps` reports workload names and status;
plain `logs` and `exec` use the verified retained container. Recreation, `run`,
attached startup, changed instance/overlay/profile selections, routing and host-hook migration are
unsupported. Original legacy objects never receive native nonce labels.

A retained-container mutation is journaled before its engine child starts.
Nonzero exit, cancellation, missing resources or failed postconditions leave it
pending. `hack down --recover` explicitly stops the complete original selection
and clears pending execution only after verified stopped completion. OS signals,
TTY/stdin forwarding, deadlines and process-group cleanup use the existing
shared runner. The store's AbortSignal is a cooperative admission/recheck control;
it does not independently terminate a caller-owned engine callback.

`hack doctor` selects an active or pending adoption before ordinary discovery, which
would refuse the project as native input. It reports the adopted project, the env key,
tracked generated files and Compose env values at rest. Each other project check
(runtime and lifecycle hygiene, Compose networks and backend features, `DEV_HOST`, env
mode, materialization and overlay warnings, worktree keys and instances, the
`.hack/.gitignore` check, Caddy hosts)
reads inputs that the adoption owns, so doctor reports it as skipped instead of
failing, with status `ok` and the message
`Skipped (adopted Compose project: its inputs belong to 'hack config adopt')`.
Doctor uses `warn` for a skip that points at something to fix, such as no `.hack/`
found. These skips apply to every adopted project by design, so they are not warnings.
A pending adoption is a warning that asks for explicit recovery, and the `--fix` steps
treat it like an active one. Doctor uses the same adoption search as project
commands, so from a directory with no adoption above it, however deep, doctor uses
ordinary project discovery instead of failing. The
`--fix` plan says that it leaves the adoption's inputs, retained containers and state
alone. For the project it only removes tracked generated files from the Git index
(the files stay on disk) and keeps an env override that the adoption pins. It leaves
`.hack/.gitignore` unchanged; a committed `.hack.secret.key` is also added to the
root `.gitignore`. Global repairs still run. The tracked generated files warning for
an adopted project says that `--fix` leaves `.hack/.gitignore` unchanged, so the
files must be kept out of later commits.

## Rollback and interruption recovery

### Original file grants: private version 8

The distinct retained-file preparation owner supports a closed subset:
static image services, the original default bridge, already-bound local named
volumes and explicit file-backed config grants with a verified read-only `0444`
target, plus protected original secret grants with verified `0400` or `0600`
source and guest permissions. The ordinary adoption baseline remains closed; pure import preview
alone never authorizes retained files. Builds, jobs, profiles, routes, custom
networks, readiness/dependency intersections, managed/generated inputs and typed
locals remain refused by this file family before material or engine acquisition.
Unused declarations do not grant access or authorize material reads.

Preparation checks every original bind's exact source path, target and read-only
flag alongside the existing original resource identities. Docker may omit a
bind's `Name` field; its observation projects that absence as the exact empty
name. Named volumes still require their literal verified name. Descriptor-held reads
require canonical owned directories and regular, single-link source files; no
symlink, hardlink, path escape, source replacement or unsafe writable material is
adopted. It never rewrites or chmods the original. Private source facts retain
device/inode, owner, mode, size, timestamps and a content digest. Fixed original-ID
guest `stat`/`sha256sum` queries must agree with the host content and selected
permission policy; effective guest UID/GID and file identity are observed, not inferred as
root. Repeated observations fence drift, but do not atomically freeze the guest,
host filesystem or Docker.

Private manifest and receipt version 8 retain that proof. Material bytes, paths,
identities and digests never enter public plans, reports or diagnostics. Current
material and guest proof are reacquired before retained start/restart or exec,
after effects and immediately before successful journal publication. The file
owner requires one finite mutation deadline. Failure, uncertainty, permission or
content drift leaves pending ownership for explicit stop recovery.

Saved ps/logs, stop/recovery and rollback validate the saved closed proof and exact
original bind/resource identities without acquiring current material. They can
settle stopped originals even after a material source disappears; missing or
changed material still refuses a new start or exec. Rollback restores only the
exact held authored pair and never edits a material file or deletes retained data.

Private file proof version 1 preserves the config-only `0444` contract. Version 2
adds protected original secret binds with exact `0400` or `0600` source and guest
permissions. The strict retained-purpose mapper preserves whether a permission
was omitted or explicitly declared. An omitted secret permission can normalize
only to the verified original effective permission; an explicit permission must
agree with that same source and guest. Explicit `0444` over a protected source
refuses. Config grants remain `0444`, and pure import preview keeps its existing
declarative defaults. The private candidate is normalized only after the original
proof, then compiled. Saved reads derive the same candidate from the immutable
proof and raw authored intent without material reads. Unknown proof versions,
policy-presence swaps, changed source mode and changed guest UID/GID refuse.

This source contract is not complete file/secret or full Compose adoption parity. No original
permission is changed, no guest owner is inferred, and UID/GID overrides remain
refused. Original mount and material ownership, granted and ungranted reads,
read-only write refusal, linked-checkout isolation, retained lifecycle, recovery
and rollback remain required live gates. Mixed build, job, custom-network,
routing, generated, managed and typed-local families stay outside this owner.

### Stop the project before rollback

If the converted project is running and the converted file and overrides
are unchanged, stop it before you undo the conversion. Run both commands from the same checkout.
Reuse the same `--path` and `--branch` options if you used them during adoption.

```sh
HACK_RUNTIME_BACKEND=compose hack down
HACK_RUNTIME_BACKEND=compose hack config adopt --rollback
```

If you edited the converted file or changed or removed a bound override,
`hack down` can refuse. Stop only this project's original containers in
Docker and leave them in place. Then run the rollback command. Hack needs
the original container identities. It preserves your edited project file
and leaves the overrides alone.

After the original containers are stopped, `hack config adopt --rollback`
journals `rolling-back`, holds the installed candidate and restores both exact
legacy originals. Link-before-unlink restoration cannot overwrite another file;
a known two-link intermediate is recoverable. The owner verifies original
resources before committing `rolled-back`. No volume or container is removed.
An edited active candidate does not block rollback. Rollback first journals its
exact identity and hash (device, inode, mode, one link, SHA-256) as
`publication.edited` in the receipt, then one rename moves it, bytes unchanged,
to the generation's private `originals/native.edited`. The command prints that
path (never its contents) only when the archive matches the record; `--json`
adds `edited_candidate_archive`. An interrupted rollback resumes with
`--recover --rollback` only through that record: an unrelated `native.edited`
without a record, or an archive whose bytes or inode changed, refuses.
A symlinked or hard-linked candidate, an occupied archive slot, conflicting
external bytes in other held files, invalid private files or lost bindings refuse
and retain recovery evidence instead of overwriting edits.

A failed or partial prepared stop keeps both legacy originals selected in its
private journal and fences ordinary discovery. `hack config adopt --recover --stop`
rechecks the complete original selection, explicitly retries its stop, and only
then publishes. Changed sources, resources or config hashes refuse recovery.

`hack config adopt --recover` explicitly recovers a proven dead same-boot lock
and completes a pending switch. Add `--rollback` to restore a pending switch or
rollback. Discovery and ordinary operations stay fenced while either transition
is pending. This is cooperative publication, not an atomic freeze of arbitrary
editors or Docker mutations.

A new `hack config adopt` (with or without `--stop`) and its preview refuse a
generated `.hack/.internal/compose.env.override.yml` that holds literal env values,
because adoption pins its bytes and inode. Recovery acts on an existing
preparation, so publication itself refuses instead: when the bound override holds
literal values (a preparation an earlier version made), `--recover --stop`
publication and `--recover` switch completion refuse at the `publication-inputs`
boundary with the closed `literal-env-override` reason, before any original moves.
The switch stays journaled and the fixed message names
`hack config adopt --recover --rollback`; rollback stays allowed.
A repeated `--recover --stop` after that refusal does not reach the publication
boundary again: the switch is already journaled, so the retried preparation stop
refuses it as a pending publication with the generic `E_LEGACY_ADOPTION_BUSY`
code ("busy or requires explicit interrupted-lock recovery") and no publication
diagnostic; the literal-env message appears only on the first refusal. Plain
`hack config adopt --recover` would complete the switch, which refuses the literal
override, so whenever `hack config adopt` refuses as busy over a pending switch
its message adds the step that state accepts: `--recover --rollback` when the
bound override holds literal values, otherwise `--recover` to complete or
`--recover --rollback` to restore. Once the switch's rollback is
journaled (`rolling-back`, an interrupted rollback), plain `--recover` refuses
whatever the override holds, so the message names only `--recover --rollback`
to finish restoring the originals.

#### Rollback releases the generated env override

A saved read binds each generated override in `.hack/.internal` by its exact
bytes and file identity: device, inode, mode, link count, size, owner, mtime
and ctime. Moving the file aside and back keeps its bytes and inode but
changes its ctime, so the binding cannot be restored by hand. The binding
protects two things. Adopted execution and switch completion must run exactly
the inputs that preparation qualified and whose Compose config hash the
retained containers carry, so a moved, edited or replaced file is treated as
tampering and refused. And while an adoption is prepared, active or pending,
`hack doctor --fix` and the env scrubs leave the bound file in place.

Rollback is different. It restores the two held legacy originals, archives the
candidate and verifies the original resources. It never reads, runs, rewrites
or removes the generated env override, which is derived from the managed env
layers and which the next `hack up` writes again. No data depends on it. So
rollback (`--rollback` from `active`, and `--recover --rollback` from
`switching` or `rolling-back`) reads the saved proof with the env override
released: the override may be missing, moved back or replaced, and rollback
neither reads it nor requires it. The saved `config_files` path list keeps the
override's path, so each retained container is still matched against the
exact label Compose recorded. Every other check stays exact: the managed env
revision, the runtime override and the `.hack/.internal` directory identity,
the saved config hashes, the original resource identities and stopped state,
the held originals and the installed candidate. A change to any of those is
still refused before anything moves. Execution and completion keep the full
binding, so they still refuse a moved override.

Before this change, moving the bound override aside left an interrupted
rollback with no supported way out. `--recover --rollback` journaled
`rolling-back` and then refused, plain `--recover` refuses a rollback, and the
busy message named `--recover --rollback` again, so the user looped. Now
`--recover --rollback` finishes in each pending state, and every step names
only a command that the state does not refuse for a known reason:

- `rolling-back`: `--recover --rollback`, whatever the override holds.
- `switching` with a literal override: `--recover --rollback`.
- `switching` with the bound override moved or changed, while the other
  generated inputs still match: `--recover --rollback`, with a message that
  completing refuses.
- `switching` otherwise: `--recover` to complete it, or `--recover --rollback`
  to restore the originals.

A refused plain `--recover` adds the same step when the cause is one of these
known states (`rolling-back`, or a moved or changed override). If rollback
itself refuses, something it still checks has changed, such as a running
original container, edited held originals or candidate, changed resources or
managed env layers, or conflicting bytes at an original path. That refusal
keeps the journal and recovery evidence for inspection.

`hack doctor` reports the pinned literal override and names the first command the
pending state accepts, since `hack down` and plain `--rollback` refuse in every
pending state:

- A pending switch: `hack config adopt --recover --rollback`.
- An interrupted preparation stop (before any switch, so `--recover --rollback`
  refuses too): `hack config adopt --recover --stop`, which refuses to publish
  over the literal override and journals the switch; then
  `hack config adopt --recover --rollback`.
- An interrupted retained-container command of an active adoption:
  `hack down --recover`, then `hack config adopt --rollback`.

`hack doctor --fix` keeps the pinned file and its note names the same step.

Unmodified v4 clients cannot be universally fenced: they ignore future legacy
versions and may select ancestor Compose inputs. Adoption requires the upgraded
selector/launcher boundary. Configuration rollback must restore the held legacy
pair and verify the original data binding before using an older client; installing
an old executable alone is not rollback.

Disposable Compose/PostgreSQL acceptance on macOS verified the original SQL row
after adopted execution and rollback, retained container/network/volume anchors,
an interrupted partial stop, process-killed switch and rollback repair, candidate
edit/removal refusal, exact original-file inode restoration and owned cleanup.
These observed boundaries supplement the synthetic probe/interruption tests.
That static-source acceptance does not qualify version 3 managed inheritance or
the refused mappings, recreation, application migration, or an atomic freeze of
external actors.

The maintained `native-compose-adoption-worktrees` Docker scenario exercises two
real linked checkouts with distinct canonical Compose names, original PostgreSQL
volumes and stored SQL rows. It checks inherited primary local-env refusal before
adoption state, then qualifies the static source pair while that unsupported local
input is withheld. Partial-stop repair, retained-container execution and rollback
must preserve the other checkout's source inodes, bytes, resource IDs and SQL row.
Stopped originals remain bound, and unsupported recreation through `run` refuses.
Cleanup uses only captured, reverified original IDs and volume creation facts.
Failed acceptance retains its disposable sources and isolated home for inspection;
retention alone does not prove engine cleanup succeeded.

Run it with the current compiled CLI and adjacent matching compiler, a Linux
Docker daemon and cached `postgres:17.6-alpine` image:

```sh
HACK_E2E_CLI_BIN=./dist/hack HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 HACK_E2E_KEEP=1 \
  bun tests/e2e/run.ts --only=native-compose-adoption-worktrees
```

This fixture distinguishes static isolation from successful typed inheritance;
its inherited-input refusal does not qualify migration of generated Compose
overrides or managed values. The maintained scenario passed on macOS against a
Linux Docker daemon: both original SQL rows and resource identities survived
partial-stop repair, adopted execution and separate rollback. Exact owned cleanup
and an independent inventory check restored the original engine baseline.
Each later fixture inspection acquires a fresh bounded probe; a probe owner has
one aggregate acquisition deadline and cannot span the entire lifecycle.

Canonical generated-source adoption uses private receipt version 3. It qualifies
the exact ordered base, runtime-metadata and managed-env inputs against the
existing writer projections and the original containers' engine-created
`config_files` and configuration hashes. Hack's internal override from `hack up`
is accepted between the base and the runtime metadata when the containers
record it (see "Hack's internal Compose override from `hack up`"). The managed default/overlay and inherited
primary/current local layers use the existing precedence, tombstones and opt-out
policy. Alternate generated fragments, branch fragments, interpolation inside
managed values and typed local settings remain refused.

Metadata, initial private values and the saved raw-layer revision share one bounded
acquisition. The compiler receives deterministic runtime fallbacks and names-only
managed metadata. The private manifest stores file identity and raw-byte proofs;
it does not copy decrypted managed values. Saved leases, stop repair, publication
and rollback recheck those same layers and original generated files without key
lookup or decryption. They retain the original resource IDs, volumes and generated
files, and preserve both legacy originals for rollback. Raw-byte or selection
drift, unsafe managed-file permissions, generated-file identity changes, and
original-resource drift refuse before a new
effect; drift after an effect retains pending evidence. Rechecks do not freeze
external editors or the engine. Rollback is the one exception: it releases the
generated env override and Hack's internal override, which it never reads or
writes, and rechecks the rest (see "Rollback releases the generated env
override"). Old version 1/2 receipts
remain readable; earlier
upgraded owners refuse version 3 through the existing selector boundary.

The version 3 synthetic publication, saved-readback and raw-drift controls are
separate from the earlier static linked Docker qualification. Successful managed
linked adoption, original SQL fidelity, recovery, rollback and exact cleanup still
require maintained live acceptance. Full Compose adoption parity remains open for the refused maps,
broader typed local inheritance, recreation and application migration.

The separate `native-compose-adoption-managed-worktrees` Docker scenario prepares
both linked instances through the existing managed env and canonical override
writers under an isolated home. It checks default/overlay and primary/current
local precedence, service scopes, an encrypted synthetic value, empty values and
tombstones through silent assertions in the original containers. Partial-stop
repair must refuse changed inherited bytes before another stop; after exact
repair, execution and separate rollbacks must preserve both original SQL rows,
resource identities, shared primary inputs and generated files. It shares the
static fixture's exact ownership and daemon checks for cleanup.

Use the same prerequisites and flags as above with
`--only=native-compose-adoption-managed-worktrees`. Registration and synthetic
fixture controls do not establish a live pass.

### Hack's internal Compose override from `hack up`

On the Compose backend `hack up` may pass one more Compose file that lives
outside the project: Hack's internal override,
`compose-overrides/<project>-<digest>/@base.yml` in Hack's home (`HACK_HOME`,
by default `~/.hack`). It holds the DNS server, host aliases and local CA
settings Hack adds for services on the `hack-dev` network, and `hack up`
removes it when a project needs none of them. Compose records it in each
container's `config_files` label after the project's Compose file and before
the generated overrides in `.hack/.internal`. Adoption used to accept only the
project's Compose file and those two overrides, so it refused every project
whose containers recorded the internal override with
`unsafe_changed_or_unavailable_binding`.

Adoption now accepts that one file at that one place:

- **Binding.** The path is computed from Hack's home and the project's `.hack`
  directory, the same way `hack up` computes it. The accepted order is the
  project's Compose file, the internal override, the runtime override, then
  the env override. Each of the last three may be absent. Another file, another
  project's stored override, a different order or a file the containers record
  but verification did not expect still refuses.
- **Local CA mounts.** Once the local CA has been exported to
  Hack's home (`hack global install` on macOS, `hack global trust` or
  `hack global ca`), the internal override also mounts it read-only into every
  service at `/etc/hack/ca/caddy-local-authority.crt`, and the trust bundle at
  `/etc/hack/ca/trust-bundle.pem` once `hack global trust` has written one.
  Adoption compared each container's mounts with the project's Compose file
  alone, so on a machine with the CA exported it refused every project
  `hack up` had started, again with `unsafe_changed_or_unavailable_binding`.
  Adoption now accepts those two mounts, and only when the verified file list
  holds the internal override. Each must be a read-only bind of this home's
  `caddy/pki/caddy-local-authority.crt` or
  `caddy/pki/caddy-host-trust-bundle.pem` at its one target, the bundle only
  together with the CA, and every service must carry the same set. Another
  source path, a writable mount or a volume at either target, the bundle
  without the CA, a set that differs between services, any other extra mount,
  and either mount on a project without the internal override still refuse.
  `hack up` and adoption take the paths from one definition
  (`resolveHackInternalTrustMounts`).
- **Proof.** Preparation binds the override's bytes and file identity in the
  generated-source proof, with the same checks as the overrides in
  `.hack/.internal`: a regular file owned by the user, in a folder that is not
  writable by group or others. The proof also records that no override
  existed, so one that appears, disappears, is rewritten or is replaced between
  preparation and publication refuses. Its text is never copied into the
  private store.
- **After adoption.** Adopted commands check each retained container's Compose
  config hash against the hash saved at preparation instead of running Compose
  over the live files again, and require the override to match its proof. A
  later rewrite, replacement or removal therefore shows as a change: the
  command refuses and names `compose-overrides/<project>/@base.yml` in Hack's
  home, without the path or any value from the file.
- **Rollback.** Rollback never reads, runs or rewrites the internal override,
  so it releases it together with the generated env override (see "Rollback
  releases the generated env override"). `hack config adopt --rollback`, and
  `--recover --rollback` for a pending switch, restore the originals whatever
  the override holds. This includes the routing stop proofs of a routed
  project's rollback. The containers must be stopped first; with a changed
  override `hack down` refuses like every other adopted command, so stop them
  with Docker directly.
- **Time.** A routed publication or rollback runs all of its checks under one
  clock, from its first read to its last routing proof. `hack config adopt`
  names no deadline of its own, and that clock used to be the 15-second
  default of a single check phase. A routed rollback repeats its ownership
  checks around every routing proof (about 1,500 engine reads for the
  two-service test fixture then, about 740 after the first read reduction and
  about 675 after the second; see "Engine reads in a routed adoption"), so on a real
  engine it ran out of time with
  nothing changed: `hack config adopt --rollback` failed with the caller
  deadline message or, when the clock ran out inside the routing proof, with
  the general "state is invalid, unsafe or changed" message. The clock is now
  the 60-second cap whenever the caller names no bound. A bound the caller
  names still applies. A run that reaches the clock still refuses, changes
  nothing further and leaves the switch pending for
  `hack config adopt --recover --rollback`; the cap is fixed, so an engine too
  slow to finish within it still fails here.

The proof version did not change (`projection_version` 1): the entry is
optional. A generation saved before this change has no entry, its containers
do not record the override, and it keeps loading, running and rolling back as
before. An earlier Hack version refuses a proof that carries the entry,
rollback included, so roll back with the version that adopted the project or a
later one. The adoption receipt is unchanged.

Accepting the local CA mounts changed no saved shape either. The internal
override declares them and its bytes are already in the proof; Compose's
config hash over the ordered files, checked at preparation, ties each
container to that declaration; and the binding saves the same fields as
before. A generation adopted before the CA was exported has containers
without the mounts and loads as before.

Limits that remain:

- **Local CA files.** Adoption checks where the two mounts come from and where
  they go, not what the CA or the bundle holds. `hack global trust` rewrites
  the bundle, so binding its bytes would refuse an adopted project after an
  ordinary trust refresh.
- **Families.** Only the owners that already read the generated-source proof
  accept the override: canonical generated-source adoption (versions 3 and 4,
  and version 5 when it carries a proof) and retained routing (version 14).
  The other owners still refuse generated sources.
- **Home.** The override and the two CA files are looked up in the current
  Hack home. A project started under another `HACK_HOME` is refused.

Regression coverage: `native-compose-adoption-binding.test.ts` (file list and
order; the local CA mounts and one case per refused variant),
`internal-tls-environment.test.ts` (the override renders exactly the accepted
mounts), `native-compose-adoption-projection.test.ts` (proof, unsafe files,
changes before publication, saved and released reads, earlier proofs),
`native-compose-adoption-generation-internal-override.test.ts` (version 3
publication, the named refusal, rollback, saved hashes),
`native-compose-adoption-routing-generation.test.ts` (version 14 publication,
the named refusal and rollback; publication and rollback opened without a
bound under a slow clock, and the refusal past the cap with its recovery) and
the `config-adopt-routed` Docker scenario, which exports the CA and places a
trust bundle before `hack up` and logs each command's wall time.

## Retained routing contract under implementation

The separate private version 14 mapper admits literal legacy `dev_host`, its
already configured OAuth alias and `open.prefer`, together with closed static
Caddy HTTP upstream labels. It carries `dev_host` and `oauth` as the same
top-level native keys (not folded into `routes.origin` or `routes.aliases`), so
the compiler derives the same project origin and OAuth alias v4 served, never a
new host from the project name or a global domain; the owner still checks every
resolved origin against the literal legacy hosts. Routed services must configure
exactly the existing `hack-dev` attachment and the project default bridge; other
services retain only the default bridge and existing local named storage.

Ordinary import preview remains outside this private family. The retained routing
owner binds the original resources and ingress incarnations, reserves the exact
hostnames, and verifies current proxy dispatch before clearing a startup receipt.
Saved reads preserve literal origins and typed local precedence without acquiring
managed values. Every original-ID lifecycle child has a durable prospective
record; only its one-use known-return and process-group-absence proof settles that
record. Explicit recovery can contain an uncertain child but cannot clear its
uncertainty merely because containers are stopped.

Within one read-only dispatch proof, a private owner-issued context reuses its
entry resource observation while checking source, receipt, claims and lease
authority throughout. Routing, ingress and foreign-site observations remain
fresh. A complete resource/runtime observation brackets the proof, including
final volume and inventory rereads. The context is revoked before return and
cannot cross a lifecycle effect, publication or another observation phase.
This reduces nested inspection calls; it is not a measured runtime or CPU claim.
Before moving originals, publication uses its just-completed resource observation
as that proof's entry. Candidate admission and stopped-state reads do not extend
the observation into an effect: source, receipt, claims and stopped state are
rechecked inside the scoped context, and a complete fresh binding remains the
exit gate before originals can move. The same absolute publication deadline
applies; an already expired entry still refuses.

At the final active-receipt boundary, publication captures the actual final
resource read and reuses only its entry observation across the exclusive temporary
receipt write. The authoritative switching receipt is still unchanged. Scoped
source, manifest, claim, receipt, stopped-state and deadline checks continue;
the full closing resource binding and final receipt snapshot run before rename.
This reuse cannot cross an authoritative save, native installation, original
move, lifecycle effect or another callback. Clock controls cover this installed
native boundary separately from the earlier pre-move routing proof; they do not
identify a historical runtime refusal by themselves.

Publication refusals may include
`legacy_adoption_publication_refusal: {stage, reason}` in the JSON error detail.
The active-receipt save distinguishes its original context, receipt, staging,
routing, commit and readback boundaries. Its explicit deadline guard may issue
`proof-deadline`; other state refusals retain their owner code classification.
An inner issued diagnostic survives the outer publication catch. These fixed
labels contain no paths, identities, source text or error messages.
The owner records the fixed boundary that rejected and a closed error category;
it retains no source values, resource identities, compiler output or error text.
The public error code, guard order, deadlines and recovery requirements remain
unchanged. Copied details do not confer diagnostic or recovery authority. A
category describes that future invocation, not the cause of an older refusal
that did not record it.

Rollback requires restored source bytes, stopped original resources and absent
proxy dispatch before handing hostname claims back to the restored legacy source.
It retains a durable handoff state across interrupted claim removal. Builds, jobs,
readiness, source binds, files, branch overrides and custom bridges remain outside
this initial routing family. The owner and private-store model do not prove live
TLS, SQL fidelity, OAuth login or application acceptance. The maintained isolated
ingress lifecycle fixture remains required; global DNS and trust are unchanged.

The explicitly selected `native-compose-adoption-routing-worktrees` scenario
adds an HTTP service to the original two-worktree PostgreSQL fixture. It requires
both literal HTTPS origins and the existing OAuth alias to serve each checkout's
marker, with no published proxy ports. Saved `open` must select alpha's
checkout-local alias over the authored and primary-local dev preference. It also
checks original SQL/IDs/births, a known partial-stop journal and explicit
recovery, two retained up/down cycles, exact source rollback and claim handoff.
Unknown child or cleanup disposition retains the fixture. The temporary Caddy
owner is shared with `native-config-routing`; stopped user proxies and the
existing `hack-dev` network stay intact. This scenario does not perform OAuth
login, change host DNS/trust, or qualify combined unsupported families.

With current compiled artifacts, cached fixture images and an exclusively
coordinated Docker lane, select it using the same prerequisites above and
`--only=native-compose-adoption-routing-worktrees`. Its source and pure controls
are separate from a completed live TLS/SQL run.

### Engine reads in a routed adoption

A routed command repeats its ownership reads around every routing proof, and
each read is one Docker CLI call. Four changes lower the number of reads. None
removes the proof next to an effect. The saved proof, the receipt and their
versions are unchanged.

1. **Rollback's stop proof before the handoff.** Rollback used to run the stop
   proof by itself and then again inside the save that records the
   `releasing` handoff. Only the staged receipt write lay between the two.
   The save now carries the only one. When that proof refuses, the staged
   write is removed, the receipt keeps its earlier content and no claim is
   released. A retried handoff, whose receipt already says `releasing`, has
   no such save and keeps its direct proof.
2. **Rollback's later stop proofs.** The proof before the claim release and
   the proof before the final receipt each enter with the closing observation
   of the proof before them, as publication's proofs already entered with an
   observation their caller held. Between two such proofs Hack commits its
   own receipt and removes its own claim records. Neither changes a fact the
   handed-over observation holds: the original resources and the runtime
   configuration. Source, manifest, receipt, claims, stopped state and
   routing are still read fresh inside each proof, and each proof still ends
   with a complete fresh read that is compared with the saved binding.
3. **Anchored ingress reads.** An ingress observation that is given an
   earlier observation reads once and compares every field with it. Without
   one it still reads twice and requires both reads to agree.
4. **Folded creation times.** The proxy's and the ingress network's creation
   times come from the inspect that returns their identity, not from a second
   inspect by ID. A routing observation opens with two folded reads that must
   agree and closes with one that is compared with them field by field,
   creation times included.

`hack up` and `hack down` keep both of their proofs, around the claim
transition and before the receipt; only changes 3 and 4 reach them. The
service state read stays a separate call from the binding read, so the stop
read nearest each effect is unchanged.

Docker reads per step of the two-service, one-route test fixture:

| Step | Before | After |
| --- | ---: | ---: |
| Preparation | 627 | 459 |
| Stop after preparation | 970 | 698 |
| Publication | 718 | 518 |
| Saved read | 91 | 67 |
| Start | 970 | 698 |
| Stop | 970 | 698 |
| Rollback | 1,524 | 742 |

`native-compose-adoption-routing-reads.test.ts` pins the "After" column as
upper bounds: a new read fails there until its bound is raised in the same
change.

Docker reads and wall time per command of the `config-adopt-routed` Docker
scenario on one private Linux engine:

| Command | Reads before | Reads after | Time before | Time after |
| --- | ---: | ---: | ---: | ---: |
| `hack config adopt --dry-run --stop` | 303 | 223 | 10 s | 8 s |
| `hack config adopt --stop` | 1,942 | 1,406 | 85 s | 70 s |
| `hack up --detach` | 895 | 647 | 39 s | 32 s |
| `hack down` | 887 | 639 | 49 s | 40 s |
| `hack config adopt --rollback` | 1,279 | 623 | 49 s | 27 s |

With every read delayed by about 14 ms, the rollback finished in 37 seconds
of its 60-second proof clock; before the change it ran past the clock and
refused after 64 seconds. The publication part of `hack config adopt --stop`
took at most 28 seconds of the same clock with that delay. These are single
runs on one host. They show the direction, not a bound for another engine.

The order of these proofs has a TLA+ model and state charts;
see the next section. The same test file checks these interleavings on a
synthetic engine:

- A container started after rollback's last read before the `releasing`
  save, and one started while the receipt write is staged. Both are refused
  with the receipt unchanged, no staged file left and no claim released, and
  the same rollback completes once the container is stopped again.
- A resource replaced right after the `releasing` commit, and one replaced
  right after the first claim record is removed. The closing read of the
  entered proof refuses both: the first before any claim is released, the
  second before the final receipt.
- Hack's own receipt commit and claim release between rollback's proofs, and
  its hold, install and staged receipt between publication's. Both are
  accepted, and the number of complete reads on each side is checked.
- A proxy or ingress change seen only by the second or only by the closing
  folded read. Each is refused at that read.

A generation adopted before this change holds the same proof text for the
same Docker facts, so it still loads, runs and rolls back. A test pins that
text, and the Docker scenario passes when the earlier build adopts the
project and this one runs and rolls it back. Not covered: a process killed
between the commit and the claim release beyond the existing handoff
recovery tests, a second Hack process, and an engine slower than the
measured delay.

### Engine reads in a routed adoption, second pass

The first read reduction left most of a routed command's time in complete ownership reads
that follow each other with nothing but Hack's own private steps between
them. One rule removes the engine half of those reads:

> A step that only reads, or that writes only Hack's own receipt or route
> claim records, does not repeat the engine reads of the complete read before
> it under the same lock. It keeps every file, receipt and claim check. The
> complete read nearest each effect stays.

The saved proof, the receipt and their versions are unchanged. Only routed
generations (version 14) are affected; every other family reads as before.

1. **The load before the lock.** `hack up`, `hack down`, `ps`, `logs`, `exec`
   and `open` load the active generation before they take the instance lock.
   That load now checks the saved files, the receipt and the route claims and
   takes no engine read. The first read under the lock is complete, and it
   runs before the route claim is acquired, before the pending operation is
   saved and before a leased command runs. An engine change made before the
   command is therefore refused under the lock, with the same message as
   before.
2. **The read before the routing runner.** After the pending operation is
   saved, the read that follows keeps its file, receipt and claim checks.
   The runner's complete read directly before the engine call is unchanged.
3. **The routing proofs of `hack up` and `hack down`.** The proof around the
   claim transition enters with the complete read taken after the engine
   effect. The proof before the receipt commit enters with the closing read
   of the first, across the claim's completion and the staged receipt.
4. **Publication.** Its first stop proof enters with the complete read
   `publish` took before it committed `switching`.
5. **Rollback.** The stop proof carried by the `releasing` save enters with
   the complete read taken after the originals were restored.
6. **Preparation.** Its rechecks keep their source, layout and projection
   checks only: the two after the baseline read, the one after the manifest
   is written and, since the second pass, the one after the new claim is read back.
   Three complete reads remain: the baseline, the read before the generation
   folder and the route claim, and the store's read of the new generation
   before the receipt is saved. A dry run takes two complete reads, not four.

One read was a candidate and stays complete:

- **Rollback's read before the file restore.** Only the private
  `rolling-back` commit lies between rollback's first read and it, but it is
  the read nearest the restore of the original files.

**The new route claim of a refused preparation.** Preparation
acquires the new route claim before it writes the generation folder, and no
receipt names that claim until the store saves the receipt as `prepared`.
Only the claim attempt that acquired a claim can roll it back.

- Preparation keeps that attempt open and hands it to the store.
- A refusal of the store's read of the new generation, or of the receipt
  save before its commit, rolls the claim back. The same preparation
  succeeds once the cause is gone.
- A refusal after the commit has replaced the receipt keeps the claim: the
  receipt names it.
- Before this change the store's refusal kept the claim with no receipt
  naming it, and every later `hack config adopt` in the project was refused
  with a route claim conflict. Preparation's last recheck stayed a complete
  read only to keep that window narrow. It now reads the sources only: the
  store's complete read follows it, and a refusal there has the result a
  refusal at the recheck had.

Not covered: a Hack process killed between the claim and the receipt save
still leaves the claim held with no receipt naming it.

Docker reads per step of the two-service, one-route test fixture:

| Step | Before | After |
| --- | ---: | ---: |
| Preparation | 459 | 199 |
| Stop after preparation | 698 | 497 |
| Publication | 518 | 451 |
| Saved read | 67 | 0 |
| Start | 698 | 497 |
| Stop | 698 | 497 |
| Rollback | 742 | 675 |

`native-compose-adoption-routing-reads.test.ts` pins the "After" column as
upper bounds; the saved read is pinned at exactly none. Preparation took 264
until the second pass reduced its last recheck.

Docker calls and wall time per command of the `config-adopt-routed` Docker
scenario on one private Linux engine, single runs. Since this change the
scenario's containers stop on `TERM`, so the engine's own stop takes under a
second in both columns. Before, the engine waited out its ten-second grace
period inside `hack down` and `hack config adopt --stop`.

| Command | Calls before | Calls after | Time before | Time after |
| --- | ---: | ---: | ---: | ---: |
| `hack config adopt --dry-run --stop` | 223 | 113 | 8 s | 5 s |
| `hack config adopt --stop` | 1,406 | 1,017 | 62 s | 51 s |
| `hack up --detach` | 647 | 423 | 33 s | 27 s |
| `hack down` | 639 | 415 | 32 s | 26 s |
| `hack config adopt --rollback` | 623 | 567 | 29 s | 28 s |

Where the time after the change goes:

| Command | Docker reads | Engine start or stop | Between Docker calls |
| --- | ---: | ---: | ---: |
| `hack config adopt --stop` | 32.2 s | 0.3 s | 18.5 s |
| `hack up --detach` | 13.6 s | 0.6 s | 12.4 s |
| `hack down` | 13.6 s | 0.3 s | 11.6 s |
| `hack config adopt --rollback` | 17.8 s | none | 10.5 s |

The time between Docker calls is Hack's own, and this change does not lower
it. Most of it is the local half of each read: 0.3 to 0.9 seconds, 22 times
in one `hack up`. A system call trace of that command shows about 59,000
file opens by Hack itself. About 51,000 of them are in the route claim store
and the folders above it, which are opened again from the filesystem root on
each access.

With every Docker call delayed by about 14 ms, the rollback finished in 35
seconds of its 60-second proof clock (38 seconds before this change), and
the publication part of `hack config adopt --stop` took at most 28 seconds
(30 before). `hack up` and `hack down` took 32 and 31 seconds of their
90-second deadline (44 each before).

The same scenario with eight more services, and with two of those routed.
This is a measurement only: the scenario in the repository keeps two
services.

| Project | Build | `adopt --stop` | `up` | `down` | `--rollback` |
| --- | --- | ---: | ---: | ---: | ---: |
| 2 services, 1 route | before | 1,406 calls, 62 s | 647, 33 s | 639, 32 s | 623, 29 s |
| | after | 1,017, 51 s | 423, 27 s | 415, 26 s | 567, 28 s |
| 10 services, 1 route | before | 1,406, 67 s | 647, 36 s | 639, 33 s | 623, 30 s |
| | after | 1,017, 55 s | 423, 29 s | 415, 28 s | 567, 28 s |
| 10 services, 3 routes | before | 1,406, 74 s | 663, 43 s | 639, 37 s | 623, 34 s |
| | after | 1,017, 53 s | 439, 32 s | 415, 29 s | 567, 30 s |

The number of Docker calls does not grow with the number of services: each
read lists or inspects all of the project's containers in one call. A route
adds 8 calls to `hack up`, where the proxy is asked for each served route,
and none to the other commands. Time after the change grows by up to 4
seconds per command for eight more services and by up to 3 seconds for two
more routes; single runs here differ by one to two seconds. Under the
60-second proof clock, the project with ten services and three routes took
22 seconds for publication and 30 for rollback, against 22 and 28 for the
two-service project.

[adoption-routing-reads](../../tests/models/tla/adoption-routing-reads/COVERAGE.md)
is a TLA+ model of this order: one Hack process, one foreign actor that may
change an engine fact, a local file or the run state between any two steps,
and the proxy following with a delay. It passes for the order above and for
the order before this change. For each read that was reduced or reused, a
control also reduces the complete read that remains and fails: the effect
then runs on the change. State charts:
[up and down](state-charts/adoption-routing-reads.svg),
[adopt](state-charts/adoption-routing-reads-adopt.svg),
[rollback](state-charts/adoption-routing-reads-rollback.svg).

`native-compose-adoption-routing-windows.test.ts` has one case per window on
a synthetic engine. Each makes one change inside the window and holds that
the read which remains refuses it before the effect it guards. The change is
to the volume, which only a complete read looks at, so each case also holds
that the remaining read is still complete:

- before the load: refused by the first read under the lock, with no claim,
  receipt or engine call, and the leased command not run;
- beside the pending save: refused by the runner's read, with no container
  started;
- after the read that follows the engine effect: refused before the route
  claim is completed;
- beside the claim's completion: refused before the receipt commit, with the
  staged receipt removed;
- beside publication's `switching` commit: refused before any original file
  moves;
- after preparation's baseline read: refused before the generation folder or
  a route claim exists;
- after the generation folder exists: refused with the route claim rolled
  back, and the same preparation succeeds afterwards.

The rollback cases are in `native-compose-adoption-routing-reads.test.ts`: a
volume change after the read of the restored files, and a change beside the
`rolling-back` commit, which is refused before any original is restored.

A generation adopted before this change still loads, runs and rolls back:
its proof text is unchanged, and the Docker scenario passes when the earlier
build adopts the project and this one runs and rolls it back. Not covered: a
second Hack process, a process killed between steps (beyond the existing
recovery tests), and a real engine slower than the measured delay.

### The route claim store's read cost

Each read of an adopted routed generation opens the route claim store once
and checks its claims there. Before this change, opening the store ran mkdir
and two syncs on each of its eight directories, and each file it read had a
check of every folder from the filesystem root down before and after it. The
store now opens an existing tree without a write, and a file read checks the
file's own directory. See
[Directory checks and the read path](native-compose-route-claims.md#directory-checks-and-the-read-path).
No engine read, proof, receipt or version changed.

The `config-adopt-routed` Docker scenario on one private Linux engine, two
runs each. The number of Docker calls is the same before and after.

| Command | Calls | Time before | Time after | Between Docker calls before | After |
| --- | ---: | ---: | ---: | ---: | ---: |
| `hack config adopt --stop` | 1,017 | 50 s, 50 s | 42 s, 43 s | 18.9 s, 19.1 s | 11.3 s, 11.4 s |
| `hack up --detach` | 423 | 25 s, 26 s | 19 s, 19 s | 11.0 s, 11.4 s | 4.9 s, 4.9 s |
| `hack down` | 415 | 25 s, 24 s | 18 s, 18 s | 11.5 s, 10.9 s | 4.9 s, 4.9 s |
| `hack config adopt --rollback` | 567 | 27 s, 26 s | 23 s, 22 s | 9.6 s, 9.2 s | 6.1 s, 5.8 s |

Time inside Docker reads is unchanged (30, 13, 12 and 17 seconds), and the
engine's own start or stop stays under a second.

The time between Docker calls in `hack up` has two parts:

| Part | Before | After |
| --- | ---: | ---: |
| 26 pauses, one where each read opens the claim store | 9.6 s to 10.0 s, 0.36 s to 0.39 s each (median) | 3.5 s, 0.14 s each |
| About 3.5 ms after each of the other 396 calls | 1.4 s | 1.4 s |

The second part includes the start of the measuring wrapper around each
Docker call and does not come from the store.

A system call trace of the adopted `hack up` after the change shows 26 opens
of the claim store and 35 syncs in it, all on its write path. Before, each
open alone made 16. Inside the 26 pauses the claim store is still the largest
single part, about four tenths of the traced time: it is opened once per
read, and each open checks every held directory again. The checks of the
project folder, the folders above it, its `.git` marker and the adoption
generation folder are a little under half. Neither is changed here.

### Local checks in a read

Between its Docker calls, a read of an adopted routed generation checks the
project's folders, the saved generation, the receipt and the route claims.
Two of those checks ran twice in a row. Each now runs once:

- The read scanned the route claim journals twice: once to reopen the saved
  attempt, and again to check that its claims are still held. The held check
  reads every journal the reopen reads, so it now returns the attempt, and
  the read compares the attempt's generation and hostnames from that one
  scan. The read's receipt check comes directly before the scan. A read made
  while a rollback releases the claims no longer holds them: it reopens the
  attempt, as before.
- Each check of the project's folders named a `.git` directory twice: in the
  batch of all held folders, and again in the checkout's own check directly
  after it. The batch alone names it now. A linked worktree is unchanged: its
  checkout check reads the Git pointer files and rechecks its folders after
  them.

No engine read, proof, receipt or version changed, and every check that came
directly before an effect still does. The route claim store keeps its own
checks: only the number of scans a read asks for changed.

One `hack up` on the synthetic engine of the unit tests made 32,895 file
system calls between its 497 Docker reads before this change and makes 25,393
after it.

The `config-adopt-routed` Docker scenario on one private Linux engine, two
runs each. The number of Docker calls and the time inside them are the same
before and after; the time inside them differs by one to two seconds between
runs, so the whole-command time does not show the change.

| Command | Calls | Time before | Time after | Between Docker calls before | After |
| --- | ---: | ---: | ---: | ---: | ---: |
| `hack config adopt --stop` | 962 | 45 s, 42 s | 41 s, 42 s | 11.9 s, 10.8 s | 10.1 s, 10.1 s |
| `hack up --detach` | 423 | 20 s, 19 s | 21 s, 19 s | 5.2 s, 5.0 s | 4.8 s, 4.5 s |
| `hack down` | 415 | 19 s, 18 s | 19 s, 18 s | 5.2 s, 5.2 s | 4.5 s, 4.4 s |
| `hack config adopt --rollback` | 567 | 25 s, 24 s | 24 s, 24 s | 6.6 s, 6.2 s | 5.9 s, 5.8 s |

In `hack up` the pauses where a read does its local checks fall from 3.6 and
3.7 seconds to 2.8 and 3.0. The measuring wrapper around each Docker call
adds about 2 ms per call to these figures, 0.85 seconds for `hack up`.

The aim of under 3 seconds between Docker calls for `hack up` is not met.
What remains in a read:

- The saved projection is read before and after the Docker inspection, and
  each of those reads checks the project's folders around every managed env
  file it opens: about a third of the file system calls. Up to half of these
  checks follow another one with only parsing between. The env reader they
  pass through is shared with the native path and does not tell its caller
  so; joining them needs a change to that reader.
- The route claim store is opened once per read and checks every held
  directory at each scan boundary: about four tenths. Two of its six full
  checks per read directly follow another one; the store's own test pins
  that count, and this change leaves the store's checks alone.
- The store that owns the adoption rechecks its folders before each receipt
  and generation read.

`native-compose-adoption-routing-local-checks.test.ts` holds the change on
the synthetic engine:

- every read of `hack up` opens the claim store once and makes one call on
  it, the held check; every read of a rollback makes one call;
- a claim file moved away where a read's first scan used to run is refused
  by the scan that remains, with no claim acquired, no engine call and the
  receipt unchanged, and the same command runs once the file is back;
- a different folder under the `.git` name for the length of one check is
  refused by the one look at it, before any engine call, and the same command
  runs afterwards; over that run `.git` is named as often as the adoption's
  generations folder, which only that check names.

Not modelled in TLA+: the
[adoption-routing-reads](../../tests/models/tla/adoption-routing-reads/COVERAGE.md)
model takes the local part of a read (files, receipt, claims) as one step.
The order inside that step is below it, and no lifecycle transition changed.

## Retained directory binds

Version 12 is a distinct retained source-directory owner. It accepts literal
checkout-relative bind sources in the canonical `.hack/docker-compose.yml`,
including existing checkout-root and gitignored directories. Long syntax must
explicitly set `bind.create_host_path: false`. Short syntax is conditional on an
existing directory and exact original mount; it does not establish general
missing-path conversion parity. Access stays exactly read-only or read-write as
authored and observed. No path is created, repaired, chmodded or added to Git.

The private proof binds held canonical checkout, ancestor and source directory
identities to the original container's exact engine Source, Target and RW fields.
Symlinked, missing, replaced or unsafe directories refuse. Explicit `.git`,
`.hack/.internal` and `.hack/.branch` sources remain unsupported. Binding the
whole checkout does not require excluding those descendants or reading their
contents. Directory content, timestamps and tracked status are not integrity
claims: legitimate writes within a retained RW directory may continue.

This first family supports static image services, the default bridge and optional
original named storage. Generated/managed/local projection, build, jobs,
dependency readiness, file grants and custom networks refuse, including inactive
declarations. Version 12 keeps the previous receipt meanings intact and older
owners fail closed. Saved checks remain key-free and private; reports contain
only field provenance and counts.

Publication, explicit preparation stop, original-ID start/stop, pending repair and
rollback reuse the existing transaction. Every effect checks the held source and
original resources under one finite operation deadline. No container recreation,
new bind allocation or empty replacement storage is accepted. Directory
replacement after a partial effect retains the pending receipt; returning the
same original directory may permit explicit repair. Rechecks cannot atomically
freeze external editors, directory writers or Docker.

Source/model controls are separate from actual two-worktree RO/RW access, SQL,
directory identity and resource-birth qualification. Full Compose adoption parity still requires
the mixed corpus and the unsupported feature intersections.

The explicit `native-compose-adoption-source-bind-worktrees` Docker selector
uses two linked legacy instances with distinct existing SQL rows and directory
contents. It checks short and no-create long syntax, RO write refusal, persisted
RW writes, a gitignored directory and the checkout-root mount. Every adoption
CLI, including previews, uses a closed read/start/stop transport. A controlled
partial start replaces one source directory; recovery must retain the exact
pending receipt and leave both instances unchanged until that same original
directory is restored. Independent rollbacks and exact owned cleanup retain the
original resource and volume-birth checks. Registration and synthetic controls
alone do not qualify live mounts or Docker behavior.

## Saved-generation test layout

The saved-generation regression suite is split by behavior so each file stays
inside CI's 12-minute file budget, including on runners that are 2–2.5 times
slower. No case deadline is shortened to make the split fit.

| Test file (`tests/`) | Coverage |
| --- | --- |
| `native-compose-adoption-generation-jobs.test.ts` | Public static7 dispatch, completed jobs, freshness and refusal |
| `native-compose-adoption-generation-retained.test.ts` | Ordered retained effects, aggregate deadlines, cancellation and plain-owner reprepare |
| `native-compose-adoption-generation-managed.test.ts` | Canonical generated inputs, moved overrides and rollback of earlier literal overrides |
| `native-compose-adoption-generation-internal-override.test.ts` | A project started by `hack up`: the bound internal override, its named change refusal, rollback and saved config hashes |
| `native-compose-adoption-generation-recovery.test.ts` | CLI literal-input refusals, recovery and named rollback guidance |
| `native-compose-adoption-generation-linked.test.ts` | Typed locals, linked managed inputs, branch selection and receipt compatibility |
| `native-compose-adoption-generation-topology.test.ts` | Bridge/health ownership, crossed receipts and recovery |
| `native-compose-adoption-generation.test.ts` | Generation storage, leases, input/resource drift, publication boundaries and stop recovery |

Each file calls `createAdoptionGenerationFixture` from
`tests/helpers/native-compose-adoption-generation-fixture.ts`. Its closure owns
that file's mutable state and hooks; each case still creates and removes its own
temporary checkout. The public-job settlement guard still refuses reuse after an
unconfirmed owner. Keep these files separate when adding coverage, and update
`scripts/test-shard-durations.json` with measured durations so the sharder can
balance their work. Verify both isolated file processes (as CI runs them) and a
single Bun process containing the family (as the local suite runs them).
