# Runtime state models

## Collecting Direct VM images

[DirectGC](direct-gc/COVERAGE.md) checks that a launch keeps its disk
even if the command that started cleanup exits. TLC explores 21 states.
The negative control drops the collector's inherited lock.

## Starting a Direct VM from a Dockerfile

[DirectBuild](direct-build/COVERAGE.md) checks engine selection, worker
exit, image verification, interrupted publication and live restart.
TLC explores 584 states. Fifteen controls break individual checks and
four more reach fallback, restart and both paths through a repair.

## Refreshing a Direct VM image before an offline start

[DirectPull](direct-pull/COVERAGE.md) checks when a host pull publishes a tag
and which archive an offline reader may use. TLC explores 542 states.
Nine controls break individual checks. Five more reach a first hit,
an interruption, a retry, a lost reply and a read across a tag change.

## A failed start while another service initializes a volume

[DirectRollback](direct-rollback/COVERAGE.md) checks which probes can
finish, when a stop can be sent and how the original failure survives
cleanup. TLC explores 1,282 states. Twelve controls break individual
checks. Three more reach a late success, expiry and a lost stop reply.

## Stopping a Direct VM and releasing helper claims

[DirectStop](direct-stop/COVERAGE.md) checks when an empty stop reply
confirms shutdown and when a retry may release the remaining host helpers.
TLC explores 1,153 states. Fourteen controls exercise unsafe changes.
Two more reach successful retries, including an interrupted start that has
already released one of two helpers.

## Early responses on forwarded ports

[ProxyUpload](proxy-upload/COVERAGE.md) checks both orders in which an upload
and its reply can end. Its 19 states cover preserving a pending reply, draining
rejected input and releasing the slot at a fixed deadline. Four negative
controls remove those protections. Two more reach client EOF and idle expiry.

## Reopening retained native storage

[`StorageReopen.tla`](native-storage-reopen/StorageReopen.tla) checks two new
boots after an initial enrollment. The run uses the live boot while the
original enrollment stays unchanged. TLC explores 100 states. Thirteen
controls remove individual checks or alter a binding. A fourteenth control
reaches the second successful reopen. See the [source mapping and
limits](native-storage-reopen/COVERAGE.md).

## Persistent enrollment

`native-persistent-enrollment/Enrollment.tla` follows the Rust
`provider::graph::native::persistent_data::enrollment` owner. Its finite domain is
one storage slot, absent/original/replacement volume identities and two independent
compute references. Pending publication, exclusive creation, captured original
birth, enrolled rename, final directory synchronization and failure are distinct
steps. Failure retains the intent or an uncertain enrolled pathname and loses the
original invocation's promotion ability; read-only reopen cannot create or promote.
An uncertain enrolled pathname may compare as data, but does not establish the
original operation's successful return or runtime effect authority.

| Model operation | Source boundary and qualification |
| --- | --- |
| `ReserveIntent` | Exclusive private slot/lock, `owner.json` pending write and file/parent sync precede `create_new`. Real filesystem sync-failure controls require create count zero. |
| `CreateOriginal` / `CaptureBirth` | Sealed transport requires exclusive original creation relative to supported writers and returns its captured identity directly to the invocation. The native adapter holds the continuously fenced common guest mutation lease through absence, one POST and owner commit; Docker's idempotent create alone is insufficient. Real lock-owner and stand-in controls target contention, lease loss and ambiguous creation; their presence is not a passing run. |
| `ReplaceVolume` / `PublishEnrollment` | Captured binding/birth/directory must equal fresh observations; root/lock/record/staged inode and bytes remain exact before rename. Copied-label replacement and post-effect file/lock/root controls refuse. |
| `ConfirmDirectorySync` / `CrashOrFailure` | Commit return follows enrolled rename and parent sync, then final guest/observation/files/deadline fences. Failed final sync returns uncertainty even if the enrolled pathname is visible. No reopen recovers an original-create capability. |
| `ReadRetained` / `RetireCompute` | Existing-only locked read never rewrites binding or stable identity when caller compute references change. Native receipt4 keeps data outside compute resources, and teardown has no data-delete effect. This unchanged model does not qualify the newly wired runtime or real SQL retention. |

The positive exploration exhausts 38 distinct states. Four guard-removal
controls must fail `NoExistingAdoption`, `OriginalBirthAtCommit`, `NoPendingMatch`
and `RetirementPreservesData` with the exact final-state witness.
Registry/checker contracts reject incomplete exploration and
unrelated failures. This model does not prove fsync/crash durability, real guest or
volume observations, atomic ownership against unsynchronized external writers,
transport cancellation, SQL contents/retention or NC05 application acceptance.
No fairness or eventual recovery is asserted.

The original 38-state model treats abstract volume identities as distinct; it
does not establish unique continuity from name/labels/birth/device/inode metadata.
`MetadataAliasing.tla` adds the explicit empty-replacement counterexample: actual
volume changes while the complete reported metadata tuple stays identical, and
metadata-only `ReadRetained` falsely matches. Its separate `metadata-alias`
negative control requires that exact same-state witness. The new control is
qualified as a negative counterexample; the historical 38-state result is not its qualification.
The root-witness guard assumes an already-enrolled original witness and abstracts
subsequent read-only verification; its original-seed helper/runtime and whole-root/xattr copying exclusion remain
separate from this finite model. Ordinary native persistent startup stays gated.

Run `bun run test:models` with Java 17 available and `TLA2TOOLS_JAR` pointing to
TLA+ 1.7.4's `tla2tools.jar`. The runner checks the SHA-256 before executing Java:

```text
936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88
```

Official artifact:
https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar

`JAVA_BIN` may select an explicit Java executable. The runner does not install tools
or change global Java settings. CI's Runtime state models job supplies Java and the
pinned artifact. Each check has a 120-second timeout, 512 MiB Java heap and bounded
output. Positive checks use two TLC workers. Negative controls use one, so each reports
the same counterexample on every run, however busy the host is. Every gate owns a
private directory for TLC metadata, copied
models, and Java standard-module extraction (`java.io.tmpdir`). The runner waits
for Java to exit before removing that directory after success, failure, SIGINT,
or SIGTERM. Concurrent worktrees therefore do not share unpacked standard modules.
No credentials or running VM are needed.

Checks run one at a time by default. `bun run test:models --jobs=4` runs up to four at
once, each with its own `java.io.tmpdir`, and is what CI uses. In parallel runs,
the runner saves the `start-graph` and `runtime-service` positive checks for last
and runs them one at a time. This keeps other Java processes from competing for
CPU during the two longest searches. The first failure stops the other checks.
Allow about 1 GiB of memory per job.

Run `bun run test:models:concurrent <other-worktree>` to check failure and
signal cleanup with one job and with four, then run three pairs of complete gates with
four jobs each. The other checkout must
contain the same runner revision; omit it to run both gates in this checkout.
The check verifies separate Java temp roots, marker isolation, and removal of
each run's scratch. It uses the same Java and pinned jar as `test:models`.
This check runs on demand, outside `bun test` and CI; each TLC invocation retains
the 120-second timeout.

## Stable updater backup retention

[UpdateBackups](update-backups/COVERAGE.md) checks that a link at the
assets path or inside the installed directory cannot trigger removal of a
backup holding the linked files. The 152 states include one interrupted
attempt and retry. Three fault controls cover cleanup order, directory type
and backup identity. Two witnesses reach normal expiry and recovery.

## Native foreground recovery lease takeover

The companion [PreReady coverage](native-frontend-recovery/COVERAGE.md) checks
settled pre-Ready selection, durable admission release and startup exclusion
during incomplete recovery: 160 states and three intentional negative controls.
It adds no authority for pending effects or live/uncertain host processes.

`native-frontend-recovery/Recovery.tla` models the explicit saved-run frontend
recovery lease protocol. The positive configuration exhausts **602 distinct
states** (695 generated, maximum depth 22). It bounds one lease to two new candidates,
one crash, one immutable resource selection and one possible foreign-binding
substitution. Two initial states cover a fresh active recovery at release and a
dead selected owner awaiting takeover. The same protocol serves the primary and
mutation leases; this model checks one lease and assumes its enclosing required
guard is held. It does not establish the ordering of both leases together.

Reservation, promotion, issuance, current-owner binding, release intent, owner
unlink and directory removal are separate transitions. A pending selector records
the current candidate's exact identity but grants no active lease. Crashes clear
live authority while retaining committed selectors and release phases. Unknown
pending publication refuses, and expected absence needs the preexisting release
intent. Fresh release-publication failure retains its owner. Retry can continue
from a committed candidate before/after promotion or an owner-unlinked directory;
resource progress still requires actual issued authority and unchanged original
membership. Four unsafe controls remove reservation, release, active-authority or
binding checks. Five reachability controls require completion after the named
crashes, unknown-pending refusal and fresh-release retention.

| Model boundary | Implementation mapping and separate evidence |
| --- | --- |
| `ReserveCandidate` / `BindCandidate` | `createNativeComposePrivateMutationLock.withPreparedRecoveryLock` exclusively writes `owner.pending`, then the frontend `publishIntent` commits its exact inode/raw-byte selector before promotion. Reservation callbacks change only lease metadata. |
| `PromoteCandidate` / `IssueLease` / `BindIssuedLease` | The shared owner rechecks the current/candidate selectors before rename, issues its private active lease only afterward, and the frontend commits the current owner before resource phases can advance. |
| `AdvanceResources` | `recoverNativeAuthoredProject` requires both actual guards, strict original Ready/start/source selections and an authenticated native Removed receipt with null current observations. The three abstract steps are retirement intent, exact Ready unlink and completion; native resource cleanup and other frontend members are omitted. |
| `ArmRelease` / `RemoveOwner` / `RemoveDirectory` | Frontend primary and mutation release flags commit before the shared owner removes the exact owner and directory. `withFreshRecoveryLock` retains both on a failed durable release callback. |
| `Crash` / `RecoverSavedCandidate` / `ReadmitOwner` | The finite child tests SIGKILL the retained child before promotion, after promotion and after owner unlink, then use the same saved intent to retry without replaying cleanup. |
| `RefuseUnknown` / `ReplaceBinding` / `LoseAuthority` | Implementation controls refuse unbound pending publication, live candidate, same-byte/new-inode candidate replacement and revoked issued authority. The model summarizes those identity fields by one version rather than proving real inode/boot/process readers. |

Each committed durable write is one abstract action; partial writes, pending
intent refusal, fsync durability, hash/entropy/UTF-8 bounds, real filesystem
substitution, OS process identity, deadlines, callback rejection, signal delivery,
socket/guest boot proof and native environment retirement need separate source and
implementation checks. Hardlink archive interruption remains a retained refusal
and is omitted. No fairness, unlimited-crash recovery, provider effects, old-format
compatibility, data deletion or whole NC05 acceptance is claimed.

## Interruption during native storage checks

[StorageCall](native-storage-call/COVERAGE.md) follows one pending operation on a
single provider lease. The caller may relinquish its own pending record after
an interruption before dispatch or after a confirmed read. It must still
prove the owner, receipt, lease and pending record match. An unknown result,
an incomplete seed or a crash keeps the record. The positive run covers 45
distinct states. Four fault controls and two reachability checks distinguish
safe reopening from replaying an uncertain operation.

## Native storage witness enrollment and read-only resume

`native-storage-witness/Witness.tla` checks a proposed storage continuity protocol.
This maintained model is separate from the storage-witness owner, codec and
required version-three generation-receipt foundation. It does not qualify those
implementations or their future engine carrier and CLI activation. The positive configuration exhausts **352 distinct
states** (550 generated, maximum depth 18), with four initial states: absent
storage, or untracked existing storage with a missing, matching or wrong marker.
Existing untracked storage requires explicit adoption; matching bytes alone do
not silently enroll it.

An exclusive enrollment slot is published before the immutable `Expected` record;
a crash between them leaves a retained empty slot that refuses ordinary retry.
The expectation is durably published before creation or seeding.
Only its original live opaque capability may arm the seed once; arming consumes
that capability before the effect can await. Creation, marker publication,
observation and enrolled-record completion are separate crash boundaries. The
completion step rechecks both the observed proof and the current exact witness.
A crash revokes initial seed and completion authority while retaining published
records. Reopening an interrupted `Expected` refuses even if the marker now
matches: it preserves the anchor and reports a need for explicit reconciliation.
That future reconciliation contract is not modeled as automatic promotion.

After successful enrollment, down/up and recovery use the saved expectation and
read-only witness comparison. Neither operation can seed or append another
enrollment. Workload admission requires the enrolled reference, matching marker,
matching resource binding and current mutation authority. `EmptyReplacement`
keeps metadata unchanged while removing the marker, representing a replacement
whose physical name, labels and reported birth cannot distinguish it. A copied
matching marker with foreign resource metadata also refuses.

Eight unsafe controls remove one obligation each: seed-only-initial authority for
resume and recovery; missing, wrong or foreign-binding witness admission;
completion after exact proof; immutable expectation; and read-only enrollment.
Ten safe-path controls deliberately violate reachability predicates: cold
creation, down/up without reseeding, enrolled recovery without reseeding,
interrupted slot publication, enrollment with missing or matching marker,
missing/wrong marker resume refusal, stale proof refusal and untracked legacy refusal. The interrupted
missing-marker witness requires an already-created volume, so it cannot pass only
through a pre-effect crash. All controls require TLC exit 12, the intended
invariant and complete action/field evidence in one state. Parser errors,
arbitrary failure, split-state evidence and an incomplete positive exploration
fail the runner.

| Model action/state | Intended foundation mapping and separate implementation obligation |
| --- | --- |
| `ReserveIntent` / `intent` | `prepareNativeComposeStorageWitness` first calls `armNativeComposeStorageWitnessIntent` to publish a required v3 `Expected` entry under the existing generation mutation, then exclusively creates and synchronizes the private per-volume slot before writing the expectation. An empty or absent interrupted slot retains the receipt intent and cannot be recreated. The model's slot intent abstracts that refusal; it does not model the enclosing generation receipt. |
| `PublishExpected` / `expected` | `prepareNativeComposeStorageWitness` validates active pending-generation authority, exclusively publishes/syncs an immutable random 32-byte expectation and exact engine/instance/owner/physical-volume/logical-volume/generation/pending binding, then returns an opaque live capability. Its explicit `prepareNativeComposeStorageXattrWitness` path additionally requires captured artifact pins and a distinct version-three directory-xattr expectation; the v3 intent requires the carrier tag, artifact and private journal token before slot creation. Initial xattr creation uses the generation owner's separate `storage-create` phase: startup or the original empty cold run only, never general run material effects or recovered seed authority. The model abstracts that original cold capability without distinguishing the CLI operation. A failed publication must not grant a capability. |
| `ArmSeed` / `PublishMarker` | `enrollNativeComposeStorageWitness` consumes the original capability before awaiting its single seed callback. The explicit xattr path instead permits one captured cold-provision callback and one seed invocation, then separate read-only proof. `runNativeComposeStorageXattrHelper` requests `XATTR_CREATE` once through syscall ports, without retry/repair. Actual cold newness, non-creating current-root transport, child ownership/reaping, Linux ABI and kernel durability remain unqualified. `CreateVolume` is an abstract boundary, not evidence that this source creates Docker volumes. |
| `ObserveEnrollment` / `CommitEnrollment` | The owner verifies the distinct archive or xattr result, exclusively publishes/syncs/re-reads the completion file, and rechecks owner/expectation anchors. The xattr path binds exact artifact/context/volume/root and canonical kernel response hash; fresh root discovery, token read and post-read root discovery are separate injectable invocations. It issues a private one-use proof bound to the exact live authority and generation; `publishNativeComposeStorageWitnessEnrollment` consumes only that issued proof and obtains its reference and fresh verifier from the owner. The receipt protocol verifies again before attaching `Enrolled` and rechecks live authority after the final filesystem await before publication. The model's current exact witness predicate is stronger than finite observations across real engine awaits; that remains a separate transport obligation. Its completion is the enrollment record, not a generation's ready receipt. |
| `Down` / `BeginResume` / `ReadWitness` | `verifyNativeComposeStorageWitness` validates the saved reference, anchored files/directories, fresh observation and exact archive or xattr value, then re-reads and rechecks ownership without writing storage. Xattr verification publishes/synchronizes private finite helper intent while keeping the volume read-only; it never provisions, seeds or reenrolls, and brackets each fresh invocation with exact daemon/birth/current-Mountpoint/holder and authority checks. The receipt protocol requires read-only storage proof before/after startup/run and at both completion receipt boundaries. The CLI refuses witness-bearing startup/run/exec; actual down/up activation remains unqualified. |
| `Crash` / `Recover` / `RecoveryDisposition` | Persisted `Expected` without confirmed completion retains its original bytes and refuses inspection-to-enrollment promotion. Reopened records cannot recover an original seed capability. Required finite xattr carrier intent also survives unknown outcomes after enrollment; saved checks block replay and retirement, including unpublished helper IDs. Explicit saved `down --recover` can stop engine resources but returns incomplete with unresolved intent and pending generation retained, skipping dependent ownership retirement. An explicit read-only reconciliation interface requires its own source review and tests; neither this model nor the foundation implements it. The model does not represent finite helper intent/publication/cleanup. |
| `EmptyReplacement` / `WrongMarker` / `ForeignMetadata` | Owner/codec controls distinguish absent/wrong bytes, fresh foreign binding and same-metadata empty replacement. Xattr owner controls also refuse an old pinned-root result and same-birth root exchange during final proof. `encodeNativeComposeStorageWitnessArchive` and the tagged xattr codec are distinct; byte decoding, namespace transport and read-only engine behavior are outside this model. A copied matching witness with otherwise identical metadata is outside the empty-replacement guarantee. |
| `DriftAuthority` | Existing opaque generation authority must reject changed pending selection or revoked lease before seed/completion, and recheck after asynchronous proofs. The model summarizes those identities by one version; it cannot qualify real lease/token/inode checks. |
| `ReplaceExpectation` / `ReenrollReadOnly` | Immutable anchored records must reject replacement and read-only reopen must not append enrollment, even with matching marker bytes. Filesystem substitution and exact write counts require separate source regressions. |

The finite bound has one volume, one crash, one down/up, two binding versions and
two distinguishable nonempty markers; marker `1` abstracts expected random bytes,
`0` absence and `2` wrong bytes. A single storage fault can occur before completion
or subsequent workload admission, including between observation and completion.
It is not an active watcher for corruption after a workload has started. Each
durable publication is modeled as one completed write; partial writes, fsync
durability, generation receipt decoding/publication, archive bytes/limits, entropy, secrecy, filesystem symlinks/inode reuse,
malicious same-user replacement, multiple-volume concurrency, repeated crashes,
real resource creation and child effects are omitted. Current resource and owner
proofs are abstract predicates; arbitrary concurrent engine changes and atomicity
between an actual carrier read and workload launch require separate qualification.
Explicit authorized legacy adoption is not modeled. No fairness, eventual
recovery, data-payload integrity, legacy historical continuity, command activation
or whole NC03 completion is claimed.

## Native file-material retirement

`native-file-material/Material.tla` checks the private file retirement protocol.
The filesystem owner and bounded acquisition are wired into the experimental
ordinary Compose command path. Source CLI controls use the real compiler, file,
generation and process owners with strict read-only Docker stand-ins; actual
compiled engine delivery remains a separate qualification. The model
starts after one uncertain startup has durably published its generation/reference
and two immutable material members. Generation completion, retirement intent,
each member unlink and the final retired marker are separate steps. One crash can
occur between any two effect or commit steps. Hook uncertainty, child uncertainty
and source availability give eight initial states. The positive configuration
explores **8,388 distinct states** (27,724 generated, maximum depth 21), including
durable stop arming, original-attempt reaping and unknown stop retention after a
crash. A subsequent stop never changes that unknown child into a reaped child.

Nine guard-removal controls distinguish the protocol obligations: retain the
pending generation until all material retires; require owned-container absence,
known hooks and known startup/stop children before deletion; refuse substituted saved anchors;
recheck ownership and pending intent after the finalizer; and refuse missing live
material without a previously recorded retirement intent. Two further controls
deliberately violate reachability predicates at safe completion: one after a crash
between member deletions, the other with unavailable authored source. These are
required counterexamples, so the positive model cannot pass by disabling cleanup
or requiring a fresh source to perform saved stop recovery. Each negative requires
TLC exit 12, its named invariant and complete witness in the same state.

| Model action | Implementation boundary |
| --- | --- |
| `Recover` / `StopContainers` | The generation mutation owner retains the exact saved pending/current generation and stops owned resources. `retireNativeComposeSavedFiles` rereads the immutable private document; saved stop does not acquire authored files or decrypt values. |
| `ArmStop` / `ReapStop` | `prepareNativeComposeSavedFileStop` appends/syncs `stop-armed` on every exact retained reference before Compose. `runNativeComposeOwnedFileChild` rechecks cancellation, deadline and ownership after arming; a synchronous normal/terminal spawn fence prevents delayed launch. The original live opaque stop attempt alone may record `stop-reaped`; actual child natural exit and owned-group absence are separate from resource absence. An older unknown stop returns no new completion capability and continues to veto retirement. |
| `BeginRetirement` | `native-compose-file-owner.ts` validates all immutable members before appending and syncing a retirement intent to its fixed-inode private journal. Missing material before intent refuses. |
| `DeleteMember` / `MarkRetired` | `retireMembers` checks the live generation authority, root/manifest/journal anchors, callback-provided owned-container absence and exact member identities. Every unlink has a separate directory sync; the final retired record is synced separately. |
| `ResumeRetired` | Saved recovery selects the exact private generated extension and validates its immutable root, snapshot, manifest and journal inode. Existing retirement intent permits missing original members; replacements refuse. No orphan discovery or material recreation occurs. |
| `CommitStop` | `native-compose-generation.ts` provides `beforeComplete` followed by fresh generation, ownership and pending checks. The command callback retires old file snapshots before completion and rechecks the saved engine during final ownership checks. The source CLI drift control changes the engine only after the retired marker and verifies retained pending/retry. |
| `DriftAnchor` / `DriftOwner` / `DriftPending` | Independent substitution during an await must cause refusal, including after retirement and before the generation receipt commits. |

The model summarizes exact root, receipt, lease, token and device/inode identities
by version 1; version 2 is a substitution that the saved reference cannot adopt.
It treats persisted writes and individual unlinks as atomic, and summarizes fresh
whole-owner container absence as one boolean. It does not model acquisition,
source descriptors, fsync durability, byte bounds, binary/empty material, encryption,
actual inode reuse, mode/UID/GID, Docker mount projection, arbitrary simultaneous
external container creation, replacement of a live generation, repeated crashes,
or uncertain-child containment. Stop-child proof callback internals and real process
identity checks remain outside this finite model. Pre-stage ancestor-bind confidentiality
and literal mount overlap observations also remain implementation obligations outside
the modeled deletion predicate. No fairness or eventual cleanup is asserted.
`tests/native-compose-material-authority.test.ts` covers copied identity, lock/receipt
substitution, lease revocation and awaited escaped work.
`tests/native-compose-file-sources.test.ts` exercises actual compiler planning,
binary/empty acquisition, the existing managed encryption owner, tombstones,
overlay scope, linked worktrees and source drift.
`tests/native-compose-file-command.test.ts` uses the real source CLI and strict
Docker stand-ins to cover exact bytes/modes, missing managed key, before-hook file
creation, source-free stop, replacement, unknown startup/stop children, hook crash
and post-retirement engine, member and mount drift. Preexisting ancestor binds must
refuse before any member staging; late drift must reach the retired marker and
preserve pending. These controls do not qualify actual Docker binds.
`tests/native-compose-file-owner.test.ts` covers exact bind projection, missing or
replaced members, partial unlink interruption, source-free retry, replacement
handoff, uncertain hooks, unknown startup children and post-finalizer ownership
drift. The owner records reaping only through the original live armed attempt;
container absence does not create missing child-completion evidence. Cancellation
from the final startup/stop arm keeps the exact pending reference and spawns no child.

These filesystem regressions and injected proof callbacks do not qualify a real
engine, arbitrary unsynchronized external writers, crash durability on every
filesystem, or whole NC03 acceptance. The model omits acquisition, unarmed rollback
and creation of the reaped record; source tests cover those separate boundaries.
The compiled synthetic engine fixture and frontend source review remain required.

## Native Compose routing stop recovery

`native-route-stop/Stop.tla` checks the generation receipt and hostname claims as
two separate durable stores. It starts with one uncertain routed startup, with
either a known or uncertain host-hook outcome. Stopping owned containers, Caddy
route convergence, observation, claim exclusion, claim retirement and generation
completion are separate actions. One crash can occur between any two effect or
commit steps; explicit retry retains the same saved generation and route reference.
The positive configuration explores **202 distinct states** (338 generated,
maximum depth 16), including completion after claim retirement and a crash between
those commits. No fairness or eventual cleanup is asserted.

The main negative control removes only the completion-order guard. It reproduces
the lost-recovery failure: `CommitStop` clears the pending generation while
`claimHeld = TRUE`, even though the owned workload is absent. Three further
controls remove the absence, exact-reference or hook-completion guard and require
`NoUnprovedRelease` to fail in the same `RetireClaims` state. The
`completion-reachable` control instead asserts `NeverComplete` and must fail at a
safe `CommitStop`; the positive model does not pass by disabling all recovery.
Every control requires TLC exit 12, its named invariant and complete same-state
witness. Parse errors, timeouts and partial exploration are failures.

| Model action | Implementation boundary under `src/lib/` |
| --- | --- |
| `Recover` / `StopWorkload` | `native-compose-generation.ts` mutation/recovery owner writes pending `down` before the command removes exact owned containers and networks. Persistent volumes remain. |
| `ConvergeProxy` / `Observe` | `native-compose-route-owner.ts` independently verifies whole-owner container absence, exact ingress and active proxy route absence. Container absence alone is insufficient. |
| `ReplaceReference` / `AcquireClaims` | `native-compose-route-claims.ts` validates anchored journals under the cooperative claim lock; selection before exclusion cannot authorize a replaced reference. |
| `RetireClaims` | Explicit verified stop recovery retires retained/armed attempts only after fresh absence proof and revalidation. It cannot grant live completion or clear unknown host-hook effects. |
| `CommitStop` | `native-compose-command.ts` invokes route retirement in `beforeComplete`; `native-compose-generation.ts` rechecks generation, engine ownership and pending intent before the completed receipt. |
| `Crash` | Durable generation/reference survive, while process locks do not; retry does not replay startup or infer completion from a missing process. |

Claim retirement is one aggregate modeled step; interrupted per-host journal
writes and unlinks require the separate implementation crash/retry regressions.
The abstraction treats durable writes as atomic and summarizes exact engine,
proxy, resource and filesystem identities by one reference version. Cooperative
exclusion prevents version replacement after claim admission. The modeled
pre-lock substitution is a refusal control. Arbitrary external Docker writers,
same-user filesystem replacement, actual fsync/inode checks, journal parsing,
PID reuse, boot changes, repeated unbounded crashes, actual TLS, data continuity
and the cleanup of a pre-fix already-lost receipt are outside this model.
Implementation regressions and the registered `native-config-routing` Docker
scenario supply separate evidence. The model does not prove those checks,
browser access, performance or whole NC03 completion.

## Native foreground down hooks

`native-foreground-down-hooks/DownHooks.tla` checks the value-free down-hook journal
that a native Compose-import foreground `up` shares with `hack down`. One generation
whose project declares down hooks starts with the frontend running `up.after`. The
frontend owes the hooks, publishes readiness, and on the first interrupt claims its
owed record, runs `down.before`, stops the graph, retires lifecycle processes and runs
`down.after`. A second interrupt cancels a running `down.before` (known, unsuccessful
completion). The graph can also end by itself. One `hack down` client may run, and be
retried once, from another terminal: on a live graph it claims an owed record, or no
record (an older frontend, or one still in `up.after`); on a stopped graph it waits for
the frontend's finalization and runs only what is still owed. A known `down.before`
failure of `down` restores the claimed record so an explicit retry may run it, as on
Compose. Either process may crash at any step; a crash keeps the durable record, so a
started phase becomes unknown. A later `up` (`NewUp`) supersedes any record except a
started one. The journal is one record replaced by compare-and-swap; the model treats
each replacement as atomic. The pool boot can also end under the ready run
(`BootEnds`: `runtime down --force`, a crash, or a boot another project replaced): its
services go with the boot and the frontend ends as a crash would, keeping its owed
record. A later `down` then retires that record instead of running it (`DForfeit`,
the `bootEnded` session; HACK-2715, seen on a real VM at efcec5d3), and still runs a
`down.after` an earlier down left owed.

The positive configuration explores **1,288 distinct states**. `Safe` requires that
`down.before` never starts while another start is running or unknown, or after a known
success; that `down.after` starts once, only after the graph stopped and a known
successful `down.before`; that a started-unknown phase blocks a new generation; that
an interrupt during `up.after` never runs, or leaves owed, the frontend's down hooks;
and that no `down.before` starts after the run's pool boot ended. No fairness or
eventual cleanup is asserted.

The main negative control removes the journal guard (claims ignore the record) and
must fail `Safe` when `DStart` or `FInterrupt` starts a second concurrent
`down.before`. `unknown-generation` removes the started-phase refusal and must fail at
`NewUp` with `unsafeGen = TRUE`. `owed-after-interrupt` removes the owe withdrawal and
must fail at `FInterruptAtPublish` with the frontend's owed record left behind.
`complete-reachable` and `recovery-reachable` assert `NeverComplete` and
`NeverRecovered` and must fail at a safe `FAfterDone`/`DAfterDone`, and at `DAfterDone`
after a frontend crash: the positive model does not pass by disabling the stop or the
crash-recovery path. `owed-after-boot-end` turns the forfeit off (`ForfeitOnBootEnd =
FALSE`) and must fail `Safe` at `DStart` with `unsafeBoot = TRUE`: the efcec5d3 run,
where `hack down` ran the ready run's owed `down.before` after the boot ended.
`after-owed-post-boot-reachable` asserts `NeverAfterPostBoot` and must fail at a safe
`DAfterDone` after the boot ended: an owed `down.after` still runs.

| Model action | Implementation boundary under `src/backends/` |
| --- | --- |
| `FOwe` / `FPublish` / `FInterruptAtPublish` | `native-project-start.ts` calls the journal's `owe` as the last step of readiness publication; `native-project-down-hooks.ts` withdraws it when an interrupt was observed. |
| `FUpAfterInterrupted` | `native-project-process.ts` takes the forced stop path for a stop request before readiness; no `beforeStop`. |
| `FInterrupt` / `FBeforeFinish` / `FCancelBefore` | `beforeStop` from `native-project-foreground-stop.ts`; the second interrupt aborts the force signal that cancels the hook (`runLifecycleCommands` in `src/commands/project.ts`). |
| `FCleanup` / `FAfter` / `FAfterDone` | Confirmed foreground cleanup, `hooks.cleanup` and then the journal's `after`, before the finalization acknowledgement. |
| `DStart` / `DBeforeFinish` / `DCleanup` / `DAfter` / `DAfterDone` | `openNativeDownHookSession` in `native-project-down-hooks.ts`, used by `native-project-down.ts`; the stopped path reads the journal only after `waitNativeProjectFinalization`. |
| `NewUp` | `admitNativeDownHookGeneration`, called before `up.before`. |
| `FCrash` / `DCrash` / `OrphanStops` | Process death leaves the record; a detached graph owner may finish stopping or be stopped by recovery. |
| `BootEnds` / `DForfeit` | The start's pool watch (`native-start-pool-watch.ts`) ends the frontend with its boot; `native-project-down.ts` knows the boot ended when it started the pool, recovered an exited provider, or recovered the run by the dead-owner recovery hint, and opens the session with `bootEnded`. |

The model does not cover real fsync or power-loss durability, a journal lock left by a
crash inside the lock (it refuses closed and needs inspection), multiple generations,
more than two `down` invocations, environment resolution, or the graph owner's process
group on a real host. Ordinary tests map its counterexamples: concurrent claim,
second-interrupt cancellation, failure, crash recovery and unknown refusal.

Direct VM projects use the same record format. The Rust
[journal](../../../packages/hack-cli/src/saved/direct/hooks.rs) implements
the generation and phase claims. The [owner](../../../packages/hack-cli/src/native/direct/owner.rs)
and [down command](../../../packages/hack-cli/src/native/direct/state.rs)
serialize on the project operation lock. The [interoperability tests](../../../packages/hack-cli/tests/direct_project/hooks.rs)
exercise stopping a project from the other CLI. The pool boot actions only
apply to the pool. The [Direct VM model](cli-direct-project/COVERAGE.md)
covers ownership, readiness and rollback for that path.

## Projects registry writer ownership

`registry-writer/RegistryWriter.tla` models two one-shot writers, two independent
reclaimers, immutable receipt identities, writer/reclaimer crashes, and conservative
PID-reuse refusal. The positive configuration exhausts **7,721 distinct states**
(24,575 generated, maximum depth 21). It checks type safety, mutual exclusion and
that every live writer retains its published lock until its own release. TLC action
coverage includes 232 enabled `Reap` transitions, 1,290 `Release` transitions and
3,930 `CrashRecovery` transitions; the safety checks do not pass by excluding recovery
or crashes. No fairness or eventual recovery is asserted.

The negative control removes only the recovery guard. It must exit 12 and violate
`NoLiveOwnershipLoss` in a single `Reap` state with `unsafeReap = TRUE`, `lock = 0`
and `guard = 0`. `unsafeReap` means that the unlink removed a live receipt different
from the receipt previously checked by that reclaimer. The counterexample is:
publish writer 1; writer 1 dies; both reclaimers independently inspect and validate
receipt 1; one unlinks it; writer 2 publishes; the second unlinks writer 2's receipt.
Which symmetric writer/reclaimer acts first is immaterial. A parse error, arbitrary
nonzero exit, different invariant or witness split across states is not success.

| Model action/state | `src/lib/projects-registry-lock.ts` boundary |
| --- | --- |
| `Prepare` / `Publish` | `withProjectsRegistryLock` finishes the private owner receipt; `publish` uses exclusive hardlink creation. Receipt completion and publication are separate; an empty shared owner is never a modeled state. |
| `InspectRelease` / `Release` | `releaseIfOwned` validates exact receipt identity/bytes before unlink. The model separates inspection from unlink instead of assuming an atomic compare-and-unlink. |
| `ObserveBeforeGuard` / `AcquireGuard` | `recoverDeadOwner` may cheaply inspect before exclusive `mkdir` of the recovery guard; this prior observation never authorizes removal. The model permits even irrelevant preliminary observations, a conservative superset of the implementation. |
| `Observe` / `CheckReceipt` / `Reap` | Fresh receipt/death inspection and identity revalidation under the guard, followed by a separate path unlink. No other cooperative reclaimer can remove/rebind the selected dead receipt between those steps. |
| `FinishRecovery` | Remove only this invocation's recovery guard. Another writer may publish once the dead receipt is removed, including before guard retirement. |
| `CrashWriter` / `ReusePid` | Process exit preserves a published receipt; only modeled ESRCH permits recovery. An occupied/reused PID conservatively refuses, even when the old writer really died. |
| `CrashRecovery` | An interrupted reclaimer leaves its non-reclaiming guard. Offline inspection can be required; automatically stealing that guard is not modeled or authorized. |

The finite model treats each receipt as a unique identity and each exclusive link,
mkdir or unlink as one filesystem operation. It does **not** make a multi-operation
inspection/removal sequence atomic. It assumes cooperating new-protocol writers in
a private local directory; legacy v4 writers with age-based reclamation and arbitrary
same-user path replacement violate those assumptions. It omits actual device/inode
reuse, hardlink counts, permissions, symlinks, byte parsing, disk durability, registry
content, process-probe errors, signals, elapsed-time bounds and repeated/unbounded
restarts. Missing or inaccessible process information is never abstracted as death.
Receipt preparation can fail or be cancelled without publication; publication errors,
descriptor cleanup and cancellation during I/O require implementation tests.

Process-based registry tests must connect the counterexample to overlapping
reclaimers and a live successor, prove old live receipts are retained, and exercise
dead-owner, malformed-owner, symlink and release-identity refusal. The abstract pass
does not prove the implementation, mixed-version safety, performance or application
acceptance. Logs and TLC metadata belong in ignored run directories, not this tree.

## Missing post-reboot publications

`absent-publication-recovery/Absent.tla` checks one explicitly selected cleanup
racing one foreground publisher. The positive configuration explores 247 distinct
states, including one recovery-process crash, two non-volume cleanup effects and
one input-version change. Both participants acquire the foreground lock before the
Engine lease. Ordinary publication occurs under the foreground lock before Engine
admission, matching the implementation. The durable absence intent survives a
crash; a restart cannot publish until cleanup and separate absence retirement are
confirmed. A changed selection
cannot resume cleanup. Completion and retirement are separate steps, so a crash
between them remains visible.

Four guard-removal controls require TLC exit 12 and a named same-state witness:

| Control | Required failure |
| --- | --- |
| `negative` | `NoPrematurePublication` in `Publish`, with a durable intent, incomplete cleanup, no retirement and a newly published owner |
| `unwitnessed-cleanup` | `NoUnwitnessedCleanup` in `CleanupOne`, with both locks held but no intent |
| `stale-selection` | `NoUnwitnessedCleanup` in `CleanupOne`, with a durable intent but selected version 1 and current version 2 |
| `unconfirmed-retirement` | `NoUnconfirmedRetirement` in `RetireAbsentPublisher`, before cleanup or intent |

| Model action | Implementation boundary under `packages/runtime-core/src/provider/` |
| --- | --- |
| `AcquireRecoveryForeground` / `AcquireRecoveryEngine` | `graph/absent_publication_cleanup.rs`: deterministic lock-only reservation before the Engine lease; matches foreground startup's lock order |
| `WriteIntent` | Private durable run-scoped absence intent before any cleanup effects |
| `CleanupOne` / `CommitCleanup` | Exact selected, data-retaining `cleanup_owned(..., false)` and stopped receipt confirmation; tagged absent bridge authority remains distinct from pinned predecessors |
| `RetireAbsentPublisher` | Separate durable absent-publication retirement proof tied to completed cleanup |
| `AcquirePublisherForeground` / `AcquirePublisherEngine` / `Publish` | `graph/foreground/transport.rs` admission barrier plus `graph/foreground.rs` Engine acquisition; explicit retired binding needs completed proof |
| `CrashRecovery` / `ChangeInputs` | Retained intent and exact retry; reinspection refuses changed host/guest boot, input bytes or resources |

The model assumes validated legacy inputs, absent roots and resource observations
are summarized by one version. It represents cooperating writers under two kernel
locks and durable writes as atomic commits. It does not prove filesystem fsync,
FD/path identity, raw hashes, PID reuse, private permissions, actual guest or
physical host reboot, bridge cleanup, volume preservation, source-device migration,
later restore generations, browser readiness or performance. Concrete refusal,
interruption and data-marker tests remain required. The recorded old Owner is
legacy corroboration, never a reconstructed foreground Pin or proof of original
physical-volume continuity. No fairness or eventual recovery claim is made.

## Shared HTTPS lifetime

`shared-https-lifetime/SharedHttps.tla` checks the last-lease release racing
with a second application's acquisition. A socket disconnect preserves the lease;
release requires a separate graph-cleanup observation. Closing admission and
finishing shutdown are separate actions so the model exposes that interleaving.
An owner crash retains ownership and permits no automatic adoption.

| Model action | TypeScript boundary under `src/backends/` |
| --- | --- |
| `Acquire` | `native-https-owner-server.ts`: serialized acquisition after exact pool/graph checks and durable lease publication |
| `Disconnect` | Socket closure retains the lease; connection lifetime alone cannot justify retirement |
| `CleanupProof` / `Release` | Independent stopped/removed graph, resource, bridge and hostname checks precede lease retirement; `native-project-recovery.ts` selects the complete recorded lease identity |
| `BeginClose` / `FinishClose` | Last release closes admission before awaiting frontend shutdown; queued acquisitions cannot reopen the closing owner |
| `OwnerCrash` | Retained owner state refuses automatic reuse; absence of a process or socket is not child-cleanup proof |

The positive control explores 64 states, checking lease preservation and no shutdown with a live lease.
The negative control admits the second application during closing and must violate
`NoPrematureShutdown` in a `FinishClose` state with `mode = "closed"`,
`leases = {2}` and `unsafeShutdown = TRUE`. Parser errors or an arbitrary nonzero
exit are not that witness.

This finite safety model has two applications and one helper generation. Cleanup
observations and lease publication are abstract atomic steps; the model does not
prove filesystem durability, authentication, lost-response recovery, executable
identity, descriptor inheritance, child containment or real Caddy behavior. It
does not establish eventual recovery or resource/performance improvements. The
shared-owner process tests and startup/finalization/recovery regressions provide
separate implementation evidence; native multi-application acceptance remains
required before claiming complete concurrent application support.

## Previous-boot shared HTTPS archival

`previous-boot-shared-https/ArchiveHttps.tla` checks one explicit recovery racing
another application's owner startup. It models the owner directory and control
socket as separate atomic renames in either order. Native archival moves the
socket first; the owner-first interleaving is an additional barrier control.
The admission barrier survives one recovery
crash while the provider cleanup lease does not; resume reacquires that lease and
rechecks the exact selection before another move. Startup can observe an absent
owner directory between the two moves, so retaining admission is essential.

The positive configuration explores 92 distinct states from two initial inputs
(eligible or refused), with one crash/resume and one input-generation change.
Original artifacts remain in exactly one original or archived location. Completed
archival and explicit frontend finalization are separate facts. Another
application may create the next owner after archival commits; the selected
application must still finish its own exact frontend recovery.

Three guard-removal controls require TLC exit 12, the named invariant, and one
complete same-state witness. Each accepted archive set follows the model action;
the oracle rejects fields split across states.

| Control | Required failure |
| --- | --- |
| `negative` | `NoPrematurePublication` in `Publish`, after recovery crashes with incomplete archival and owner already archived; socket may still be original or also archived |
| `stale-selection` | `NoUnprovedArchive` in `ArchiveOwner` or `ArchiveSocket`, with selected generation 1 and current generation 2; the action's artifact must be archived |
| `unproved-archive` | `NoUnprovedArchive` in `ArchiveOwner` or `ArchiveSocket`, with an ineligible selection despite held locks and a recorded intent; the action's artifact must be archived |

`Publish` never accepts an empty or socket-only archive set. The archive controls
accept only the action's artifact alone or both artifacts, preserving the exact
selected-proof and unsafe-effect fields. These are scheduling alternatives in the
unchanged model, not weaker invariants.

| Model action | Implementation boundary |
| --- | --- |
| `AcquireAdmission` / `AcquireEngine` | Explicit previous-boot shared-owner recovery takes shared HTTPS admission before native provider/graph cleanup exclusion |
| `Prepare` / `eligible` / `selected` | Exact current completed dead-owner cleanup, retired publisher, immediate boot succession and unchanged owner/lease/socket/executable/data observations |
| `ArchiveOwner` / `ArchiveSocket` | Journaled no-signal, same-filesystem moves preserve selected owner/lease and socket inodes; each effect rechecks the selected state |
| `Crash` / `Resume` / `ChangeInputs` | Durable admission barrier and intent survive interruption; exact dead recovery ownership and unchanged inputs are required to resume |
| `Commit` / `Finalize` | Completed archive proof remains distinct from ordinary lease-release acknowledgement; explicit v3 frontend recovery consumes only its exact selected proof |
| `AcquireStartup` / `Publish` | Normal shared-owner admission prevents a new owner during incomplete archival |

Validated graph, process, filesystem and boot observations are summarized by one
eligibility flag and input version. Admission identity and recovery-process death
are assumed validated before resume. Cooperating provider writers cannot change
the selection under the provider lease; legacy startup must separately remain
quiescent. Atomic renames and durable intent/completion writes are abstractions,
not fsync proofs. The native implementation is in
`packages/runtime-core/src/provider/shared_https_recovery.rs`; explicit v3
frontend selection is in `src/backends/native-project-recovery.ts` and
`src/backends/native-https-owner.ts`. The v1 endpoint has no PID. The macOS
invocation scan in `provider/identity.rs` excludes foreign users, zombies and
different executables before reading arguments. Missing identity evidence and
unreadable arguments of a possible owner both block recovery. The injected
identity tests cover that boundary, which the eligibility flag abstracts.
This model covers the present-socket path
with two moves. The both-absent socket/parent variant has one owner move and
requires separate concrete absence, process and port regression controls.
The implementation also refuses completed replay while a newer shared owner is
active; the model's post-commit startup interleaving is a safety bound, not proof
that this interrupted frontend can finish without first restoring quiescence.
This model does not establish executable absence, PID reuse,
socket/FD identity, permissions, hash integrity, physical reboot, retained volume
continuity, multiple-lease recovery, browser readiness or performance. Concrete
refusal, interrupted-archive, process/socket and native application checks remain
required. No fairness or eventual recovery claim is made.

### Two instances of one dead shared HTTPS owner

`shared-https-instances/ArchiveInstances.tla` (HACK-2813) starts with two routed
instances, `main` and `branch` (a `--branch` instance beside it), each holding one
lease in the same shared HTTPS owner when the provider VM dies. Each instance
recovers its own graph (`RecoverRun`) in either order. The first to finish its
recovery archives the dead owner with every lease pinned (`Archive`). The other
instance then proves its own recovered run and records its own release from that
completed archive (`Member`). A new owner may start in between (`StartOwner`),
and each instance starts again once released (`Up`).

The positive configuration explores 26 states and checks `NoDeadEnd` (some step
is enabled until both instances are up), `NoUnprovedRelease`, `LeaseKept` (each
lease stays in the dead owner or its archive until its release),
`NoPublicationOverDead`, `EachProceeds` (each instance gets out by its own
commands alone: one of its own steps is enabled until it is up) and `Recovers`
(`<>AllUp`) under weak fairness. `ScopedClaims = FALSE` is the archive guard
before: every run of the pool owner had to have retired its publications.

| Control | Required failure |
| --- | --- |
| `negative` | `NoDeadEnd` with the single-lease archive of the code before: both runs recovered, both leases still in the dead owner, nothing can archive it |
| `no-member` | `NoDeadEnd` when the second instance can only ask for an archive of an owner that was already moved: the first is up, the second's lease stays pinned |
| `global-claims` | `EachProceeds` with the owner-wide publication check: one instance recovered, the other not yet, and the recovered one cannot archive the dead owner by itself |
| `unproved-member` | `NoUnprovedRelease` when a member release skips the proof of its own run |

| Model action | Implementation boundary |
| --- | --- |
| `RecoverRun` | The instance's dead-owner graph cleanup to `stopped-data-retained`, which `HttpsArchiveGuard` proves for its own run |
| `Archive` | `shared_https_recovery::archive`: `read_other_leases` pins every other lease in the journal's `other_leases`; the guard requires only this run's publications retired (`require_no_run_claims_locked`) |
| `Member` | `archive_member`: a completed archive whose journal pins this lease, the unchanged archived owner (`archived_evidence`) and `HttpsArchiveGuard::acquire_member` (this run's proof and its own publications retired, without the home-wide authority check), then a `.member.json` record. It has no unit test; the real-VM scenario of main and a `--branch` instance covers it |
| `StartOwner` / `Up` | A new shared owner's admission once the dead one is archived; `recoverNativeHttpsLease` asks for the release of a lease whose generation is no longer the current owner's |

## Missing publication lock retirement

`missing-publication-lock/MissingLock.tla` models one explicitly selected repair of
a missing `operation.lock`, one ordinary consumer, and one retired-publication
consumer. The positive configuration explores **96 distinct states** from two
eligibility inputs. The durable stages are intent, private temp marker, flock,
exclusive hard link, temp unlink, standard retirement journal, socket archive,
owner archive, and completion. One repair crash releases the held locks but keeps
all committed evidence. The model rechecks the selected proof and replacement lock
before each archive move and completion. Neither consumer can enter after both
original paths are gone until the exact completion is durable. The
`completion-reachable` control intentionally violates `NeverComplete` in `Commit`
with the selected replacement lock and no unsafe effect; it proves a finite
completion path exists, not eventual recovery.

| Guard-removal control | Required same-state TLC failure |
| --- | --- |
| `negative` | `NoPrematureConsumer` in `AdmitOrdinary`: archived originals, crashed repair, incomplete intent, ordinary consumer admitted |
| `retired-admission` | `NoPrematureConsumer` in `AdmitRetired` at the same incomplete stage |
| `stale-proof` | `NoUnprovedCompletion` in `Commit` with selected version 1, current version 2 |
| `replaced-lock` | `NoUnprovedCompletion` in `Commit` with a foreign lock path after crash |
| `old-holder` | `NoUncoordinatedLegacy` in `OldHolderPublish` with the gate held at any durable incomplete repair stage from intent through owner archive |

| Model action | Runtime boundary under `packages/runtime-core/src/provider/graph/` |
| --- | --- |
| `Begin` / `WriteIntent` | `acknowledged_publisher/missing_lock.rs::retire` takes the pool publication gate, validates current acknowledged cleanup and exact selection, then writes immutable intent before any lock-path effect |
| `CreateTemp` / `AcquireTemp` / `LinkLock` / `RemoveTemp` / `AcquireReplacement` | `missing_lock.rs::replacement_lock` fsyncs a private marker, holds flock, links it exclusively to `operation.lock`, removes only its exact temp name, and resumes exact partial states |
| `StartJournal` / `ArchiveSocket` / `ArchiveOwner` | `foreground/transport.rs::retire_recovered_publisher_locked_fenced` uses its durable journal and exact effect fence, moving the selected socket before owner receipt |
| `Commit` | `missing_lock.rs::retire` writes completion bound to the intent, retirement journal and replacement lock; `require_no_pending_root` checks the archived identities before consumers proceed |
| `AdmitOrdinary` / `AdmitRetired` | `foreground/transport.rs` and `acknowledged_publisher/missing_lock.rs::require_no_pending_root` refuse incomplete repair for both entry paths |
| `Crash` / `Resume` / `ChangeInputs` / `ReplacePath` | Exact intent, marker and journal retry refuses stale selection or a foreign lock; no ambiguous artifact is deleted to force progress |

The positive protocol assumes an externally enforced maintenance window excludes
pre-gate binaries. The `old-holder` counterexample shows why the new gate alone
cannot exclude a process holding the old unlinked lock inode. The checker accepts
only those explicit incomplete stages in the same `OldHolderPublish` state; TLC may
reach any one first. Each TLA stage is an
abstract durable commit; the model does not prove fsync order, pathname and FD
identity, raw SHA checks, kernel flock behavior, process death, actual graph or
volume preservation, or multi-crash liveness. No fairness is asserted. Native
fault, refusal and exact-retry tests and an observed retained-graph run remain
separate evidence.

This model covers the foreground publication. It does not model the companion
relay-control publication or the CLI's relay construction before foreground
admission. Their acknowledgement-bound retirement, partial-unlink retries and
pre-publication admission checks require implementation regressions and native
restart/data-readback evidence; a `MissingLock` pass does not establish those
properties.

## Active dependency rebinding

`dependency-rebind/Rebind.tla` checks one physical slot shared by two logical
bindings, with old and replacement generations. The unchanged all-running control
explores 21 states. A mixed running/completed control explores 19: the terminal
target must have declared `Completed` readiness and an observed successful exit.
Both targets' old grants and streams retire, but only the running target receives
a replacement grant/helper. The completed service retains its generation/StartedAt;
a shared slot's endpoint generation may change without readmitting that service.
The wholly completed control explores 18 states and ends with original target
admission closed after retirement, without a replacement grant. A terminal-only
slot may complete an empty fence for a later one-off; its old targets stay revoked.

The barrier requires reviewed ownership, fenced target admission, retirement and
stream drain for all historical bindings, replacement readiness for running targets,
and durable receipt commit before activation. Cancellation or owner death leaves
admission closed. A fence here means closed target authority, not necessarily a
closed physical host socket or a concrete `SlotFence` token for terminal-only slots.
The implementation can still accept a bounded unauthenticated preamble.

Two refusal controls each explore exactly two states (initial and owner crash):
an unexpected exit under Started/Healthy readiness and a failed Completed job
cannot pass review. Guard-removal controls must exit with TLC code 12 and violate
`NoWrongTerminalReadiness` in one `Review` state containing `completed = {2}`,
`reviewed = TRUE` and `admitted = FALSE`. The original premature-release control
still violates `NoEarlyAdmission` in one `Release` state with old streams present,
unrevoked targets and no committed replacement. CI rejects other failures.

| Model action | Implementation boundary under `packages/runtime-core/src/` |
| --- | --- |
| `Review` / `completed` | `provider/graph/startup/runtime/rebind.rs` executable, exclusive listener and supervisor checks; exact stopped exit-0 identity with declared Completed readiness; `RebindJournal.completed_services` |
| `Fence` / `Retire` | `provider/relay_owner/managed.rs` slot admission fence, batch revocation and stream drain |
| `Register` | Fresh grants and exact owned guest helper replacement for running services only in `provider/graph/startup/runtime/rebind.rs` |
| `Commit` / `Release` | Synced receipt and committed nonterminal journal before atomic `ManagedOwner::complete_rebinds`; completed terminal journal follows activation |
| `CloseTerminal` | Scoped retirement of all terminal services' historical bindings and empty-fence completion, without terminal replacement grants/helpers; `Phase::Completed` retains service generation/StartedAt with `binding.process = None` |
| `Cancel` / `Crash` | Fenced incomplete journal and explicit owned cleanup; no replay |

The model abstracts individual registration steps for two bindings and assumes
atomic revocation/drain and durable commit. Successful terminal observations remain
fixed during this finite operation; source must recheck exact container Id, image,
StartedAt, exited status, zero PID/exit code, and false Dead/OOM before effects and
commit. Completed services retire all their historical bindings across slots; one
binding per target represents that set here. Helper `None` is valid only for a
journaled Completed service with declared Completed readiness, never for Released
or an unjournaled terminal service. The model does not prove these inspection and
helper-identity checks, native process/supervisor identity, credential secrecy,
filesystem durability, partial multi-slot activation, real guest readiness,
application health, or performance. Rust tests and live replacement traffic remain
required. There is no fairness or eventual recovery claim.

`dependency-rebind/TerminalReuse.tla` separately checks a terminal-only slot's
reuse for one new one-off target. It preserves the established Rebind controls:
closed original-target authority does not imply that a later, distinct job can
never register. Five fixed Boolean observations represent exact original scope,
old generation, all historical targets retired, zero live authorities and no
unresolved lifecycle intent. The 32 possible initial combinations explore 82
states; unsafe combinations cannot initiate the prepared journal or new effects.
For the eligible case, a prepared journal precedes the empty fence, durable commit
precedes empty completion, and only then may one distinct target receive a grant.
No original terminal target receives a grant or helper. Cancellation/owner death
closes admission, retains prepared evidence and cannot replay this operation.

The negative control registers the new target while still fenced, before commit.
It must violate `NoPrematureNewGrant` in one `RegisterNew` state with `grants = {3}`,
`committed = FALSE`, `slotReady = FALSE` and `fenced = TRUE`. An arbitrary checker
failure or those fields spread across different states cannot satisfy the control.

| Terminal reuse action | Implementation boundary under `packages/runtime-core/src/` |
| --- | --- |
| `Review` / inputs | `provider/graph/startup/runtime/rebind.rs` reuses the original selector/context and exact old endpoint generation; terminal service/container checks remain required |
| `Prepare` / `BeginEmpty` | Prepared rebind journal precedes `ManagedOwner::begin_terminal_rebind`; it requires the same scope, retired targets, no live authority or unresolved lifecycle intent and pins the newly reviewed endpoint with expected count zero |
| `Commit` / `CompleteEmpty` | Receipt and committed journal precede atomic `ManagedOwner::complete_rebinds`; `JournalSlot.terminal_only` distinguishes an empty terminal fence from active helper replacement |
| `RegisterNew` | Original-scope ordinary registration for a unique one-off target; `register_replacement` remains forbidden on a terminal fence |
| `Cancel` / `Crash` | Abort, dropped token and reply loss retain a fenced uncertain operation, requiring owned cleanup rather than replay |

This is a second bounded safety abstraction, not a composition proof or a live
one-off test. The eligibility observations are fixed during the operation, and
target 3 assumes a uniquely derived fresh job identity. Native selector/process
checks, endpoint reinspection, real target uniqueness, durable writes, guest helper
behavior, repeated jobs, multiple slots and real one-off traffic remain separate
implementation and runtime gates. The existing Rebind model covers original-target
drain/revocation; this model checks the later commit-before-new-grant boundary.

## Automatic dependency refresh

`dependency-auto-refresh/AutoRefresh.tla` checks the foreground owner's
schedule for automatic host dependency refresh. Its positive configuration
(`MaxRetries = 2`, `MaxAttempts = 5`) exhausts 141 distinct states. A stale
notice (traffic drift or a watched listener exit) arms one attempt; attempts are
single-flight; a refusal before the rebind journal re-arms after a bounded
backoff; a completed rebind clears it; and a failure after the journal closes
the schedule. The negative control removes the close guard (`EnforceClose =
FALSE`) and must fail `NoReplayAfterUnconfirmed` when it starts another attempt
after an unconfirmed rebind. Earlier attempts may have completed or refused
before writing a journal.

| Model operation | Source boundary |
| --- | --- |
| `ListenerExits` / `Traffic` | `foreground/signals.rs` `watch_listener_exit` and `Wake::ListenerExit`; relay owner identity notices drained in `foreground.rs` |
| `Start` / `RefuseBeforeEffects` | `foreground/dependency_refresh.rs` `AutomaticRefresh` (`take_due`, `finish`, `AUTOMATIC_RETRY_DELAYS`) and `automatic_outcome` |
| `WriteJournal` / `FailAfterJournal` | `startup/runtime/rebind.rs` sets the sticky `rebind_unconfirmed` flag before the first journal write; only a completed refresh clears it |
| `Complete` | verified `refresh_dependencies` result; `ListenerWatches::sync` re-watches the admitted endpoints |

The rebind protocol itself is `dependency-rebind/Rebind.tla`. This model does
not prove the kqueue exit delivery, timer accuracy, provider lease acquisition
or that a replacement listener appears; it abstracts the listener as live, gone
or replaced, and the retry delays as an ordered bound.


### recovery-archive-bound

`recovery-archive-bound/ArchiveBound.tla` checks HACK-2576: each pool stop under a
running project ends a boot, the next `up` recovers the run, and a recovery that finds
an earlier completed record moves it aside as bounded history. The bound once
refused the recovery for ever.

| Configuration | What it checks | Result |
| --- | --- | --- |
| `positive` | the oldest proven finished record makes room (`DropOldest`) and files that cannot be proven finished are not counted, over twelve pool stops with a bound of eight | passes: `AlwaysRecoverable`, `Bounded`, `Recovers` |
| `negative` | today: the archive step refuses at the bound and counts every file with the prefix | `AlwaysRecoverable` fails: the stopped run can no longer be recovered |

## Detached native start after a provider exit

[`DetachedPoolWatch.tla`](detached-pool-watch/DetachedPoolWatch.tla) checks
whether a detached frontend's expiry can cause cleanup of a running graph in
a different VM boot. It starts with an exited provider whose record still
looks running, models one recovering start, and permits two subsequent boots
and a provider loss after either. The timer may expire before or after the
graph starts. Frontend exit and Rust owner cleanup are distinct steps.

![Detached pool watch state chart](../../../docs/diagrams/detached-pool-watch.png)
[SVG](../../../docs/diagrams/detached-pool-watch.svg) ·
[Source](../../../docs/diagrams/detached-pool-watch.mmd)

| Control | Result |
| --- | --- |
| `positive` | `NoStaleCleanup` holds across 53 reachable states and three boot IDs. |
| `negative` | A premature record read binds the watch to boot 1. Boot 2 serves, then the timer for boot 1 retires its frontend. Cleanup of boot 2 violates `NoStaleCleanup`. |
| `unfenced-serve` | The watch binds to boot 2, then the pool reboots before graph admission. With the boot comparison removed, the graph serves in boot 3 and the timer for boot 2 stops it. |

| Model action | Implementation boundary |
| --- | --- |
| `BootPool`, `Bind` | `startNativeProjectAttempt` recovers the retained run, then binds the detached pool watch to the successful `runtime up` reply. |
| `Serve`, `Refuse` | The foreground graph receives `--expect-boot`. `HostRelayRuntime::new_scoped` compares the verified boot under the provider lease before creating the relay owner. The relay context also binds subsequent graph admission to that boot. |
| `ObserveEnded`, `ExpireGrace` | `watchNativeStartPool` reads the pool record and observes a matching provider PID or a replaced boot. The callback exits only its own detached frontend. |
| `OwnerCleanup` | `Events::watch_frontend` and `OwnerLoop::step` consume the actual parent exit. The owner cleans up its own enrolled graph. |
| `Finish` | The start's finalizer cancels the watch. User-initiated stop follows the existing owned cleanup path. |

The model assumes unique boot IDs, correct boot observations, and exclusive
native graph ownership. It models indeterminate observations as stuttering and
checks safety without fairness. Shared HTTPS archival, OS timing and VM effects
are outside the model. The TypeScript lifecycle regression exercises both
routed and unrouted recovery and a second provider exit. The macOS-only Rust
regression exercises the stale boot refusal with an owned development VM.

## Foreground native start after a lost VM

[`ForegroundPoolWatch.tla`](foreground-pool-watch/ForegroundPoolWatch.tla)
checks whether a foreground start whose provider VM is lost (SIGKILL, a crash
or a pool stop) exits within a bound, and that it never ends as a lost VM once
its graph is confirmed stopped (HACK-2096). Time is discrete ticks that pass
only while the VM is lost under an unsettled start; the pool check and the
exit are urgent, so a tick cannot pass a due one. The grace is chosen when the
loss is seen: 0 once ready, `Grace` while starting or stopping. `Finishing` is
the window after the graph stopped, while lifecycle cleanup, `down.after` and
the finalization acknowledgement run: the pool then counts as idle, and another
project's `hack up` (HACK-2535) or a `runtime down` may stop it legitimately.

![Foreground pool watch state chart](../../../docs/diagrams/foreground-pool-watch.png)
[SVG](../../../docs/diagrams/foreground-pool-watch.svg) ·
[Source](../../../docs/diagrams/foreground-pool-watch.mmd)

| Control | Result |
| --- | --- |
| `positive` | `BoundedExit`, `NoExitAfterGraphStopped` and `ExitReported` hold across 117 reachable states with `Check = 1`, `Grace = 2`. |
| `negative` | The old code: only a detached owner watched its pool. The foreground start outlives its lost VM past `Check + Grace` and violates `BoundedExit`. |
| `armed-finishing` | The first HACK-2096 change: the watch stays armed after the graph stopped. A pool stop under the finishing start exits it as a lost VM and violates `NoExitAfterGraphStopped`. |

`ExitReported` is a sanity invariant that holds by construction (`ExitOnLoss`
sets the report and the code together); the evidence is `BoundedExit` and
`NoExitAfterGraphStopped` with their negative controls.

| Model action | Implementation boundary |
| --- | --- |
| `Admit` | `startNativeProjectAttempt` binds the watch to the successful `runtime up` reply's boot, for a foreground start as for a detached one. |
| `Ready` | A `ready` or `started` progress event sets `serving`, so the grace becomes 0. |
| `UserStop`, `SettleFailed` | A `stopping` progress event (the user's stop) clears `serving`; a startup failure never set it. The graph owner is still unwinding. |
| `GraphStopped` | `startNativeProjectAttempt` sets `graphCleanupConfirmed` and calls `onGraphStopped`, which cancels the watch (`stopPoolWatch`) and makes a pending `onEnded` a no-op. |
| `Finish` | Lifecycle cleanup, `down.after` and `acknowledgeFinalization` settle; the finalizer cancels any watch. |
| `Observe` | `watchNativeStartPool` polls the pool record every second and sees the gone provider pid or the ended boot; the grace comes from `serving`. |
| `ExitOnLoss` | The `onEnded` callback in `startNativeProject` prints `nativeForegroundPoolEndMessage` (lost VM, exit 1, and what to run next; see [the recovery model](#advice-after-a-lost-foreground-vm)), finishes the startup observation, runs `beforeLostExit` and exits 1. |

The bound in code is about 1 s once ready and about 11 s while starting or
stopping; the test bound of 15 s is asserted to exceed
`NATIVE_START_POOL_CHECK_MS + NATIVE_START_POOL_GRACE_MS`. The model does not
cover the Rust graph owner's parent-exit cleanup (see the detached model) or the
later `hack down --recover`, which runs `runtime recover` first for an exited
provider (HACK-2579).

## Advice after a lost foreground VM

[`ForegroundLossRecovery.tla`](foreground-loss-recovery/ForegroundLossRecovery.tla)
checks that the commands a foreground `hack up` or `hack restart` names after
its VM is lost are all accepted when the user runs them in order, and that it
withholds a command only where none works (HACK-2096). The pool watch starts
right after `runtime up`, so the VM dies (`Die`) while `Preparing` (no service
requested yet: resolve, review, image builds and pulls, restore selection),
once services are `Requested` and before the graph is ready and mapped, at
`GraphReady` (ready and mapped; for a restart, its cleaned intent and operation
lock are still held), or once serving. Two steps then race to end the start:
the pool watch (`Watch`), or the start's own error path (`StartFails`: a
request, image preparation or the foreground unwind fails first, as it did on
a real VM within 0.13 to 1.6 s of the provider's death). `recorded` says
whether a run record exists while preparing: a resumed retained run or a
restart's old run has one, a fresh `up` has none. `leftover` is a recorded
run whose containers a lost VM brought back, stopped, because the guest
engine's removal by the previous `hack down` had not reached its disk
(real-VM row 8); with `StorageBarrier` (HACK-2719: a cleanup flushes the guest
disk before it records the removal) a lost VM brings nothing back. `ports` says
whether the project publishes a port, so its ready run holds bridge routes.
Command acceptance follows the code and depends on the stage, not on the
message: `hack down --recover` accepts a run lost while preparing (the stopped
retained run, or `not_started` for a fresh `up`); otherwise it starts the pool
and the runtime retires the run across the boot with data kept, once ready
always and lost in between only for a recorded run whose lost start the
runtime retires (`CrossBootStart`, HACK-2714). That start's receipt (`left`) is
`failed-retained` when the owner's own unwind ran, and stays `restoring` when the
owner died without it (killed, crashed, or taken down with the CLI); the runtime
admits both, since a restore's failure path changes only that phase. Both need the dead owner's relay
proved: by the run's routes, or without a published port by the relay's clean
exit (`RouteProof = "exit"`, HACK-2711), which needs a settled relay startup
(`settled`, HACK-2731; a start lost before ready needs it whatever its ports).
`Unsettled` lets a relay startup be left unsettled when the VM dies after
services were requested, and `LiveRelayAdvice` makes the message once ready
check it, as `graph foreground-owner`'s `cross_boot_relay` lets the CLI do.
`Stopping` (HACK-2746) is a Ctrl-C while serving: the owner's own stop runs
inside its enrolled relay cleanup and the receipt reads `cleanup-intent`. With
`StopRecovery = "cross-boot"` the runtime finishes that stop across the boot
when its persisted routes or a settled relay startup prove the dead relay owner
(`cross_boot_stop`), and `hack down --recover` starts the stopped pool for it;
with `StopAdvice` the message names the down only then. Out of scope: a stop
whose owner finished it (`stopped-data-retained`) ends with exit 130 and no
loss advice, and is not modelled.
It refuses brought-back containers it
does not remove. `hack up` refuses a pending restart and an unconfirmed
cleanup; `hack restart` refuses while its lock is held and a stopped run with
nothing pending.

![Foreground loss recovery state chart](../../../docs/diagrams/foreground-loss-recovery.png)
[SVG](../../../docs/diagrams/foreground-loss-recovery.svg) ·
[Source](../../../docs/diagrams/foreground-loss-recovery.mmd)

| Control | Result |
| --- | --- |
| `positive` | `NoRefusedAdvice`, `NoNeedlessWithholding`, `NoFalseLoss` and `NoMissedLoss` hold across 752 reachable states, with and without a published port, through a Ctrl-C stop lost at `cleanup-intent`, with a relay startup settled or not when the VM dies, whether a lost start's owner unwound or not, whichever of the watch and the start error ends the start, whether the record still says `running` or is stuck mid-stop when the VM dies, and when an ordinary failure on a live VM ends it. A recorded run lost after its services were requested is told `hack down --recover`, then `hack up`, when its relay startup settled; a run lost once ready is told the same unless it publishes no port and its relay startup had not settled (HACK-2731), where it is told no command. |
| `negative` | PR #1253 at `cd0ebff10`: the message names `hack restart` while an intent is pending and `hack down --recover` otherwise, at every stage; the lost start leaves the restart lock held; `hack down --recover` keeps the intent and the brought-back containers; a start error keeps its own text. `NoRefusedAdvice` fails. |
| `keep-intent` | Only `hack down --recover` keeps the cleaned intent: a lost restart is sent to `hack up`, which refuses the pending restart. |
| `leak-lock` | Only the lock stays held after the watch's exit: `hack down --recover` cannot retire the intent under it, and `hack up` refuses. |
| `intent-message` | Only the old intent rule, where it differs (once ready): a restart lost at `GraphReady` is told `hack down --recover`, then `hack restart`, which refuses once the down retired its intent. |
| `withhold-preparing` | PR #1253 at `a6c4cba`: no command before the graph was ready. A start lost while preparing is told nothing, though `hack down --recover` and `hack up` (or `hack up` alone) work: `NoNeedlessWithholding` fails. |
| `generic-error` | PR #1253 at `a8705a39` on a real VM: the start's error wins the race with its own text. Image preparation's "retry `hack up`" is refused by a pending restart or an unconfirmed cleanup. |
| `keep-leftover` | Real-VM row 8 before HACK-2719: no storage barrier, and `hack down --recover` does not remove the brought-back containers, so it cannot confirm the cleanup, and the named sequence stops there. |
| `pinned-relay` | HACK-2711 (the runtime before this fix): a run with no published port proves its dead owner's relay only by a published endpoint, which the owner's unwind removed. `hack down --recover` refuses (`relay_owner_refused`) once the run was requested: `NoRefusedAdvice` fails. |
| `live-relay` | #1273's message (HACK-2731): it checks relay settlement only for a start lost before ready. A run lost once ready with no published port and an unsettled relay startup is told `hack down --recover`, which the runtime refuses (`relay_owner_refused`: its no-route proof needs a settled relay): `NoRefusedAdvice` fails. |
| `no-cross-boot-stop` | HACK-2746 (real VM, 3 of 3): before the cross-boot recovery finished a stop interrupted at `cleanup-intent` (Ctrl-C, then the VM lost), the message once ready named `hack down --recover`, which kept `runtime_not_running`, and `hack up` refused. `NoRefusedAdvice` fails at `Stopping`. |
| `old-stop-advice` | HACK-2757 (review of #1290): the runtime that finishes the interrupted stop, with the message that names `hack down --recover` for every stop lost at `cleanup-intent`. A stop with no persisted route and an unsettled relay startup is told the down, which the recovery refuses: `NoRefusedAdvice` fails at `Stopping`. |
| `no-cross-boot` | HACK-2714 (the runtime before this fix): no cross-boot retirement of a start lost before ready, so a recorded run lost at `Requested` and told down, then up, is refused (`runtime_not_running`): `NoRefusedAdvice` fails. |
| `failed-only` | `01ab67fa` (review of #1273): the runtime admits only a `failed-retained` lost start. An owner that died mid-restore without its unwind leaves `restoring`, and the `hack down --recover` the message names is refused: `NoRefusedAdvice` fails. |
| `withhold-requested` | PR #1253's message on the fixed runtime: a recorded run lost at `Requested` is told no command, though `hack down --recover` and `hack up` now work: `NoNeedlessWithholding` fails. |
| `code-without-veto` | `38347515`: a lost-provider code alone counts as a lost VM. An ordinary failure on a healthy VM (the runtime also reports `process_identity_unavailable` there) gets lost-VM advice: `NoFalseLoss` fails. |
| `transitional-veto` | `c624229e`: only a `running` record's pid is read, and any record naming the boot vetoes the code. A provider that died with the record stuck in `quiescing` or `stopping` (a `runtime down` from another terminal, another project's idle stop) gets the start error's own text: `NoMissedLoss` fails. |
| `restart-recovers` | Reachability witness: `NoRestartRecovery` fails, so a lost restart is recovered by following its message. |

| Model action | Implementation boundary |
| --- | --- |
| `Init` (`recorded`) | `graph.onSelected(restore !== undefined)` in `startNativeProjectAttempt`, before `runtime up`. |
| `Request` | `graph.onRequested` where `servicesRequested` is set, just before the serve request. |
| `GraphReady` | `graph.onReady` in the serve `onReady` handler, after `ensureMapping` saved the run mapping (the runtime's `graph_foreground_ready` frame, or the started line of a started return). |
| `Serve` | The restart's `onReady` (`removeNativeRestartIntent`, lock release) runs inside the start's readiness work, before `ready` progress sets `serving`. |
| `Stop` | Ctrl-C to the foreground owner: its enrolled cleanup (`host_relay` `cleanup`) writes the pending relay cleanup marker and `relay-cleanup-bridges.json`, releases the run's slots, then the receipt's `cleanup-intent`. `graph foreground-owner` reports `cross_boot_stop` from those files (`dead_owner_cleanup::interrupted_stop`); `nativeCrossBootRecoverable` and `nativeReadyLossRetirable` read it. |
| `Die` | The provider VM dies; `leftover` only for a recorded run lost while preparing, and never once `cleanup_owned_fenced` runs `storage_barrier` before the receipt records the removal; `stale` when the record is stuck in a transitional phase that still names the boot. |
| `OrdinaryFail` | A start error on a healthy VM: the watched boot is still recorded with a live provider, so `classifyNativeLostProvider` returns nothing and the error keeps its own message, whatever code it carries. |
| `Watch` | `onEnded` in `startNativeProject`: `nativeForegroundPoolEndMessage(end, loss)`, then `beforeLostExit` (the restart passes `releaseLock`), then exit 1. |
| `StartFails` | The `catch` in `startNativeProject`: `lostVmFailure` asks `classifyNativeLostProvider` (the same pool reading as the watch, `nativePoolBootEnd`: a gone provider pid in any phase, or an ended boot; only a `running` record with a live pid vetoes a lost-provider code) and throws `NativeForegroundVmLostError` with the same stage message and a `(cause: …)` line; the restart's `finally` releases its lock. |
| `Step` (`down`) | `nativeProjectDown` with `recover`: on a stopped pool, `deadOwnerOfLiveRun` starts it for a ready run or a lost start (`CROSS_BOOT_START_PHASES`); the runtime's `recover-cleanup` admits a lost start (`unconfirmed_start`) and, with no route, the clean exit of the dead owner's relay (`select_predecessor`, `exited_predecessor`, `routeless_successor`). Brought-back containers (`lostContainerRemovals`) are removed by `graph cleanup` (`repair_lost_removals` under the retired owner's lock) before the stopped run is confirmed; after a stopped result, `retireCleanedNativeRestart` re-reads the intent and re-inspects the run (`stopped-data-retained`) under `withNativeRestartLock`, removes a `cleaned` intent of the same run, and prints `NATIVE_RECOVERED_RESTART_NOTE` (or one line for whatever it kept). |
| `Step` (`up`, `restart`) | `refusePendingFreshStart` and the unsafe-mapping refusal in native start; `withNativeRestartLock` and `activeReceipt` (`needs an active graph`) in restart. |

Bounds: one start, one loss, at most two user commands. Not modeled: the Rust
runtime's own recovery proofs (the model takes `RouteProof` and
`CrossBootStart` as given; the Rust unit tests check them), including that no
proof can be forged (the exit proof's binding to the dead process and boot, the
repair's exact ids), why a guest engine's
removal can be lost (the model only allows it), a fresh `up` lost at
`Requested` (no record, so no command is named), `up.after` commands that outlive the exit, a `hack restart` lost in its
preflight (before it saves its intent; the old run is still the live run, so
the code gives it the ready-stage message), and real VM timing. The
real-VM check is the gate for the runtime half.

Known runtime gap (real VM at `c624229e`, row 8): `RepairLeftover = TRUE`
holds only where the runtime can remove brought-back containers without the
run's foreground owner. A relay-enrolled receipt's cleanup goes through that
owner, and with it gone the runtime refuses (`graph_owner_recovery`); there is
no owner-less removal that keeps data yet. For such a run the model's
`keep-leftover` control is what happens: the named `hack down --recover`
refuses. The code says so (`NATIVE_LOST_REMOVAL_UNREPAIRABLE`) instead of
passing the raw refusal on; closing the gap needs runtime work (an owner-less
container removal under the dead-owner guard, or a removal made durable before
the receipt records it).

## Native pool stop under a live run

`native-pool-stop/PoolStop.tla` checks HACK-2456: a VM pool that stops (`runtime down --force`)
or dies (VM or provider crash, host reboot) while a project's graph is ready. It
models:

- the pool: running, stopped or crashed, with a boot counter;
- the run receipt: none, ready or retained, and the boot its containers belong to;
- the foreground owner (live or dead) and its publication.

The user commands are the ones the CLI names: `hack up`, `hack down` /
`hack down --recover` and `hack native recover`. Faults are bounded to three:
`runtime down` (plain or `--force`), a crash, an owner crash, and a boot by something
else (another project's `hack up`, or `runtime up` by hand). A live owner notices when
its guest is gone (the pool stopped, or a later boot replaced it) and exits without
retiring its publication.

Since HACK-2477 a plain `runtime down` refuses while the run is live (a ready receipt,
whatever its owner or boot) and changes nothing (`RuntimeDownRefused`). Only
`runtime down --force` (`RuntimeDownForce`) stops the pool under a live run, exactly as
every `runtime down` did before. The refusal is checked under the provider lease, which
graph starts take before they write a live receipt, so the check and the stop are one
step. `NoDownOverLiveRun` says a plain down never stopped the pool under a live run.
In code, opt-in Compose sleep phases (`sleep-intent`, `sleeping`, `wake-intent`) are
likewise treated as live runs by plain `runtime down` refusal (`Stop`) and by cross-boot
dead-owner recovery (`RecoverStopped`): same-boot `graph wake` refuses ended boots so
ended-boot sleeping receipts route through recovery, and cross-boot cleanup clears
prior-boot `sleep_pending`/`wake_pending` markers (admitted as monotonic cleanup progress
by `cleanup_enrollment::matches_cleanup_progress` so interrupted cross-boot recovery can
retry cleanly) before thawing/removing containers (because the prior boot's Docker engine
cannot deliver late pause/unpause requests after reboot). Those sleep phases are outside
the 210-state model and covered by `provider::graph::sleep::tests`,
`provider::graph::cleanup_enrollment::tests`, and `provider::graph::dead_owner_cleanup::tests`.

What this part of the model does and does not prove:

- `NoDownOverLiveRun` restates the `RuntimeDown` guard (`DownRefuses => ~LiveRun`).
  The `down-no-refusal` control shows that the guard is what keeps it, nothing more.
- Its freedom from races rests on the lease assumption above, which is stated here,
  not modeled: check and stop are one atomic step. In the code, a graph start holds
  the provider lease (`OwnedGuest`'s mutation lease) through receipt creation, and
  `down_observed` holds the provider lock from the check through the stop. The idle
  restart is modeled as two steps (`RestartCheck`, then `RestartStop`) because its second
  check exists to guard that gap.
- Every `runtime down` action is guarded by `pool = "running"`. A `crashed` pool
  (provider dead, record still `running`) and a stop stalled in `quiescing` have no
  down action here. The code matches that guard: it refuses only when the owner
  record says `running` and the recorded provider is alive, observed under the lease
  (`lifecycle.rs::refuses_live_runs`). A dead provider still gets
  `process_identity_unavailable` and a stalled quiesce resumes. The unit test
  `only_a_plain_down_of_a_really_running_pool_checks_the_live_runs` and the macOS
  fixture test `runtime_down_does_not_refuse_a_dead_provider_or_a_stalled_stop` pin
  this, not the model.

A second project in the same pool, native-authored (`TwoProjects`, HACK-2715, seen
on a real VM), has its own run (`nrun`: none, ready or removed), boot and owner. A
forced stop stops both. Before HACK-2715 neither came back: the Compose project's
recovery worked, but its next start was refused because graph admission refused the
native run's receipt of the boot that ended (`native_graph_receipt`), and the native
project's recovery accepted only its own boot and needed a running pool. The fix has
three parts, each a switch: admission counts an ended boot's native run by the
stopped containers it still has (`AdmitEndedBoot`), the native recovery accepts a run
of an ended boot of the pool (`NativeCrossBoot`), and the native `hack down
--recover` starts a stopped pool first (`NativeStartsPool`).

`CanComeUp` says this project can come up again by its own commands alone, whatever
the other project left in the pool: it is up, a step of its way up is enabled, or an
owner is still noticing its guest is gone. `NoDeadEnd` alone did not catch the real-VM
failure, because a retained run whose start is refused for good still counts as
settled down. `NativeCanComeUp` and `NativeRecovers` (`[]<>NativeSettled`) say the same
for the native project.

The review of HACK-2715 adds three things to the native run, each seen in the code or
on a real VM. A start writes its receipt `preparing` first, and a forced stop can
catch it there: its owner's start fails and exits (`NativeStartFails`). A
native-authored owner is a host process that keeps running after the pool stops
once its run is ready, so it never "notices" the stop on its own; `hack down` asks it
to stop. And a run may keep boot-bound state (`nbound`: persistent data, a live
source, a custom network or a managed environment), which no cleanup from an ended
boot admits: it is refused by name with its data kept (`NativeStranded`, an accepted
outcome of `NativeCanComeUp` and `NativeSettled`), and it must block no other project.
The fixes are switches: admission and recovery accept a start caught mid-way by the
end of its boot (`NativeMidStart`); the live owner's stop clears a run of an ended
boot (`OwnerStopsEndedBoot`); and `hack down` starts a stopped pool only when the
run's receipt shows its cleanup can proceed (`NativeChecksFirst`, invariant
`NoWastedPoolStart`). A native run of an ended boot is not live (`NativeLive`), so it
keeps no plain `runtime down` refused and no idle check failing. `NativeRuntimeUp`
fires only where a start on a stopped pool could go on: nothing of an earlier run is
left.

The second review round adds two switches, from the review and from a real-VM run at
`c1dfac73` where a native owner outlived `runtime down --force`.

- `OwnerStopFirst`. `NativeStranded` now needs an owner that is not live: a boot-bound
  run of an ended boot whose owner still runs with its publication is not an accepted
  outcome. `NativeStopEnded` is `hack down` with a live owner whose stop cannot clear
  the run: on a stopped pool for every run, elsewhere for a boot-bound one. The stop
  needs no pool; the owner's cleanup refuses without an effect and the owner exits
  keeping its publication as evidence. The same command then runs the dead-owner
  recovery (starting the pool only for a recoverable run) or names the refusal.
  `OwnerStopFirst = FALSE` is the order before: `hack down` refused a bound run before
  any stop on a pool it proved stopped, and for any other run started the pool and
  then sent the stop. On the VM that stop did not confirm and the run was left, so
  `up -d` was refused. Its cause there is not known, so the model lets that stop fail
  (`NativeStopAfterStartFails`, invariant `DownConfirms`).
- `OwnerWatchesPool`. A ready run's owner notices from the pool record that its boot
  ended and exits without a cleanup effect (`NativeOwnerNotices`; a crashed pool still
  records running, so it notices once `hack native recover` records it stopped), and
  `runtime down --force` waits for the owners of the runs it interrupted. The model
  takes that bounded wait as succeeding; an owner still running when it ends is named
  in the report and stopped by `hack down`, as after a crash. Invariant
  `NoOwnerLeftByForce` restates the forced stop's effect, as `NoDownOverLiveRun`
  restates the plain one's guard.
- `CrashSeen` (the Codex P2 on #1257). A provider that died under the pool leaves its
  record `running`. The native `hack down` now runs the existing `runtime recover`
  first (`NativeDownRecoversCrash`, HACK-2579), and an owner counts a recorded
  provider proven gone as the end of its boot. Invariant `NativeDownActs`: from every
  state the native project is not settled in, its own `hack down` acts (or its start
  or owner settles on its own), without `hack native recover` first.
- `ExitsAsCrash` (the real-VM regression at 3c88966f). A ready run's owner whose pool
  boot ended (it noticed, its stop found no engine, or `--force` waited for it) now
  ends as a crash would: its admission lock, live-stop record and settlement proof
  stay for the dead-owner recovery. At 3c88966f it returned normally and released the
  lock (`nowner = "gone"`), which no recovery selects, so `hack down`, `up -d` and
  `exec` refused for good. `HookExitsAsCrash` (review round 4) is the same for a
  project with lifecycle hooks (`nhooks`), whose owner ends through the hook path; it
  runs no down hook on the ended pool, and the recovery after Removed retires its host
  processes and hook journal as after any crash.

HACK-3007 (seen on a real VM): a native-authored `hack up` needed a pool that was
already running. On a stopped one, and in a home with no VM yet, it refused with
"Native runtime is not running" and named no command that starts it, while a
Compose-format project in the same home started the VM. Until then the model
counted a `runtime up` typed by hand as that step. `NativeUpStartsPool` is the
change: the start itself starts a pool that is not running (`NativeRuntimeUp`:
`runtime up`, which creates the VM when `boot = 0`), after the existing
`runtime recover` when the provider died (`NativeUpRecoversCrash`), and then starts
as on a running pool (`NativeStart`). These are separate requests in the CLI and
separate steps here, so a fault may stop the pool between them; the start then
refuses and the same command starts the pool again. Invariant `NativeUpActs`:
whenever nothing of the native project's run is left, its own `hack up` acts,
whatever the pool's state. The control `native-up-stopped-pool` keeps the first
boot of a home and refuses every later stopped or crashed pool. It cannot refuse
the first boot as the code before HACK-3007 did: that violation is in the initial
state, which the runner does not take as a witness. A `runtime up` that fails (the
host has too little free disk or memory, or the pool needs `hack native recover`)
is not a state here: the start refuses with nothing of the project started and the
pool as it was.

`NoDeadEnd` says that from every reachable state some named command can act, or
the owner is still noticing its guest is gone. `Recovers` (`[]<>Settled` under weak
fairness of the user commands) says the project keeps reaching up or down. Up means
ready in the current boot with a live owner; down means nothing running and no
publication left. `BootBoundUnreached` shows the boot bound (8) never limits a command.

| Control | Switches | Result |
| --- | --- | --- |
| `positive` | stopped-pool recovery and recovery from any earlier boot; something else may boot the pool; a fault may strike between a recovery's boot and its graph recovery | 210 states; `NoDeadEnd`, `CanComeUp`, `BootBoundUnreached`, `NoDownOverLiveRun` and `Recovers` hold |
| `two-projects` | `positive` plus the native-authored project, with every HACK-2715 part and its review fixes; the native run may start, be caught mid-start, and keep boot-bound state | 12290 states; `NoDeadEnd`, `CanComeUp`, `NativeCanComeUp`, `NoWastedPoolStart`, `DownConfirms`, `NoOwnerLeftByForce`, `NativeDownActs`, `NativeUpActs`, `BootBoundUnreached`, `NoDownOverLiveRun`, `Recovers` and `NativeRecovers` hold |
| `admission-ended-boot` | `two-projects`, but admission refuses the native run of an ended boot (`AdmitEndedBoot = FALSE`, `next` before HACK-2715) | `CanComeUp` fails: the native run (ready or mid-start) of an earlier boot, and the Compose start is refused |
| `native-same-boot` | `two-projects`, but the native recovery accepts only its own boot (`NativeCrossBoot = FALSE`) | `NativeCanComeUp` fails: pool running in a later boot, the native run left, `nowner = "dead"` |
| `native-stopped-pool` | `two-projects`, but the native `hack down` does not start a stopped pool (`NativeStartsPool = FALSE`) | `NativeCanComeUp` fails: pool stopped, the native run left |
| `native-mid-start` | `two-projects`, but admission and recovery refuse a start caught mid-way by the end of its boot (`NativeMidStart = FALSE`, the code before the review fix) | `CanComeUp` fails: `nrun = "preparing"` of an ended boot, dead owner, and every start is refused for good |
| `native-live-owner` | `two-projects`, but the live owner's stop is same-boot only (`OwnerStopsEndedBoot = FALSE` and `OwnerWatchesPool = FALSE`; seen on a real VM at the first HACK-2715 head) | `NativeCanComeUp` fails: pool running in a later boot, `nrun = "ready"`, `nowner = "live"`, and neither the stop nor the dead-owner recovery acts |
| `native-start-unchecked` | `two-projects`, but `hack down` starts a stopped pool without checking the receipt (`NativeChecksFirst = FALSE`) | `NoWastedPoolStart` fails: a boot-bound run, the pool started and then refused |
| `native-bound-owner` | `two-projects`, but `hack down` refuses a boot-bound run of an ended boot before its owner's stop on a stopped pool, and owners do not watch the pool (`OwnerStopFirst = FALSE`, `OwnerWatchesPool = FALSE`, the code at the first review-fix head) | `NativeCanComeUp` fails: pool stopped, `nrun = "ready"`, `nbound = TRUE`, `nowner = "live"`: the owner and its publication stay up |
| `native-stop-after-start` | the same switches; invariant `DownConfirms` | fails: `hack down` started the pool for the live owner's stop, the stop did not confirm, and the run is left (`nunconfirmed = TRUE`, `nowner = "dead"`, `nrun = "ready"`) |
| `force-leaves-owner` | `two-projects`, but owners do not watch the pool (`OwnerWatchesPool = FALSE`) | `NoOwnerLeftByForce` fails: pool stopped by `--force`, `nowner = "live"` |
| `hook-owner-exits-released` | `two-projects`, but a project with lifecycle hooks (`nhooks`) still returns through its hook path and releases its admission lock (`HookExitsAsCrash = FALSE`, c0e29741) | `NativeCanComeUp` fails: `nowner = "gone"`, `nrun = "ready"`, `nhooks = TRUE` |
| `owner-exits-released` | `two-projects`, but an owner whose pool boot ended returns normally and releases its admission lock (`ExitsAsCrash = FALSE`, 3c88966f) | `NativeCanComeUp` fails: `nowner = "gone"`, `nrun = "ready"`, and nothing recovers the run |
| `native-down-on-crash` | `two-projects`, but `hack down` does not recover a pool whose provider died, and owners do not see a dead provider (`CrashSeen = FALSE`) | `NativeDownActs` fails: `pool = "crashed"` with the native run left, and only `hack native recover` acts |
| `native-up-stopped-pool` | `two-projects`, but the native `hack up` does not start a stopped pool or recover a crashed one after the first boot (`NativeUpStartsPool = FALSE`, the code before HACK-3007 for a VM that exists) | `NativeUpActs` fails: pool stopped (or crashed) in boot 1, nothing of the native run left, and its `hack up` cannot act |
| `negative` | `next` before HACK-2456 | `NoDeadEnd` fails in an `OwnerCrash` or `OwnerNotices` state: stopped pool, ready run, dead owner, publication left |
| `by-hand` | `next`, counting an unnamed `runtime up` | fails in a `RuntimeUp` state with `boot = 3`, `runBoot = 1` |
| `strict` | stopped-pool recovery with the old predecessor-only rule, while something else boots the pool | fails in `RecoverStopped` (or `RuntimeUp`) with `boot = 3`, `runBoot = 1` |
| `crash-in-recovery` | the old predecessor-only rule; the pool stops between the recovery's boot and its graph recovery | fails in `RecoverStopped` with `boot = 3`, `runBoot = 1`, `recovering = TRUE` |
| `https` | recovery from any earlier boot with every fault, for a project with HTTPS routes (`Https`) | 608 states; all hold, including `NoArchiveOverListener` |
| `https-no-retire` | `https` controls: the shared HTTPS owner keeps running after its boot ended | fails in `RecoverRunning` (or `RecoverStopped`): pool running, `https = "live"` bound to the old boot, `fin = TRUE` |
| `https-archive` | the previous-boot archive cannot prove the owner quiescent | fails with `https = "records"`, `fin = TRUE`, pool running |
| `https-stopped` | `hack down --recover` does not start a stopped pool for a pending finalization | `NoDeadEnd` fails with a stopped pool, a retained run, pending finalization, retired HTTPS records, a free port and no publication. The final step is `TimeWaitEnds`, `ListenerExits`, `RuntimeDown`, `RuntimeDownForce` or `PoolRecover`. |
| `https-finish-bound` | `https`, but a completed recovery's archive may run only in the boot the recovery ran in (`FinishAnyBoot = FALSE`) | fails once that boot ends with the archive still owed: `https = "records"`, `fin = TRUE`, pool running |
| `reuse-no-check` | `https`, with the archive's port claim binding with address reuse but of the wildcard alone, without the exact claim of every local address (`ListenerCheck = FALSE`) | `NoArchiveOverListener` fails: the archive runs while another process listens on the port |
| `idle-restart` | `positive`, plus another project's `up` that stops the running pool to add its share when the pool is idle (`IdleRestart`, HACK-2535) | passes: `NoDeadEnd`, `Recovers` and `NoRestartOverLiveRun` (a run that became live before the stop is never stopped by it) |
| `down-no-refusal` | `positive`, but a plain `runtime down` stops the pool under a live run (`DownRefuses = FALSE`, `next` before HACK-2477) | `NoDownOverLiveRun` fails in a `RuntimeDown` state: pool stopped, run ready, `downOverLive = TRUE` |
| `idle-restart-one-check` | `idle-restart` without the second idle check right before the guest stops (`SecondCheck = FALSE`) | `NoRestartOverLiveRun` fails: a start that took no lease and turned live between the first check and the stop is stopped. In the code every start takes the lease the stop holds, so this shows what the second check guards on its own, not a race the code has |
| `delayed-reclaim` | `positive`, plus delayed post-down guest memory return with separated dispatch and guest completion (`DelayedReclaim`, `ReclaimRecheck`, `ReclaimFence`, PR #1378), and a start whose frontend runs before its receipt is written and first cancels a scheduled reclaim (`StartPhase`, `StartCancelsReclaim`, HACK-3457) | 922 states. `NoRestartOverLiveRun` also covers the idle stop after confirmed reclaim. Passes `NoDeadEnd`, `Recovers` and `NoReclaimOverLiveRun` (a delayed reclaim never executes over a live run, a start still in its frontend, or a later boot, even if the host worker times out or dies before guest completion). Failure assumption: a start already in its frontend when a reclaim is scheduled writes its receipt or ends before the 15 s debounce runs out (`ReclaimDispatch` guard `~(starting /\ reclaimSawStart)`); a longer frontend is not covered |
| `delayed-reclaim-no-recheck` | `delayed-reclaim` without the effect-boundary idle and boot recheck (`ReclaimRecheck = FALSE`) | `NoReclaimOverLiveRun` fails: a project that started during the 15 s debounce window has its shared file cache dropped and memory compacted underneath it |
| `delayed-reclaim-no-fence` | `delayed-reclaim` without the same-boot `dispatched` admission fence (`ReclaimFence = FALSE`) | `NoReclaimOverLiveRun` fails: a worker that times out or exits while kernel-blocked reclaim is in flight lets a new run enter on the same boot before the guest reclaim finishes |
| `delayed-reclaim-no-stop-cancel` | Disable start cancellation and check the later stop | `NoRestartOverLiveRun` fails when `IdleStop` stops the VM during a start before its receipt (`starting = TRUE`, `run = "none"`) |
| `delayed-reclaim-no-start-cancel` | `delayed-reclaim` without the start's cancel of a scheduled reclaim (`StartCancelsReclaim = FALSE`, `next` before HACK-3457) | `NoReclaimOverLiveRun` fails: a start that began while a reclaim was scheduled is not yet visible to the worker's idle recheck, and the reclaim is dispatched under it (`starting = TRUE`, `reclaim = "dispatched"`) |

`Recovers` also fails on `next` (TLC exit 13: the behavior stutters in the dead end).
That is checked by hand, because the runner's controls are invariant violations only.

`strict` and `crash-in-recovery` document the old rule: recovery of a dead owner's
ready run accepted only the immediate predecessor boot, because it needs that boot's
raw id to find its host-side relays, and `owner.json` keeps only the current and
previous ids. Each boot now first records the ids it supersedes in a bounded
boot history (`provider/boot_history.rs`, 16 boots, bound to the pool's owner
token), and `graph/boot_match.rs` selects the one earlier boot the run's receipt
names (relay cleanup marker, control root, or one-off job boot); zero or several
matches, or the current boot, refuse. The model does not bound the history: a run
whose boot was evicted after 16 later boots is refused with its data kept. Two paths
stay predecessor-only and are not modeled: a stopped-pool `graph recover-cleanup`
selection (`prepare`; boots in between may have restarted the run's containers),
and absent-publication cleanup after a host reboot.

| Model action | Implementation boundary |
| --- | --- |
| `RuntimeDown`, `RuntimeDownRefused` | `runtime down`: `provider/lifecycle.rs::down` with `LiveRuns::Refuse`, which calls `lifecycle/pool_users.rs::refuse_live_runs` (over `live_graph_runs`) under the provider lease, before the stop sample, any release or the guest stop, unless the pool is already stopped |
| `RuntimeDownForce` | `runtime down --force`: `provider/lifecycle.rs::down` with `LiveRuns::Interrupt`, which reports `interrupted_runs` (`lifecycle/pool_users.rs::live_graph_runs`) |
| `RecoverStopped` | `inspectOrStartStoppedPool` / `StoppedPoolStarted` in `native-project-down.ts`; `selectNativeStartupRecoveringStoppedPool` in `native-project-start.ts` |
| `RecoverRunning` | `resumeSelectedOwner` → `recover-cleanup` → `retire-recovered-publisher`; `CanRecover` without `Strict` is `graph/dead_owner_cleanup.rs` `recovery_selection` / `execute` with `graph/boot_match.rs` over `provider/boot_history.rs` |
| `Admits` (in `Start`) | `graph/admission.rs` `check_using` → `graph/native/runtime.rs` `reservations_using_except`; with `AdmitEndedBoot`, `ended_boot_reservations` counts each present stopped container of an ended boot's run (`journal::load_any_boot`) |
| `NativeRecover` | `native-authored-project-recovery.ts` `recover-live-owner` → `graph/native/foreground/recovery/cleanup.rs` `recover` → `runtime.rs` `cleanup_recovery`; with `NativeCrossBoot`, `journal::load_for_recovery` accepts an ended boot's graph2 run (`ended_boot_recoverable`), and `archive.rs` `load_inspection` inspects its removed receipt |
| `NativeRecoverStopped` | `native-authored-command.ts` `runRecovery` → `native-authored-stopped-pool.ts` `startStoppedPoolForAuthoredRecovery` |
| `NativeStopEnded` | `native-authored-command.ts` `runStop`: `nativeAuthoredStoppedPoolRun` checks the pool read-only, `stopNativeAuthoredProject` asks the live owner to stop with the pool left as it is, `native-authored-live-stop.ts` waits for the owner to exit (`NativeAuthoredStopOwnerExitedError`), then `runRecovery` starts the pool for a recoverable run (`startNativeRuntimeForAuthoredRecovery`) and recovers it, or the bound run is named; on a running pool a failed stop is named by `nativeAuthoredEndedBootRefusal` |
| `NativeDownRecoversCrash` | `native-authored-stopped-pool.ts` `nativeAuthoredStoppedPoolRun`: on `process-exited` it runs `recoverExitedNativeRuntime` (`runtime recover`) before the boot check, for plain `hack down` and `--recover` |
| `NativeOwnerNotices` | `graph/native/foreground.rs` `serve`: the ready owner reads the pool record about once a second (`journal::boot_of`, which also counts a recorded provider proven gone) and exits with `native_graph_pool_ended` after two readings of an ended boot; a start fails at its next check (`journal::running_boot`) |
| `RuntimeDownForce` (owners) | `provider/lifecycle.rs` `down`: after the stop and outside the lease, `settle_interrupted_owners` waits up to 10 s for each interrupted native owner (`foreground::owner_running`, the owner lock probe) and reports `interrupted_owners`; `main.rs` `interrupted_owners_note` names each run |
| `NativeStart`, `NativeStop`, `NativeRuntimeUp` | `serveNativeAuthoredProject` (refuses a stopped pool, `refuseStoppedNativeRuntime`), `stopNativeAuthoredProject`, `runtime up` |
| `Start` / `Stop` | ordinary `hack up` (fresh or retained) and `hack down` |
| `PoolRecover` | `hack native recover` (`lifecycle::recover`) |
| `OwnerRetire` | `native-https-owner-server.ts` pool-boot check (`native-https-pool-boot.ts`), which retires through `failOwner` and keeps the configuration and lease |
| `TimeWaitEnds`, `Listen`, `ListenerExits`, `PortClaimable` | the shared HTTPS port after the owner's Caddy stops: TIME_WAIT expires on its own, or another process listens and later stops. The archive claims the port through `https_recovery::port_absent`: with `ReuseBind` (HACK-2550) it binds with `SO_REUSEADDR` (never `SO_REUSEPORT`), so TIME_WAIT does not block it, and it binds the wildcard, the loopback and every interface address from `getifaddrs` exactly, so another listener on any of them refuses it; the addresses are listed again after binding and must match. Otherwise it falls back to the strict claim, which waits for TIME_WAIT to end |
| `RestartCheck`, `RestartStop`, `RestartRefused` | another project's `up` needs a share the running pool lacks (HACK-2535). `share_update::add_project_share_stopping_idle_pool` stops the pool through `lifecycle::stop_idle_pool`, which checks `pool_users::require_idle` under the provider lease and again right before `guest_stop`, and releases the host side (managed hostname authority, publishers) only after that second check; the lease is held from the first check to the stop, and graph starts take it before they write a live receipt. The model is deliberately more permissive: it lets a start turn live between the checks, so `idle-restart-one-check` shows what the second check guards on its own. The share is then added to the stopped pool and that `up` boots it (`RuntimeUp`) |
| `ReclaimAck`, `StartBegin`, `IdleStop` | `IdleStop::reserve` creates a handle before dispatch. A start can unlink it even during the RPC. Only a confirmed post-down reclaim with the handle still linked enters `waiting`. The timer has no fairness guarantee. `stop_idle_pool_if` rechecks the original boot and idleness under one lease through trim and stop. Elapsed time, filesystem errors and a busy start hold before dispatch are outside this model. |
| `ReclaimSchedule`, `ReclaimDispatch`, `ReclaimEffectFinish`, `ReclaimAck`, `ReclaimCancel`, `ReclaimClearEnded` | delayed post-down memory return (PR #1378). `OwnedGuest::drop` schedules `memory-return.json` (`phase = "scheduled"`, `lifecycle/memory_return.rs::schedule_if_idle`) under the provider lease when a cleanup connection leaves the pool idle and launches `--internal-memory-return-worker` in a session of its own, so a lost-frontend recovery's census of the scheduling owner's session does not wait on it (HACK-3452); read-only/cleanup connections (`enforce_budget == false`, including `hack down`'s final `graph inspect`) preserve the scheduled timer. After the 15 s debounce (extended on re-trigger), `execute_reclaim_if_idle` acquires the host provider lease non-blockingly, re-verifies owner/boot identity and live idleness (`pool_users::require_idle` + `image_build::require_no_active_build`), persists a durable boot-bound `phase = "dispatched"` fence BEFORE sending the guest RPC, and clears that fence ONLY after receiving the affirmative `memory-return-reclaimed-v1` reply (after `sync` + writable kernel knob) or after the VM boot ends (`finish_stopped`, `down_observed` on a stopped pool, or fresh boot). Work-admitting connections (`OwnedGuest::connect`, `running_start::resume_leased_inner`, `start_pool` reattach) call `require_settled_for_admission`, which cancels `scheduled` timers and fails closed (`memory_return_uncertain`) if a same-boot `dispatched` fence remains unsettled |
| `FinishCompleted` | the same archive after the recovery's boot ended (HACK-2550, z338, z282): `HttpsArchiveGuard` admits the completed intent from any boot, and `host_relay::inspect_cleanup_completed` with `bridges::cleanup::read_completed_recovery` admit its bridge selection by the run's own evidence; everything else is observed in the current boot |
| `Finalize` | the frontend finalization's `recoverNativeHttpsLease`: release through a live owner of this boot, or `runtime archive-previous-boot-shared-https` (`provider/shared_https_recovery.rs`), whose quiescence proof is `prove_quiescence` plus `await_owner_exit` |
| `RecoverStopped` (finalization) | `deadOwnerOfLiveRun` in `native-project-down.ts`: a retained stop with no owner and an interrupted frontend lifetime |

The model does not represent bridges. On a real VM, the run that recovery met had been
stopped in one boot and restored in a later one. The first boot's bridge sidecar was still in
its directory, two boots back. Recovery accepts a completed earlier generation with routes
from any boot but the live one, because what proves it complete does not depend on its boot.
That proof is the restore history's stopped receipt, plus every current route having
launched after it (`graph/bridges/cleanup.rs` `prior_generation`). An empty sidecar keeps
the previous boot.

The shared HTTPS owner (HACK-2456, seen on a real VM) is a host process bound to one
pool boot that holds the run's lease. `runtime down` does not stop it. Before this change it
kept running after its boot ended, its lease could not be released (release requires the
same boot), and the previous-boot archive could never succeed, because it required the
frontend and runtime executables to run nowhere while the CLI asking for it ran them. A
recovery then stopped the graph and retired the publication, failed at the lease, and
left a retained run that `up` refused and `down --recover` could not reach once the pool
stopped again. The three `https-*` controls each restore one of those parts. The model
abstracts the owner's 5-second boot check and the archive's 20-second wait for a retiring
owner as one `OwnerRetire` step; it does not represent several projects sharing one owner.

The CLI tests in `tests/native-project-down.test.ts`, `tests/native-project-start.test.ts`
and `tests/native-refusal-cli.test.ts` walk these transitions against a fake runtime.
`tests/native-https-owner.test.ts` runs the real owner process through its boot check;
`provider/shared_https_recovery/tests.rs` (macOS) runs the archive with the same bundle's
CLI and runtime processes present and with a live or retiring owner invocation.
The model does not represent concurrent starts of the same instance, the startup
marker, or image and admission work. A real VM must qualify `runtime up` booting a
stopped pool as it was recorded.

## Native run mapping release after the home is gone

`native-run-mapping-release/MappingRelease.tla` checks HACK-2524. A checkout's run mapping names the native home that owns its run. When that home is deleted, its records (the proof of a clean stop) go with it. The model covers the home at its recorded path (present, deleted, moved, or replaced by another identity), whether a process of the home is alive and whether it names the recorded path, and the mapping (held or released).

`NoStrandedMapping` says a held mapping whose home is gone, with no process of it alive, can always be released. `NeverReleaseLive` says no release happens while a process of the home that names the recorded path is alive.

| Control | Switches | Result |
| --- | --- | --- |
| `positive` | the gone-home release: the path no longer holds the home and the process scan finds no process naming it | 21 states; both invariants hold |
| `negative` | today: only the clean-stop release from the home's own records | `NoStrandedMapping` fails with a held mapping, a deleted, moved or replaced home, and no remaining processes |
| `path-only` | the gone-home release without the process scan | `NeverReleaseLive` fails: released while a process of the home lives |

| Model action | Implementation boundary |
| --- | --- |
| `CleanRelease` | `releaseNativeProjectRunForeignHome` (the home's frontend records show a completed lifetime) |
| `GoneHomeRelease` | the gone-home release in `native-project-run.ts`: the recorded path is absent, not a directory, or another identity, and the runtime's process scan finds no process naming the home |
| `StartMoved` | the residual: a moved home started from its new path has processes that do not name the recorded path, so a release then leaves that home's run without a checkout mapping (its data and its own recovery stay in that home) |

## Pool amd64 emulation

`pool-emulation/Emulation.tla` checks the Rosetta 2 translation intent of one shared
native VM pool. The positive control explores 13 states. A start that needs
translation records `Owner.amd64_emulation` before any provider effect; `machine
create` passes `--rosetta` exactly when it is recorded, and a stopped pool whose
stored setting lacks it is updated (`machine update --rosetta`). An interrupted update
is the absence of that step and is repeated by the next start. A foreign actor may
flip the stored setting while the pool is stopped. Each boot runs the stored setting;
the engine starts only when the stored setting, running configuration and guest
`binfmt_misc` registration all equal the recorded intent, otherwise the boot is
refused. An amd64 container needs the audited pool's intent, and a running pool
without translation refuses a request for it instead of changing intent.

Removing the boot audit must fail `NoUntranslatedAmd64` in one `StartAmd64` state
with `amd64 = TRUE`, `intent = TRUE`, `config = FALSE`, `registered = FALSE` and
`engine = TRUE`. Allowing a running pool to gain intent must fail
`EngineMatchesIntent` in one `RequestRunning` state with `phase = "running"`,
`intent = TRUE`, `config = FALSE` and `engine = TRUE`. Both controls require TLC
exit 12, the named invariant and final-state witness.

| Model action | Implementation boundary |
| --- | --- |
| `RecordIntent` | `provider/lifecycle.rs::enable_amd64_emulation` saves `Owner.amd64_emulation` before any provider command |
| `Create` / `Update` | `start_pool` adds `--rosetta` to `machine create`; `enable_amd64_emulation` runs `machine update --rosetta` when `config_audit::recorded_amd64_emulation` is false |
| `ForeignRecord` | A stopped machine changed outside Hack; `config_audit::verify_value` compares the stored `rosetta` setting with the owner |
| `Boot` / `StartEngine` / `RefuseBoot` | `audit_boot` (running config `resources.rosetta`), then `guest-translation.sh` in `finish_boot` before the engine starts |
| `RequestRunning` | `check_amd64_emulation_request` refuses `amd64_emulation_restart_required` |
| `StartAmd64` | `graph::admitted_architecture` (opted-in service and `OwnedGuest::amd64_emulation`), and `image_load::load_for` for amd64 archives |

The model omits image selection, the registry and Docker's own platform handling;
those are covered by `registry_image`, `image_ensure` and graph admission unit tests.
Actual Rosetta execution in the guest needs host evidence.

## Bridge slots across project runs

`bridge-slots/BridgeSlots.tla` checks how two project runs share one running pool's
application bridge slots (U13). The pool has `Capacity` slots and is never resized.
Each run asks for 1..`MaxNeed` slots for its routes and published ports. A start first
passes `Check`, the advisory read of the slot registry. Project source admission
makes this check before hooks and for targeted appends. A minimum request to
`runtime up` rechecks under the startup lease (`graph/bridges.rs` `require_free_slots`). Then it
takes `Reserve`, the graph-start reservation under the provider mutation lock
(`reserve_publications`), which takes every slot or none. A stopped or failed run
releases all its slots (`release_run`). Bounds: two runs, `Capacity` 4, `MaxNeed` 3.

The positive control explores 674 distinct states and checks `Safe`:

- `NothingHeldWithoutStart`: a run that is idle, checked, refused or failed holds no slot.
- `NoSteal`: no reservation takes a slot another run holds.
- `RunningHoldsNeed`: a running run holds exactly the slots it asked for.
- `LateFailureOnlyOnRace`: a start that passed the early check fails at reservation
  only when another run reserved slots after that check. The check is advisory: it is
  never wrong on its own, and the reservation stays the authority.

Controls, each required to fail in a `Reserve` state:

- `negative` (`EnforceFreeCheck = FALSE`, the check before U13 compared the request
  with the pool's total): `LateFailureOnlyOnRace`, with one run running, the other
  failed and neither raced.
- `partial` (`EnforceAtomic = FALSE`): `NothingHeldWithoutStart`, a failed run keeping
  the slots it got.
- `trust-check` (`EnforceReserveCheck = FALSE`): `NoSteal`.
- `both-running` checks `NeverBothRunning` and must fail: two projects do run together.

**Uncovered:** a retained run restoring its own slots (the `own_run` exemption is a Rust
regression, `bridges::tests::a_start_counts_only_the_slots_other_runs_hold`), dependency
sockets, the pool's initial sizing, crashes between steps (the bridge-batch model covers
one graph's batch and its crashes), and the live two-project run on a host VM.

## Native probe readiness

`probe-readiness/ProbeReadiness.tla` checks how the host reads one native HTTP probe
before a start counts its service ready (HACK-2440 c and d, HACK-2416). It models the
probe loop in `guest/http-probe.c`: the patient first attempt, failures counted only
after the first success or once the grace has passed, and the start interval. The app
is chosen at the start: `slow` (its first answer takes 1..`MaxCompile` ticks, and an
abandoned request restarts its compile), `refusing` (every request fails at once) or
`hanging` (accepts, never answers). It also models the host's reading in `assess`,
`observe_finding` and `observe_sample`. Faults are an exec that exits or never starts,
a probe that stops publishing, a frozen status dated in the future, and a missing or
torn read. Bounds, in ticks: grace 3, timeout 1, start interval 1 (2 with `Legacy`),
interval 2, two retries, `MaxCompile` 2, `Limit` 14 and a horizon of 15.

The positive control explores 175,757 distinct states to depth 52; `legacy` (the
steady cadence before the first success, as a probe launched with an earlier build's
arguments) explores 132,615. Both check:

- `NoFalseFailure`: an app that answers within its grace is never failed without a
  probe fault.
- `NoPrematureFailure`: without a probe fault, the host fails a start only once the
  probe itself has reached unhealthy, so its bounds never cut a working probe short.
- `BoundedStarting`: no reading says starting later than `Limit`, counted on the host.
- `NoReadyWithoutSuccess`, and `OneCompile`: inside the grace the probe never makes
  the app start its compile again.

Controls, each required to fail in the named state:

- `negative` (`Patient = FALSE`): `OneCompile` in a `Begin` state with `restarts = 1`.
- `no-host-bound` (`HostBound = FALSE`): `BoundedStarting` in an `Observe` state with
  `verdict = "starting"`, `skewed = TRUE` and `vt = 15`.
- `no-tolerance` (`Tolerate = FALSE`): `NoFalseFailure` in an `Observe` state with
  `verdict = "unhealthy"` and `app = "slow"`.
- `exhausts`: `NeverExhausted` in an `Expire` state with `health = "unhealthy"` and
  `failures = 2`. It shows the positive run reaches exhausted retries.
- `tight-bound` (`TightBound = TRUE`, a bound without the failed attempts after the
  grace): `NoPrematureFailure` in an `Observe` state with `verdict = "unhealthy"`.

| Model action | Implementation boundary |
| --- | --- |
| `ExecStart` | `start_probe` creates and starts the exec; the probe publishes sequence 0, health 2 |
| `Begin` / `Answer` / `Expire` | `request` with `attempt_timeout`, then `sample_health` and `publish` in `guest/http-probe.c` |
| `Observe` / `V` | `graph/probes.rs::observe_finding` and `observe_sample`, `HttpProbe::assess` and `starting_bound_ms` in `http_probe.rs` |
| `ExecExit` / `Wedge` / `Skew` | An exited exec, a probe that stops publishing, a guest clock ahead of the host's |

`graph/probes.rs` `the_probe_readiness_model_verdicts_match_observe_sample` walks each
branch of `V` through `observe_sample` with the model's constants (one tick = 1000 ms).
It fails if the code's bounds drift from the model. `http_probe.rs`
`inside_the_start_period_one_slow_first_answer_is_waited_for` runs the compiled probe
against a server that answers in 300 ms with a 40 ms timeout. The model assumes
`MaxCompile < Grace` (an app answering exactly at the end of its grace races the
attempt's own deadline) and an exec that starts within one tick of its recorded start.
It does not model HTTP parsing, several probes, the whole-graph deadline or arbitrary
engine scheduling delays.

## Retrying a failed start during cleanup

`native-failed-start-retry/FailedStartRetry.tla` starts after an ordinary native
Compose `up` meets a published owner. In `native-project-start.ts`, `Inspect`
recognizes a failed start only on a complete, matching receipt. The runtime
binds the failure to that attempt. The model groups `started-observed` with
the failure already recorded, `failed-retained` and `cleanup-intent` into
`cleaning`. Without that record a warming start stays outside the retry.
`Finish` separates stopping the services from retiring the publication.
In `preflightAfterFailedStart`, `Check` reads the retained mapping,
`Preflight` reads eligibility under the existing runtime rules, and `Verify`
reads the mapping again. A selection still requires the normal graph checks
and admission before starting. Cancellation or a replacement can intervene
between reads.

TLC explores 115 states for one previous owner, one caller, at most one
replacement and two retry reads. The `negative` control skips the last mapping
check and violates `FreshSelection`. The `stale` control returns the original
refusal without a fresh read and violates `NoStaleRefusal`. The `selected`
control reaches a successful selection on the second read after the first
still saw the previous owner. The model assumes the runtime can distinguish
a retired owner. Cancellation also represents
expiry. It does not model elapsed time, an ABA change of the mapping, failures
inside the runtime, or changes after selection. The immediate retry cases in
`tests/native-project-start.test.ts` check the CLI boundary.

## Stopped retained-pool startup

`native-startup-owner/Owner.tla` checks project ownership after a foreground
Compose startup fails (HACK-1917) and when native `hack up` returns. The positive
control explores 1720 states; `wait` (`WaitForReady = TRUE`, `hack up --wait`)
explores 806. The graph reaches `started` (every container started, goals possibly
unmet) before `ready`. In both modes the run mapping is published at started,
after the authoritative inspection; only the return moves to ready under `--wait`. A failure before
that lets the graph owner's retaining cleanup either complete or be refused; the
frontend then makes one read-only inspection that authenticates the exact receipt
or is refused. `NoUnownedResources` requires resources that outlive the frontend
under an authenticated receipt to have a published mapping; the `negative` control
(no recording on failure) violates it with an unowned started graph.
`NoUnprovenOwner` allows only the started inspection or an authenticated receipt
to publish. The `refused-inspection` control violates `NoUnrecordedRefusal` to
keep the remaining gap explicit: when inspection itself is refused, nothing can be
authenticated and only the runtime journal retains the graph. The model does not
cover crashes between finalization registration and mapping publication,
concurrent starts, or the later dead-owner recovery, which other models and
runtime tests own.

HACK-1940 extends this same owner model with launcher notification, acceptance,
owner acknowledgement, return and channel loss. `NoPrematureReturn` requires
started (ready under `--wait`), the saved mapping, committed down-hook bookkeeping
and acceptance before detached success; `NoReturnWithoutMapping` refuses any
launcher release before the mapping is saved; `NoLostHandoff` prevents a lost
pre-acceptance launcher from being handed off later. The `detached-before-started`
control bypasses the release gates and returns before every container started;
`detached-before-ready-wait` does the same under `--wait`. The `mapping-after-line`
control lets `Notify` precede `PublishMapping` (a start killed after its closing
line would leave no mapping for `down`) and violates `NoReturnWithoutMapping`;
`mapping-after-line-wait` does the same under `--wait`.
`Bookkeep` separates the started point from successful journal completion and its
cancellation fence. The `detached-before-bookkeeping` control keeps the started
gate but removes the journal guard, allowing false success while `bookkept = FALSE`.
The delayed, failed and canceled journal regressions in `native-project-start.test.ts`
map that boundary to `stop.owe` before the launcher release. The synthetic
`native-detached-up.test.ts` process fixtures cover post-launcher control,
pre-acceptance launcher death, timeout and child failure. They do not execute
real hooks or a VM.
A `down` between started and ready only queues a stop (`DownRequest`), even
during a publication; the owner accepts it at its next cancellation check,
between passes of its start loop (`AcceptStop`), which aborts its wait. The
frontend cancels separately (`FrontendCancel`, its own `controller.abort()` when
the stop reaches it or the user interrupts), and only that ends its
`PublishMapping`, `Bookkeep` and `Notify`. `DownStop` needs both.
`DownCancelsWait` requires no owner left waiting and no `Ready` after acceptance,
`StoppedOwnerNotWaiting` requires every stop to go through acceptance,
`StoppedFrontendCancelled` requires no live frontend after a stop, and
`DownHooksOnce` requires `down.before` to run once for committed debt. The
`down-leaves-owner-waiting` control drops the cancel at `AcceptStop`;
`stop-without-accept` lets a queued stop take effect without the owner's check;
`stop-before-frontend-cancel` lets the stop finish while the frontend is still
live and violates `StoppedFrontendCancelled`. One service's publication under the
lease is a two-step commit (`BeginPublish`, then `CommitPublish` or
`WithdrawPublish`), and `AcceptStop` waits for it to settle:
`NoHalfPublicationAfterStop` requires that after a stop no service is published
but unrecorded or recorded but unpublished. The `stop-mid-publication` control
lets the owner accept half-way and violates it with a staged, unrecorded route. These are safety invariants,
not liveness: the runner checks invariants only, and the property is the state
right after acceptance. See `native-startup-owner/COVERAGE.md` for the source
mapping (`onStarted`, `onReady`, the detached handshake and `down`) and the
state chart.

The existing `native-frontend-recovery` model also distinguishes launcher loss
from retained owner death. `TryLauncherRecovery` abstracts recovery admission:
with a live exact frontend it must refuse, even when its launcher is gone. The
positive now explores 1752 states. `live-launcher-recovery` disables this guard
and fails `NoLiveLauncherRecovery`; `live-launcher-refusal-reachable` proves the
refusal is reachable. Original publication, crash, binding and lease transitions
remain unchanged. The model bounds two recovery candidates and does not model
OS IPC delivery, process incarnation probing or real resource cleanup.

## Interrupted native restart intent

`native-restart-intent/RestartIntent.tla` checks that an interrupted
`hack restart` never leaves a pending restart that `hack up` and `hack restart`
both refuse (HACK-1953). The positive control explores 40 states with one
Ctrl-C, one frontend crash and two restart attempts. A restart saves a
`prepared` intent for the exact old run, asks the old foreground owner to stop,
and marks the intent `cleaned` only after the stop is confirmed. The old owner
can stop on that request or on its own Ctrl-C. `up` refuses while an intent is
pending. `NoRecoveryLoop` requires `up` or `restart` to accept every quiet state
in which the old owner has stopped. `InterruptLeavesNoIntent` requires the first
Ctrl-C to end with no pending restart. `NoFreshFallback` and
`NoReplacementOverLiveOwner` keep the exact selection and the stop ordering.

Three negative controls remove one mechanism each. In `negative`, the stop
request shares the terminal's process group, so the Ctrl-C ends it and leaves the
intent (`Interrupt`). In `no-resume`, a prepared intent requires an active graph,
so a crashed frontend after the old owner stopped itself leaves a loop (`Crash`
or `OwnerStops`). `shared-group-loop` has neither mechanism and reproduces the
v5.0.0-next.12 loop. Preflight review, hooks, finalization records and the
restart lock are abstracted. The model does not cover a stale restart lock left
by a crashed frontend, which still refuses until it is inspected.

`stopped-pool-startup/Resume.tla` checks one explicit startup from shape-valid
stopped owner/retained receipt evidence. The positive control explores 71 states.
Offline preflight records owner and receipt generations without granting graph
authority. Either generation, or the retired-publication evidence, can change
before the provider mutation lease. The boot effect requires revalidated exact
selection and retirement under that lease. Cancellation observed before a new
effect refuses it; a successful reply still requires fresh live resource and
restore-selection proof before graph authority. Timeout/lost reply consumes the
one attempt and cannot cause automatic replay. `booted` means a confirmed reply;
its false value after timeout does not mean the VM remained stopped.

Removing the selection guard must fail `NoSubstitutedBoot` in one `Boot` state
with `attempts = 1`, `bootSelectionMatched = FALSE`, both selected generations
equal to 1, and `locked = TRUE`. Removing the no-replay guard must fail
`NoUncertainReplay` in one `Retry` state with `attempts = 2`, `uncertain = TRUE`,
`bootSelectionMatched = TRUE`, `authority = FALSE` and `locked = TRUE`. Both
controls require TLC exit 12, the named invariant and final-state witness. Parser
errors or other nonzero exits do not qualify.

| Model action | Implementation boundary |
| --- | --- |
| `Preflight` | `provider/graph/retained_startup.rs::preflight` / `Guard::acquire` and `src/backends/native-project-retained-startup.ts`; exact durable Owner/Receipt digest and retired publication, explicitly `live_resources_verified = false` |
| `SubstituteOwner` / `SubstituteReceipt` / `LoseRetirement` | Changes between offline preflight and runtime-up; `Guard::verify` rechecks full evidence rather than trusting the response |
| `AcquireLease` / `Boot` | `provider/lifecycle.rs::up_with_retained_project_share` / `up_selected`; paired expected run/selection flags, provider mutation lease and retained guard verification before writes and immediately before `begin_boot`/start |
| `Cancel` / `RefuseCancelled` / `Timeout` | Startup's abort checks and single guarded runtime-up invocation in `src/backends/native-project-start.ts`; `native-runtime-client.ts` refuses an already-aborted spawn and reaps only its own child on active abort, returning an uncertain outcome without replay |
| `InspectLive` / `GrantGraph` | Post-boot `confirmedNativeRetainedGraph`, then `provider/graph/foreground.rs::restore_selection` and `provider/graph/restore.rs` generation verification before a fresh graph owner restores data |

Rust paths above are relative to `packages/runtime-core/src/`. Owner and receipt
each have two abstract versions and may be substituted once; these are pre-boot
inputs, not the owner bytes written by a successful boot. Relevant cooperating
mutations are excluded while the lease and retired-publication guard are held.
The model treats final revalidation plus boot effect as atomic: this requires the
implementation's guards across that boundary and does not prove filesystem race
resistance. Offline shape checks are assumed, and live proof is a trusted oracle
that includes the later restore-selection guard. Source/env/profile/AWS and disk
validation, actual lock/process identity, hashing, cancellation delivery, durable
writes, partial boot cleanup, multiple clients, later explicit user recovery,
volume integrity and live application behavior remain separate tests. `Cancel`
represents an observed abort check, not arbitrary OS signal delivery; cancellation
does not reverse an already-admitted boot. There is no fairness or eventual-start
claim, and a model pass is not native startup qualification.

## Pool start admission

`pool-start-admission/PoolStart.tla` checks the host admission of one `runtime up`
of a pool that is not running. A Development start takes one sample before the
startup lease and one under it, at least the admission window after the first, or
at least the window after a recorded earlier sample of the same home; a Research
start keeps three samples before the lease. The positive control explores
220,686 states for both profiles, with the provider and engine trees rechecked and
the root files proven under the lease: a start without an early root files proof,
such as the first boot of a new home.
The clock, a host that fails and passes again once, the swapout count, another
lease holder that may record a host sample, a concurrent start, a changed tree or
root file, a squatted HOME alias and a crash interleave with every step. See its
[coverage](pool-start-admission/COVERAGE.md) and
[statechart](../../../docs/pool-start-admission-statechart.md).

A VM starts only on the qualifying samples of its profile, each taken on a
passing host (`SamplesTakenOnPassingHost`), with one unbroken swapout count from
the first sample to the pre-boot check, and the pre-boot check compares against
the last qualifying sample. The pre-boot observation is recorded apart from the
samples: it was taken on a passing host (`BootSampleOnPassingHost`) and showed
the count it was compared against (`BootSampleMatchesBaseline`). No VM starts from a provider or
engine tree that changed after its content proof (`NoStartFromChangedTree`). A
refusal, a crash or a pool that a concurrent start already booted leaves no VM
started and the lease returned. The `root-before-lease` control (277,194 states)
checks the same invariants for the other path of the implementation, a cleanly
stopped pool's start, in which the root files are proven before the lease and
rechecked under it.

Twelve controls remove one mechanism each and must fail the named invariant: the
second sample before the lease (`negative`, `SecondSampleUnderLease`), no window
(`window-not-enforced`), no swapout comparison at the second sample
(`unchained-recheck`) or at the pre-boot check (`unchained-boot`), two Research
samples (`research-two-samples`), no root files recheck after a proof before the
lease (`root-unchecked`), no tree recheck under the lease (`changed-tree-start`,
`NoStartFromChangedTree`), no predicate check of the first sample
(`first-sample-unchecked`), of Development's sample under the lease
(`second-sample-unchecked`) or of Research's later samples
(`research-sample-unchecked`), and a pre-boot check that admits without its
predicate check (`boot-host-unchecked`) or without its swapout comparison
(`boot-swapouts-unchecked`). Three more show that a Development start, a Research
start and a start after an alias rewrite are reachable.

Three reachability controls state what the observations do not see:
`development-dip-start-reachable` and `research-dip-start-reachable` require a
start that is admitted although the host failed at some moment between two of its
accepted samples, and `boot-dip-start-reachable` one admitted although the host
failed between its last sample and the pre-boot observation. Nothing reads the
host between observations except the cumulative swapout count, so such a dip
passes; with two Development samples instead of seven it has fewer samples to
miss. The model shows that the gap exists, not how wide it is.

A home's record of an earlier passing sample (`admission/opening.rs`) may replace
the wait between a Development start's two samples, never a sample. A start that
skipped the wait had a record from this OS boot, at least one window and at most
one bound old, whose swapout count equals its sample's under the lease
(`ReusedRecordSameBoot`, `WindowRespected`, `ReusedRecordWithinBound`,
`ReusedRecordSameSwapouts`); every record written came from a passing host
(`RecordsFromPassingSamples`); Research reuses nothing (`ResearchNeverReuses`).
Five more controls remove one of these each: `reuse-other-boot`,
`reuse-too-young`, `reuse-too-old`, `reuse-changed-count` and `record-unchecked`.
Three reachability controls require a start on a reused record
(`reuse-start-reachable`), a start that found an unusable record and waited out
its own window (`reuse-miss-start-reachable`), and the weakening of reuse: a host
that failed and passed again between the recorded sample and the sample under the
lease is admitted (`reuse-dip-start-reachable`). The record's file checks, its
parsing and its clock are not modelled; their tests are in
`provider/admission/opening/tests.rs`.

The provider and engine trees are proven by content before the lease, inside the
admission window, and rechecked first under it (`lifecycle/leased_trees.rs`): a
tree whose metadata digest and content anchor equal its proof's keeps the proof,
any other tree is proven by content again, and a changed tree refuses the start.
`changed-tree-start` is the start without that recheck: a tree that changes
between its proof and the lease is booted once, and only the next command's
witness check refuses it. The model keeps one bit for the trees, so the metadata
comparison and the second proof are one guard in it. A cleanly stopped pool's
root files are held to the same rule (`lifecycle/rootfs_proof.rs`): proven in the
window, rechecked as the step after the tree recheck and compared once more where
their digest is used, with one bit and one recheck action in the model. A sample is one atomic
observation, pressure that comes and goes between samples is invisible, tree and
root changes are assumed absent while the lease is held, and nothing after
`machine start` is modelled. There is no fairness or eventual-start claim, and a
model pass is not a measured boot.

## Retained-data handoff across plan changes

`native-plan-reconcile/Reconcile.tla` checks how a stopped native graph hands its
named data to the next admission after a Compose edit. Two interchangeable
instances (checked up to permutation), two logical volume keys and three volume
identities explore 747,656 distinct states. Every admission recreates compute from
the current plan, so command, image and environment edits are abstracted; the model
varies only the declared volume set. A declared key that the run already records is
reattached; a newly declared key gets an exclusively created volume; recorded data
the plan no longer declares stays recorded and unmounted until explicit removal.

| Model action | Implementation boundary |
| --- | --- |
| `Edit` | Compose edit between ups; a new review and normalized identity |
| `Select` | `provider/graph/foreground.rs::restore_selection` generation over the receipt and observed volume identities |
| `Replace` / `Substitute` | Volume replaced between selection and admission, or a foreign-labeled volume under a recorded name |
| `Admit` | `provider/graph/restore.rs::restore_inputs`: `plan_reconcile::Verified::verify_fresh` generation recheck and label/presence checks under the provider lease |
| `CreateDeclared` | `plan_reconcile::Verified::project` fresh `reserved` names, then `Session::create_resources` exclusive create |
| `Start` / `Stop` / `RemoveData` | Container creation with projected mounts; ordinary stop keeps volumes; `down --remove-data` deletes recorded volumes |

The `negative` control adopts any live volume with a declared key and must fail
`NoForeignAttach` in a `Start` state with `foreignAttach = TRUE`. The `replacement`
control skips the generation recheck and must fail `AttachSelected` with
`unrecordedAttach = TRUE`. The `drop-orphans` control forgets undeclared retained
data and must fail `RetainedDataRecorded` with `lostData = TRUE`.

Assumptions: admission through startup holds the provider mutation lease, so no
replacement happens inside it. A replacement with copied ownership labels before
selection is indistinguishable from the recorded volume by name and labels, as in
the implementation; the generation fence protects only the selection-to-admission
window. Dependency caches are checked by the next model; live source and
source-device rebinding keep their own proofs and are outside this model. It does
not prove engine mount behavior, crash durability of the receipt, image resolution
or application data contents.

## Dependency caches across plan changes

`native-cache-reconcile/CacheReconcile.tla` checks which volume backs a dependency
cache key when a stopped graph is reconciled after a Compose edit. A cache is a
volume named by an identity of its inputs; run-owned data uses the run's own names.
Edits change the cache's own inputs (initializer definition, declaration, image,
lockfiles, and every service mount of the cache volume), anything else in the
Compose file, whether a non-initializer service mounts the cache read-write, or
whether the key is declared as a cache. Such a writable consumer can change the
contents with inputs the identity does not hash, so its cache is scoped to this
checkout or branch instance; another instance with its own writable consumer may
write into the caches it selects (`ForeignWrite`). Two values for each explore
2,208 distinct states.

| Model action | Implementation boundary |
| --- | --- |
| `EditInputs` / `EditOther` / `EditConsumer` / `EditDeclaration` | Compose or lockfile edit between ups; `dependency_cache::resolve_with_legacy` computes the current identity and `instance_scoped_volumes` the scope |
| `ForeignWrite` | A linked worktree or branch instance whose writable consumer changes the cache it mounts |
| `UpCache` | `plan_reconcile::prepare` refuses run data declared as a cache; `Verified::project` keeps a cache of the same identity or selects the new identity's cache, then `Session::create_resources` adopts it by labels or creates it |
| `UpData` | A key that is no longer a cache gets a fresh run-owned volume; the cache reference is released, never deleted |
| `Stop` | Ctrl-C or `down` keeps every recorded volume |

The `negative` control binds the whole Compose document into the identity (the
earlier formula) and must fail `UnrelatedEditKeepsCache` in an `UpCache` state with
`needlessRebuild = TRUE`. The `stale` control reattaches the recorded cache whatever
its identity and must fail `CacheMatchesInputs` with `staleMounted = TRUE`. The
`data-as-cache` control mounts retained run data newly declared as a cache and must
fail `NoDataAsCache` with `dataMounted = TRUE`. The `poison` control keeps caches
with a writable consumer shared across instances and must fail `NoForeignWrites`
with `foreignMounted = TRUE`.

Assumptions: identities are exact (no collisions), the initializer populates a newly
selected cache before dependents start, read-only consumers and initializers only
produce what the identity describes, and admission holds the provider lease. Within
one instance the same author controls every input, so writes there are trusted. The
compatibility path that keeps a receipt recorded under the earlier identity while
its inputs still match (never for a writable consumer) is covered by
`plan_reconcile.rs` tests, not this model. It does not prove initializer
idempotence, cache content, capacity limits or cache-wide collection.

## Graph admission

`graph-admission/Admission.tla` checks the smallest admission race: two clients
competing for one capacity unit. The positive configuration requires the lock
across capacity observation and reservation; the negative configuration removes it.
The positive run must explore all five expected distinct states. The negative run
must produce TLC's invariant-violation exit code, name the `Capacity` invariant and
show both clients occupying the unit. A syntax error, crash, timeout, wrong invariant
or arbitrary nonzero exit is not a successful negative control.

| Model element | Implementation boundary |
| --- | --- |
| `Check` | `provider/graph/admission.rs::check`, under the `OwnedGuest` provider lock |
| `Reserve` | durable preparing receipt and container allocation in graph run/restore |
| `used` | other graphs' retained compute reservations, including exited containers |
| `Retire` | ownership-verified graph cleanup completes before capacity is available |
| `owner` | provider mutation lease held through observation and allocation |
| `Capacity` | combined reservations cannot exceed the admitted capacity |

Paths above are relative to `packages/runtime-core/src/`. The abstraction represents
one capacity dimension; Rust regression tests cover actual CPU, memory and service
limits. It omits crashes, source-job coexistence, engine failures, route lifetime,
filesystem persistence and scheduling fairness. Passing it does not prove those
properties or that all callers hold the lock correctly. Keep the live two-graph
and over-budget controls and ordinary Rust tests as implementation evidence.

When changing admission semantics, review the model and mapping, rerun both controls,
and update expected exploration bounds only with an explanation. Preserve useful
counterexamples as ordinary regression tests. Add recovery and idle/wake models when
their state machines and concrete invariants are defined; do not expand this small
model merely to represent unrelated product behavior.

## Balloon reuse accounting

`balloon-reuse/BalloonReuse.tla` models one guest mapping's unmap, discard,
reuse-accounting restoration, remap, and terminal failure transitions. The positive
model explores seven states. Its invariant requires mapped guest memory to be
outside the host's reusable/discounted accounting state. The negative control omits
reuse accounting and must fail `MappedMemoryAccounted` with both `phase = "mapped"`
and `reusable = TRUE` in the same remap step. Fields appearing in different trace
states, another invariant, or a tool failure do not qualify the negative control.

| Model action | Provider boundary |
| --- | --- |
| `Unmap` | Successful `hv_vm_unmap` in libkrun `balloon_reclaim_range` |
| `Discard` | `MADV_FREE_REUSABLE`; both success and failure are represented |
| `Reuse` | Experimental correction: successful `MADV_FREE_REUSE` before remapping |
| `ReuseFailure` | Refuse a live mapping and stop on failed reuse accounting |
| `Remap` / `RemapFailure` | Successful `hv_vm_map`, or existing fatal remap failure |
| `Stop` | Abstract terminal shutdown of this mapping's owning process |

This is the intended contract for the **experimental correction**, not a claim that
Hack's currently pinned provider implements it. The pinned libkrun commit
`5de9ab51c1bb166af2324de3c9413d00022eb178` omits reuse advice in
`src/hvf/src/lib.rs::balloon_remap_if_reclaimed`. The native accounting control and
initial matched guest results are recorded in the
provider investigation (local `_docs/docs/plans/v5/balloon-guarded-pair-20260916.md`).

The model abstracts the serialized reclaim-map lock and one mapping. It omits PFN
sorting, overlapping ranges, mapping geometry, multiple vCPUs, real kernel return
codes, physical residency, persistent data, performance and process restart. A
passing model cannot replace native accounting, mapping-boundary or guest readback
tests, and must not turn an apparent footprint reduction into a RAM-savings claim.

## Restore history retention

`restore-history/RestoreHistory.tla` models publication of a bounded history window,
legacy retirement, process crashes and repeated capture/restore. Capacity 2 and
limit 6 explore 27 states, including more restores than history slots. The negative
control retires legacy history during preparation; it must violate
`HistoryPreserved` in a single `Prepare` state with both legacy and committed
manifest empty. The verifier rejects unrelated failures or split-state evidence.

| Model action/state | Implementation boundary |
| --- | --- |
| `Prepare` / `pending` | Deterministic replacement from committed history and the current receipt |
| `Publish` / `manifest` | Synced atomic `restore-history.json` publication |
| `Retire` / `legacy` | Witness-checked removal of legacy diagnostic files after publication |
| `Crash` | Pending-prefix recovery or resumption after a published manifest |
| `Restore` / `current` | Graph execution continues using current state, never a historical receipt |
| `HistoryPreserved` | The last committed bounded window remains available across transitions |

Implementation: `provider/graph/restore_history.rs`, relative to
`packages/runtime-core/src/`. Process-kill tests at pre-publication, publication
and retirement boundaries exercise the model's ordering; partial-prefix, foreign
content, symlink/hardlink and byte-budget tests cover filesystem details omitted
by the abstraction. The model does not prove fsync semantics, hash collision
resistance, malicious same-user races, byte limits, eventual progress under
unlimited crashes, engine behavior or persistent-volume correctness. Live migration
and repeated data readbacks remain separate acceptance gates.

## Organization and recovered runtime models

Each topic directory owns its source modules and finite `positive.cfg` /
`negative.cfg` controls. Broken modules are intentional negative controls, never
implementation alternatives. This follows the topic/module/config organization of
[the official TLA+ examples](https://github.com/tlaplus/Examples); the directory
name `tests/models/tla` is Hack's convention. Reusable authoring and artifact
handling instructions live in the repository's `hack-repo-tla` skill.

The runner copies sources to temporary scratch space before invoking TLC, then
removes sources and generated state on success or failure. Private originals and
review snapshots in `.hack-local` are historical evidence, not canonical sources.
Generated trace-validation wrappers were not promoted: the core models below do
not claim trace replay coverage. The three earlier model families above already
have canonical copies and were not duplicated.

| Topic | Positive distinct states | Contract and negative control | Implementation boundary under `packages/runtime-core/src/provider/` |
| --- | ---: | --- | --- |
| authority-snapshot | 11 | Deliver to the observed reservation or fail; reusing the frontend delivers generation 2 after observing 1 | `hostname_authority.rs`, `hostname_authority/managed.rs` routing ownership |
| authority-lifetime | 9 | Authority cannot outlive completed runtime shutdown; removing the startup lease permits a late bind | `hostname_authority.rs` startup lock and shutdown |
| publication-journal | 50 | Recovery cannot adopt a live writer's pending entry; unsafe recovery violates that condition | `publication.rs` journal recovery |
| publication | 16 | A live native publication retains its intent, directory and guest; early retirement breaks ownership | `publication.rs`, `publication_stage.rs` |
| bridge-batch | 14674 | One provider lease starts a batch of route and port bridges and a cleanup releases them: no relay without its durable intent, no listener launched without its own fence admitting the reserved, healthy target, no relay stopped under a live listener, a finished release leaves nothing, `ready` means everything is published. Negative controls: relays before intent (`negative`), child without fence (`child-fence`), relays stopped before listeners (`release-order`); reachability of ready, release, release after ready and a mid-batch stale stop. See [COVERAGE.md](bridge-batch/COVERAGE.md) | `graph/bridges.rs` (`reserve_publications`, `start_selected`, `publish_bridge`, `release_selected`), `graph/relay.rs`, `publication.rs`, `graph/foreground/publishers.rs` |
| bridge-slots | 674 | Two project runs share one running pool's bridge slots: a refused or failed start holds none, no slot is taken from another run, a running run holds exactly what it asked for, and a start that passed the early free-slot check fails at reservation only when another run reserved in between. Negative controls: the early check counts only total capacity (`negative`), a reservation keeps a partial grant (`partial`), a reservation trusts the early check (`trust-check`); reachability of both projects running (`both-running`). See [Bridge slots across project runs](#bridge-slots-across-project-runs) | `graph/bridges.rs` (`require_free_slots`, `reserve_publications`, `release_run`), `lifecycle/running_start.rs` |
| loopback-port-publication | 1008 | One listener per published host port, forwarding only to the pinned container incarnation, recovery only for a dead owner, and no listener after acknowledged stop. Negative controls: recovery without the dead-owner check (`negative`), no loopback probe (`no-probe`), no endpoint identity check (`stale-target`), acknowledging stop before closing the listener (`ack-before-close`). Not modeled: whether the service behind a bound listener accepts yet. The ready line and `--wait` wait, within the start budget, until `runtime publication-port-reach` reports `service-reached` for each published port: the runtime runs the publisher's reservation handshake on the slot's bridge, and the guarded guest relay acknowledges only after its connect to the service succeeded (`publication::reach_port`, `native-published-port-ready.ts`, HACK-2860). It is a read-only, point-in-time observation that adds no publication state or transition; regressions are `publication/reach_tests.rs` (the real relay built for the host) and the TypeScript tests `native-published-port-ready.test.ts` and `native-project-start.test.ts`, not a model guard | `publication.rs` (`require_loopback_port_free`, `release`), `graph/bridges.rs` loopback bridges, `graph/foreground/publishers.rs` |
| fence-first | 24 | First recovery needs terminal prior state, no occupied slot, and complete evidence; ignoring occupancy fails | `graph/relay-fence.sh` initial recovery |
| fence-pending | 7 | Recover only permitted pending transitions; accepting launching-to-stopped leaves a live process | `graph/relay-fence.sh` pending recovery |
| relay-staging | 9 | Discarded preparation cannot contain a live child; discarding an authorized launch fails | `publication_stage.rs` and `graph/relay-fence.sh` launch ordering |
| relay-fence | 16 | Retired generations cannot launch again; removing the monotonic fence allows stale launch | `graph/relay-fence.sh` generation fencing |

These are small safety abstractions recovered from local investigations. Snapshot
uses two generations; relay fencing uses `Limit = 3`; journal counters stop at 4;
other models use finite phase/boolean sets. No fairness or eventual-progress claim
is made. The first-fence model checks an admission predicate, not an interleaving
proof. Journal `skipped` is constrained by the recovery guard and its negative
control specifically tests live-writer recovery, not every corruption condition.
Loopback port publication uses two owners and one foreign listener for one host
port, and one container replacement per publication. Publish is one step: the
real interval between the loopback probe and the publisher's own bind is not
modeled, so a foreign wildcard listener that binds inside it is a documented
residual risk rather than a checked property.
OS process identity, file locks, fsync, symlink races, host mounts, credentials,
network behavior and actual crash recovery require implementation tests and live
qualification. A passing abstract model does not close those runtime gates.

Runtime contracts in `scripts/lib/tla-runtime-models.ts` require completed positive
exploration at the stated bound. Negative runs must exit with TLC code 12, name the
intended invariant, and contain all required witness fields together in the final
state of the counterexample. TLC workers can discover the same bad state through
different transitions, so action labels and source locations are diagnostic.
Parser failures, wrong invariants, split-state evidence and timeouts are rejected.

## MCP startup watchdog design

`mcp-startup/Startup.tla` checks the startup handoff's finite safety contract.
Implementation tests qualify the specific native boundaries below; this model is
not a complete implementation or recovery proof. With two clients, the positive configuration explores 27 distinct
states. The negative control grants readiness before relinquishing timeout authority;
it must fail `NoRevokedGrant` in one `Timeout` state containing both `granted = TRUE`
and `killed = TRUE`. A grant waiting in an inherited channel is already observable:
waiting until a separate ready receipt is noticed is too late to authorize a kill.

| Model action | Intended implementation boundary / present status |
| --- | --- |
| `Request` | `src/mcp/startup-channel.ts` observes loss early and requests permission after ownership publication |
| `Commit` | `mcp_owner/supervision.rs::run` disarms its direct-child guard before writing the grant |
| `Grant` / `Ready` | Separate channel delivery, asynchronous grant validation, descriptor closure and `socket-backend.ts` session activation |
| `Timeout` | `UngrantedChild::drop` kills/reaps only a retained direct child before commitment; adapter cleanup remains limited to its direct launcher |
| `Release` | Native supervisor exits after grant without a resident helper; the backend retains the inherited lease |
| `Attach` / `Detach` / `Retire` | Existing per-client sessions and backend idle retirement, exercised by `tests/mcp-managed-startup.test.ts` |
| `BackendCrash` / `WatchdogCrash` | Process loss before/after handoff; native tests cover post-publication timeout recovery and refusal of a later grant request after supervisor loss |

The backend's independent grant-channel deadline maps to `BackendCrash`: before
grant acceptance it departs without activating sessions. The native owner sets
eight-second receive/send socket timeouts before exec; these end with that private
descriptor and do not affect MCP session I/O. After poll returns, the supervisor
rechecks its absolute deadline before accepting queued readiness. The stopped-owner
test observes publication, bounded refusal and owned cleanup, then resumes the
fixture owner for reaping and lease release. The unchanged finite model checks
handoff safety only; its state graph does not prove either elapsed-time bound.

The finite safety check separates commitment, grant visibility, readiness, client
attachment, retirement and process loss. `Commit` is a local serialized decision,
not a claim that filesystem writes are atomic. It assumes a direct-child handle
cannot be reused before reaping. No fairness, wall-clock deadline, eventual recovery,
pipe behavior, signal delivery, inherited-descriptor correctness, filesystem cleanup
or malicious same-user interference is proved. A watchdog lost before granting can
leave an unready child; this is intentionally represented and remains an open
recovery/liveness requirement. A backend stuck before reaching the grant exchange
can outlive a lost supervisor. `tests/mcp-startup-supervision.test.ts` checks the
real channel, unready timeout/reaping, valid-receipt cleanup, supervisor exit after
grant, supervisor-loss refusal and forced grant-write failure. The failed-write
control suspends the supervisor until its peer has queued a request and closed the
channel; commitment must still prevent killing. Managed 32-client tests cover the
integrated launch path. These tests do not prove all crash windows or eventual
recovery and do not authorize default rollout based on a finite model pass.


## MCP startup cancellation

`mcp-startup-cancellation/Cancellation.tla` has ten positive states: idle; pending,
owned and published with either cancellation value; ready without cancellation;
and closed with either cancellation value. Cancellation means observed channel
failure/deadline, not the instant a remote process physically exits. `Complete`
represents finishing an already-started filesystem effect and capturing its
ownership evidence. `Publish` represents initiating the next publication effect,
not an atomic filesystem transaction or a guarantee that an in-flight write cannot
finish after cancellation. Refusal waits for that completion before cleanup.

The negative control removes the pre-publication check and must violate
`NoLatePublication` in one `Publish` state containing `cancelled = TRUE` and
`latePublication = TRUE`. `NoCancelledReady` also holds in the positive model.
`tests/mcp-startup-supervision.test.ts` maps this counterexample to a claim-creation
barrier: supervisor loss is observed before a delayed effect returns; publication
must not resume, the owned claim is removed and replacement ownership succeeds.
The old implementation fails by binding after the delayed effect completes.

This model checks cancellation ordering at an await boundary. It omits filesystem
errors, malicious replacement, descriptor reuse, elapsed time, blocked JavaScript,
permanent I/O stalls and liveness/fairness. Real descriptor callbacks must settle
before close, and the startup descriptor must close before session activation.
The existing startup model separately covers commit-before-grant kill authority.


## Relay authorization and revocation

`relay-authorization/Authorization.tla` asks whether an already authenticated session
can admit a write after its authority is revoked. The positive model holds one mutex
from `Check` through `Write`; `Revoke` takes that mutex. Its seven states comprise
initial/new, ready, checked and done while active, plus revoked new/ready/done.
The negative control drops the lock after checking and must fail `NoLateWrite` in
`Write` with `active = FALSE`, `phase = "done"` and `lateWrite = TRUE` together.

| Action/state | Implementation boundary |
| --- | --- |
| Authenticate | Successful `relay_auth::ServerHandshake::finish`; crypto validity is assumed in this model |
| Check / held | `AuthorizedSession::with_active` locks the authority and requires its key to remain present |
| Write | Bounded non-reentrant effect callback while the mutex guard remains held |
| Revoke / active | `Authority::revoke` clears the stored key under the same mutex |

This finite one-session abstraction checks effect admission, not network delivery.
Bytes written before revocation may still be in kernel buffers. It omits cryptography,
OS scheduling, callback cancellation, multi-process state, VM lifecycle events, key
provisioning and socket shutdown. The Rust race/poison/revocation tests are the source
regressions; a model pass does not prove consumers wrap every effect correctly.


## Managed relay lifecycle barrier (model and implementation mapping)

`relay-lifecycle-barrier/Barrier.tla` checks the retirement protocol used to guide
managed relay lifecycle work. The implementation now includes a durable coordinator,
private owner control transport, graph cleanup enrollment and a foreground managed
owner. One owned synthetic graph now qualifies initial dependency exchange, health and
enrolled cleanup through the startup integration. This is not full application or
crash-recovery qualification. The model remains an abstraction: its pass does not prove these source paths, native
behavior, or general graph/VM lifecycle acceptance.

In the model, a lifecycle operation records target retirement intent before requesting
revocation.
The relay owner stops each targeted capability (`Revoke`) and drops each service's
owned connections and queues (`Drain`) in separate transitions, then acknowledges
the specific owner/command incarnation only after all targets have retired.
`BeginEffect` requires that matching acknowledgement or confirmed death of the exact
owner. Missing response, a timeout, or a stale PID is not death proof. The model
assumes the owner exclusively holds all relevant sockets/capabilities; inherited
copies must be ruled out before process death can justify fallback.

`BeginEffect` and `ConfirmEffect` are separate transitions. The latter represents
verified new graph/VM identity and a confirmed receipt; it is not an atomic mutation
plus filesystem write. A crash between them leaves targets fenced. Registration
remains blocked by retained intent until confirmation, including after owner restart.
An acknowledgement can be lost and resent; coordinator recovery changes its command
incarnation and cannot reuse a previous acknowledgement. Other services can keep
writing during targeted retirement; a VM-wide change targets both modeled services.

| Model boundary | Current source mapping and limits |
| --- | --- |
| BeginMutation / journal | `relay_owner/lifecycle_intent.rs`: `Coordinator::begin_graph_enrolled` persists the graph selection through its callback before publishing Intent. `graph/host_relay.rs` records the matching `Receipt.relay_cleanup`; `graph/cleanup_enrollment.rs` blocks ordinary mutations and unsafe retention while enrollment is unresolved. This is a graph cleanup integration, not a claim that every VM lifecycle operation uses the barrier. |
| Revoke / Write | `relay_auth::Authority::revoke`, the effect guard, and `relay_owner.rs::retire`; the separate authorization model checks their mutex boundary. |
| Drain / Acknowledge | `RelayOwner::retire` retires the selected authorities and closes their owned flows before producing the matching acknowledgement. `relay_owner/transport.rs` handles bounded selection/retirement exchanges; `publication.rs` pins the private endpoint and native peer identity. `managed.rs` owns the foreground reactor, listener admission and revoke-before-listener-drop shutdown. |
| OwnerCrash / ObserveDeath | Native process start/executable identity is checked at the publication/transport boundary. The managed owner publishes its foreground process identity, which does not independently prove reactor-thread liveness. The model's confirmed-death alternative is not permission to bypass the implementation's fresh retirement proof after a timeout or thread failure. Exclusive descriptor ownership and any death fallback require separate evidence. |
| BeginEffect / ConfirmEffect | `Coordinator::execute` durably records EffectStarted before the effect; recovery cannot replay it. `graph/host_relay.rs::{resume_relay_cleanup,confirm_relay_cleanup}` distinguishes pre-effect resumption from independent post-effect inspection, including archived receipts. Confirmation persists the graph marker before coordinator acknowledgement permits rollover; pending acknowledgement also gates retention. |
| Register | `graph/host_relay.rs::HostRelayService` derives graph/service bindings from inspected identity. `relay_owner/managed.rs::register` uses a caller-selected graph, slot and captured host endpoint; untrusted traffic cannot select a registration. `graph/startup/runtime.rs` provisions the canonical credential through private stdin to the verified guest executable and releases the application gate. The native synthetic startup fixture requires authenticated dependency traffic before initial health; listener binding alone is not readiness, and failure/crash windows remain separate gates. |

One abstract connection per service represents all its pending/active sockets and
retained queues; implementation acknowledgement must account for all of them. The
command incarnation must bind a unique operation and its exact target generations,
not just a coordinator PID.

The finite model has two services, one lifecycle change (one service or both), two
resource generations, at most one owner restart and one coordinator restart. It
explores 1590 states. It checks no effect starts with an unretired target and no
active connection writes under the wrong generation. TLC coverage includes effect
confirmation, fresh registration and unrelated-service writes. No fairness/liveness,
elapsed time, cryptographic proof, filesystem durability, malicious replacement,
process inheritance, transport authentication or kernel-buffer recall is modeled.
Already delivered bytes cannot be recalled by revocation.

The maintained negative control bypasses the barrier and must violate
`NoUnretiredTarget` in one `BeginEffect` state with `unsafeCommit = TRUE`,
`phase = "effect-started"`, retained journal, live owner and both connections still
present. Parser errors or an arbitrary nonzero exit do not satisfy that witness.

Implementation regression coverage lives in `relay_owner/lifecycle_intent/tests.rs`,
`relay_owner/{tests,publication/tests,managed}.rs`, and graph cleanup/enrollment tests.
`graph/host_relay/live_tests/recovery.rs` exercises owned interrupted cleanup and
confirmation boundaries; `graph/startup/native_test.rs` defines the separate initial
application-health acceptance fixture. A test's presence is not a passing run.
Record the exact source/artifact and result when claiming component or native proof;
the synthetic startup fixture passed on September 17, 2026; its 64 KiB exchange,
initial health and confirmed cleanup do not qualify a real application or all failure paths.

Keep the remaining acceptance questions explicit: lost acknowledgement and resend,
stale owner/command evidence, death versus timeout, pre/post-effect crashes without
replay, selective retirement with unaffected traffic, and new-generation provisioning
must be tied to the actual operation being claimed. Component checks, the model and
one graph cleanup fixture do not establish every VM mutation, complete application
compatibility, resource improvements or release readiness. The model also omits the
implementation's graph-receipt/coordinator acknowledgement gap and startup release
gate; those require their own implementation tests rather than an expanded claim
about this unchanged specification.

## Shared helper instance

`shared-helper-instance/Instance.tla` models lifecycle-session ownership for one
shared-helper instance (one branch, HACK-1142): two overlapping `hack up` runs
(`a`, `b`) and one `hack down`, with the shared helper instance lock (`lock`), the
live session and its ownership token (`session`, `token`) and the persisted
lifecycle entry (`entry`, `healthy`) as explicit state.

- `SessionSafe`: an up that succeeded with no down since it captured the shutdown
  generation still has a live session, so an overlapping up's cleanup never kills a
  session a successful up adopted.
- `Reclaimable`: a live session always has a persisted entry naming its token, so
  the normal stop controller (`hack down`) can reclaim it.
- `NoForeignLaunch`: a start never launches a process into a session that carries
  another start's token.
- `HelpersKeptForSession`: a down that could not confirm the session stopped keeps
  the instance's helper holders while that session lives.

| Model operation | Source boundary and regression |
| --- | --- |
| `Capture` / `Superseded` | `captureSharedHelperShutdownGeneration` before `up.before`; `startProjectSharedHelpers` refuses a changed generation before ensuring helpers. |
| `Decide` | The controller's session decision under the instance lock (`resolveSessionDisposition`): adopt an owned healthy session and record the adoption epoch, replace an owned stale (pending) one, refuse one without matching state, or decide to create. |
| `CreateBegin` | Start of the creation transaction (`ensureSession` → `createOwnedSession` under one `withLock`): `assertSessionStillAbsent` re-inspects and refuses unless the session is still absent. `tests/project-lifecycle-controller-ownership.test.ts` interleaving regression. |
| `Publish` / `CreateSession` | Pending entry published, then `createSession`; a failed creation removes only this start's pending entry (`removeLifecycleStateEntryIfOwned`). |
| `Record` / `RecordFail*` | tmux environment setup and `record("created")`, then the lock is released with the entry still pending. On failure the cleanup (`releaseFailedSessionCreation`: token read, name-based kill, entry removal) runs inside the same lock: the created session is stopped with its token before the entry is removed (`RecordFailStopped`); an unconfirmed (or timed-out) stop keeps the entry and token (`RecordFailUnconfirmed`). Controller regressions for both, including a hung `createSession`, a replacement overlapping the cleanup, and a replacement overlapping environment setup. |
| `StartProcesses` | Each launch (`startLifecycleProcess`) runs under the lock and only while the persisted entry and the live session still carry this start's token; otherwise the start is displaced (`LifecycleSessionDisplacedError`) and launches nothing. The pending entry is not adoptable, so another start may replace the session between launches. Controller regression: a displaced start's later process never reaches the replacement. |
| `Finalize` | `finalize()` under the lock (`publishFinalEntryIfStillOwned`): publish the final, adoptable entry only while the persisted entry and the live session still carry this start's created or adopted token; otherwise the start is displaced, gives up its authority and fails (`LifecycleSessionDisplacedError`). Controller regression: replacement after creation but before finalization, reclaimed by `stopLifecycleProcessController`. |
| `CreateTimeoutCreated` / `CreateTimeoutNotCreated` | A `createSession` that exceeds `muxCommandTimeoutMs()` is killed by `runMuxCommand`, so the call settles under the lock and throws `MuxCommandTimeoutError`: either the server created the session first (outcome unknown: entry and token kept for reclaim) or it did not (proven absent: entry retired). Controller regressions for both. |
| `InspectTimeout` | A timed-out listing, ownership-token read or window listing throws instead of returning an empty or absent result, and a listing that omits the session followed by an exact-presence query without a definite answer fails the inspection (`LifecycleSessionPresenceUnknownError`) instead of reading absence; the decision fails closed. Real tmux backend regressions with a hanging `tmux`, including that listing-omits-then-presence-times-out path; controller regression over a healthy owned session. |
| `CreateAbandon` / `LateCreate`, `ReplaceAbandon` / `LateKill`, `RecordFailReadUnlocked`, `MisreadDecide` / `MisreadCreateBegin` | Broken designs only (each enabled by one control): a deadline that stops waiting without cancelling the call, a failure cleanup whose kill lands after the lock was released, and a timeout read as absence. |
| `Launch` / `Succeed` / `Fail` | `assertCurrent` before and after containers start; Compose failure, SIGINT/SIGTERM or a failed check. |
| `Cleanup` / `CleanupUndecidable` | `SharedHelperSessionOwnership.runIfOwned`, which the combined operation cleanup and the controller's `abort()` / signal cleanup both go through: under the lock, a creator with a recorded epoch kills only while the epoch is its own; a creator whose record failed kills by token; the kill always checks the token. An unavailable lock keeps the session (and the helper holders: `LIFECYCLE_SESSION_RETAINED`). Controller regressions (abort overlapping a replacement; a signal callback already waiting on the lock while another up adopts; a startup whose second process fails with an unconfirmed stop, through `startLifecycleProcesses`), module tests and e2e overlap variants. |
| `DownMark` / `DownStop` / `DownStopFailed` | `markSharedHelperInstanceStopping` once the down is committed; the stop controller reclaims the session through the persisted entry; `releaseProjectSharedHelpers` advances the generation again. When the session stop failed or is unknown (including an inspection that could not tell whether the session exists), `stopSessionBeforeReleasingHelpers` keeps every holder, configured or recorded, and down, restart and native retirement fail (`DownStopFailed`). Unit regressions for both outcomes. |

The positive configuration checks all four invariants and exhausts 7,649 distinct states
(TLC 1.7.4, Java 17, no fairness, `CHECK_DEADLOCK FALSE`). Each control disables one
fix through a constant and must fail with a named same-state witness:

| Control | Fix disabled | Fails | Witness |
| --- | --- | --- | --- |
| `negative` | `CheckEpoch` (creator kills by token alone) | `SessionSafe` at `Succeed` | `a` created, `b` adopted, `a` failed and killed it, `b` succeeded: `session = "absent"`, `epoch = <<"b", "adopted">>` |
| `no-revalidation` | `Revalidate` | `Reclaimable` at `Publish` | `a` created and finalized meanwhile; `b`'s stale create decision overwrites the entry: `token = "a"`, `entry = "b"` |
| `epoch-failure-unstopped` | `StopOnEpochFailure` | `Reclaimable` at `RecordFailUnstopped` | the entry is removed while the created session lives: `token = "a"`, `entry = "none"` |
| `stale-finalize` | `FinalizeRecheck` | `Reclaimable` at `Finalize` | `b` replaced `a`'s pending session (token `b`); `a`'s stale finalize publishes its own token: `token = "b"`, `entry = "a"` |
| `abandoned-create` | `AbandonCreate` (call not settled before the lock is released) | `Reclaimable` at `LateCreate` | a down retires the pending entry while `a`'s creation is still running; it then creates the session: `token = "a"`, `entry = "none"` |
| `abandoned-replace` | `AbandonReplace` | `SessionSafe` at `LateKill` | `b`'s replacement released the lock with its stale read pending; `a` created and succeeded; `b`'s name-based kill stops `a`'s session |
| `timeout-as-absence` | `MisreadTimeout` | `Reclaimable` at `Publish` | a timed-out listing reads `a`'s live session as absent; `b` publishes over it: `token = "a"`, `entry = "b"` |
| `unlocked-failure-cleanup` | `UnlockedFailureCleanup` (cleanup kill after the lock is released) | `SessionSafe` at `LateKill` | `a`'s epoch record failed and its cleanup read the token; `b` replaced the pending session, created and succeeded; `a`'s name-based kill stops `b`'s session |
| `unfenced-launch` | `UnfencedLaunch` (launch by name without lock and token check) | `NoForeignLaunch` at `StartProcesses` | `b` replaced `a`'s pending session; `a`'s next launch lands in `b`'s session: `foreign = TRUE`, `token = "b"` |
| `release-on-failed-stop` | `ReleaseOnFailedStop` | `HelpersKeptForSession` at `DownStopFailed` | the down's session stop failed with `a`'s session alive; the holders are released anyway: `released = TRUE` |

Bounds and assumptions: two ups, each running once; one down. `Decide`, the three
creation steps (with environment setup), `Record`, its failure cleanup,
`StartProcesses` and `Finalize` are lock-held steps; the container launch steps are
not. Environment setup has no step of its own because it runs inside the creation
transaction. `Decide` is one step because the source holds the lock
across inspect and record. Every mux call made by the lifecycle controller and the
tmux/zellij backends is bounded by `runMuxCommand`: the caller stops waiting
within the bound (a timed-out client is killed), and a timed-out call is unknown,
never absence. That does not prove the server will not still apply the command;
see the timeout residual below. The model covers tmux only: projects with shared
helpers refuse zellij for their lifecycle session, both before any hook runs
(`assertSharedHelperSessionMuxSupported`) and again at the backend the controller
actually selects (`MuxBackend.createsWithOwnerToken`), so a selection that changes
while hooks run is refused too, because zellij records the ownership
token with a separate `rename-tab` after creation, so an interrupted start could
leave a live session without a token that neither `hack up` nor `hack down` can
reclaim. tmux sets the token as part of `new-session` (`-e`), which is what
`CreateSession` and `CreateTimeoutCreated` assume. Helper ensure/holder counts, helper rollback
ownership (the operation record), the acquired-helper record and claim-level stop
confirmation are not modeled; the shared-host claim protocol has its own fixtures in
`tests/shared-host-lifecycle.test.ts`. `DownStop` joins the down's session stop and
its release into one step. In the implementation an up that captured after the
down's stopping mark can still succeed between the down's session stop and its
release; that is the documented first-slice limitation (launch prevention across a
concurrent down is detected after launch, not prevented). Real mux sessions,
process groups, lock-file durability and Compose behavior are outside this model.

Timeout settlement is an assumption of the positive model, not a guarantee of the
code. `CreateTimeout*` treat a call as settled once `runMuxCommand` killed its
client. Killing the client does not prove that the tmux server will not still apply
the command: commands queue per client, so a command a stalled server already
received may run after it answered a later client. The `abandoned-create` and
`abandoned-replace` controls are that residual, and they fail. It needs a tmux
server that stalled past the deadline and then ran the dead client's command after
answering a later client; every call made while the server stays stalled also
times out and fails closed. What the code guarantees is weaker than the positive
model in that case. Consequences per late command, all for the same instance (one
project and branch):

- create (`new-session`): a session that carries the failed start's token, possibly
  without an entry. No lifecycle process runs in it, because launches only follow a
  confirmed create. The next `hack up` refuses it ("already exists without matching
  Hack lifecycle state"); stop it by hand. Helper holders are not affected.
- name-based kill (replacement, cleanup, down): it may stop a newer, successful
  session of the instance, so `SessionSafe` does not hold for that start. Its entry
  remains, so `hack down` and the next `hack up` reclaim or recreate it: recovery,
  not prevention.
- environment, window or pane commands: they may reach a newer session of the
  instance after its ownership check, so `NoForeignLaunch` does not hold for that
  start; its `hack down` stops the whole session.

Closing the residual needs a mutation fence rather than a timeout: target tmux
mutations by session ID (`#{session_id}`, never reused by a server) captured with
the token read. That fence, and full zellij support for shared-helper lifecycle
sessions, are tracked in HACK-1849 and are not in this slice.

## Multi-root pool shares

`multi-root-share/Shares.tla` models one development pool that hosts several
project roots. The share set is the pool's mount intent. It changes only through
the journaled stopped-pool update in `provider::share_update`: the provider record
commits before the owner receipt, and startup refuses while the journal exists.
Boot mounts exactly the audited set. A graph binds only the share whose root equals
its own reviewed source, and a share stays while any graph of that project is live
or retained.

The positive configuration (three roots, a two-share bound) exhausts **55 distinct
states**. Four guard-removal controls must fail with the exact final-state
witness: `negative` (a graph may select any mounted share) fails
`OwnShareOnly` at `StartGraph`; `unfenced-boot` fails `RunningMountsAudited` at
`Boot`; `owner-first` fails `OwnerNeverAhead` at `CommitOwner`; and
`referenced-removal` fails `ReferencedSharesKept` at `CommitRecord`. The controls
check two roots (`a`, `b`), so no symmetric third root can stand in for `b`.
TLC's two-worker search also does not always report the shortest trace, so each
control accepts exactly the first violations its model can reach (9, 12, 4 and 2
complete states). They were enumerated from each control's complete state graph,
restricted to steps from states that still satisfy the invariant, and are listed in
`scripts/lib/tla-runtime-models.ts`.

| Model operation | Source boundary |
| --- | --- |
| `BeginAdd` / `BeginRemove` | `share_update::plan`: owned stopped pool (`network_update::stopped_with`), primary share kept, bounded set, removal refused while a graph record names the share (`require_unreferenced`). An interrupted add resumes from its recorded share without a live root check (`addition`). |
| `CommitRecord` / `CommitOwner` / `Finish` | `network_update::apply_record`, then the owner save, then journal removal; `validate_sides` refuses an owner ahead of its record. |
| `Boot` | `share_update::require_complete`, `project_share::check_boot` and `config_audit` mount verification before `machine start`. |
| `CleanGraph` | One run's own cleanup; a native receipt that the pool owner proves `Removed` (`graph::native::retired`) no longer counts as a reference. |
| `StartGraph` | `OwnedGuest::project_share_for(plan.source)` in shared source selection; `ProjectShareIntent::bind_path` keeps every bind under that share. |

The model does not cover provider behavior: that the pinned provider mounts an
updated record at the next boot, virtio-fs device limits, or live multi-project
graphs on a host VM. Bridge slots shared across graphs are modeled separately in
[Bridge slots across project runs](#bridge-slots-across-project-runs). Cleanup is abstracted to one run's own resources.

## Native image build retention

`native-build-retention/BuildRetention.tla` follows `provider::image_build` and its
`reclaim` module for one build key in one namespace, with three content IDs and two
storage incarnations. The positive configuration exhausts **6,181 distinct states**.

| Model operation | Source boundary |
| --- | --- |
| `BeginBuild` | Under the provider lease: shared build fence, per-key lock, `building` receipt. |
| `RunBuild` / `ForeignImage` | Unleased BuildKit run writing an image with this pool's labels; a forged or foreign image may appear at any time. |
| `CompleteBuild` | Under the lease: the reported ID is adopted only with this incarnation's labels and the admitted incarnation; otherwise `failed`. |
| `Cancel` / `CrashHost` / `RecordDeadAttempt` | Cancellation and host death release the fence; a `building` receipt under the key lock is recorded `indeterminate`. |
| `Down` / `RecreateStorage` | `runtime down` refuses while the fence is held; recreated storage is a new incarnation with an empty engine. |
| `StartGraph` / `RemoveContainers` / `Restore` | Graphs use only a verified image of this incarnation and keep a reference to it; data-retaining cleanup removes containers but not the reference; restore never builds. |
| `Reclaim` / `PruneCache` | Owned, non-current, unreferenced, unused images only, with no build admitted; cache pruning never touches images. |

Three controls each remove one guard and produce a violating state:
`negative` (reclaim ignores retained references) fails `NoReclaimReferenced` at
`Reclaim`; `foreign-adoption` (adoption without the label/incarnation check) fails
`NoForeignAdoption` at `CompleteBuild`; `down-under-build` (down ignores the fence)
fails `DownNotUnderBuild` at `Down`. The model does not cover a build client that
outlives a killed `hack-native` process (the implementation keeps the fence and key
lock held by the inherited descriptors until that client exits), real BuildKit or
engine behavior, receipt durability, or more than one key and namespace.

`shutdown-rebase/ShutdownRebase.tla` covers retained stop evidence across removed
and recreated services. Its 43-state positive bound separates stopped history,
evidence reset, receipt publication and crash/retry. The two negative controls
remove reset and fresh old-ID absence respectively. Source mapping, regression
coverage and native proof limits are in `docs/reference/v5-model-coverage.md`.

`shutdown-receipt/ShutdownReceipt.tla` checks the durable ID handoff from
cleanup to restore after an unacknowledged create. The 16-state positive
configuration separates the receipt and shutdown commits from deletion and
allows cleanup to retry after each commit. The missing-receipt control fails
`CleanupAdmitsRestore` at `Refuse` after cleanup finished and compute is absent.
The reachability control reaches
`Restore` after both IDs match and compute is absent. See the
[source mapping and state chart](../../../docs/reference/v5-model-coverage.md#cleanup-identity-after-an-unacknowledged-create).

## Down after a lost foreground

`native-down-lost-frontend/DownLostFrontend.tla` (HACK-2097) starts after a
foreground `up` was lost while its graph owner runs a ready graph, and after the
down's first selection saw that owner running. The owner may stop on its own in
two steps (`BeginStop` writes `cleanup-intent`, `FinishStop` the retained
receipt), then retire its publication in two (`BeginRetire`, read as
`uncertain`; `FinishRetire`, absent). It may die at any point of its run or its
stop (`Die`), or lose its publication without a stop (`Vanish`, a torn
retirement). The down asks the owner to stop (`Stop`, `graph cleanup`, answered
only before the owner began its own stop), selects again when that stop went
unanswered (`ReselectOwner`), polling at most `MaxPolls` times while the owner is
running or `uncertain`, and then refuses with the rerun step (`exiting`) or
dispatches: an absent owner to `ConfirmStop` (`verify(inspect, stopped)` and
frontend finalization recovery), an exited one with a ready receipt to
`Recover` (`graph recover-live-owner`), with a retained receipt to `Retire`
(`graph retire-unadmitted-owner`), and at `cleanup-intent` to the named refusal
(`midstop`, the explicit dead-owner cleanup). `Rerun` is the user following the
`exiting` refusal once the owner has exited. The positive configuration
explores 57 states and checks `TypeOK`, `DoneIsStopped`, `NoDeadEnd`,
`NoLiveRecovery` and `Recovers` under weak fairness of the down's steps, the
rerun and the owner finishing a stop it began; `Die` and `Vanish` are never
forced. `negative` (`Reselect = FALSE`, the code before) and `no-settle`
(`Settle = FALSE`, the reselect without the wait) must violate `NoDeadEnd` with
an unnamed refusal, before and after the reselect. `unconfirmed-absent`
(`Confirm = FALSE`) must violate `DoneIsStopped` with a ready graph. The first
selection's own dispatch, owner internals, the runtime's proofs and the real VM
are outside the model; see `native-publisher-stop` and
`native-frontend-recovery`.

## A lost-foreground recovery cut off, then the pool stopped

`native-authored-killed-recovery/KilledRecovery.tla` (HACK-2823) starts with a
native-authored project whose foreground `hack up` was lost. The user's `hack down`
writes the recovery intent and begins the recovery (`Begin`), and may be killed once
(`Kill`), which leaves the intent. The user may then run `hack down` (`Down`),
`hack down --recover` (`DownRecover`), a plain `runtime down` (`PoolDown`) or
`runtime down --force` (`PoolForce`), and follows each refusal's named command
(`Follow`). The VM may also crash or the host reboot (`Crash`), which stops the pool
without any guard. `kind` is `plain`, or `data` for a run that no cleanup from an ended
boot admits; on a stopped pool its `down --recover` gives the named `unsupported`
refusal and starts no pool. `GuardPending` is the plain `runtime down` refusal over an unfinished
recovery, `StartForPending` the pool start for a recovery whose run reads `removed`, and
`NameRecover` a refusal that names `down --recover`.

`PsRead` samples a stopped pool under a pending intent. A file replacement or a change to the intent invalidates the sample before `PsReply`. Pool status describes the instant of its read; the pool can start after that read. Neither read changes the recovery or pool. The implementation tests exercise the file identity checks.

The positive configuration explores 131 states and checks `PsReadsPending`, `NoStalePs`, `TypeOK`, `NoDeadEnd` (every
refusal names `down --recover`, and that command works on a stopped pool, except the
named refusal of a `data` run), `NoPlainStopUnderRecovery` (only `--force` or a crash
stops the pool under a pending recovery) and `Recovers` (a pending recovery of a
`plain` run reaches `done`)
under weak fairness of the recovery, of a `hack down` after the kill, and of following
its refusal.

| Control | Required failure |
| --- | --- |
| `negative` | `NoDeadEnd`: the code before, whose refusal said "run hack down again" |
| `name-again` | `NoDeadEnd`: the same refusal with the other two fixes in place |
| `no-start` | `NoDeadEnd`: on a stopped pool (after `--force` or a crash), `down --recover` gets no pool start and refuses |
| `ps-stale` | `NoStalePs`: a changed sample is returned as current |
| `ps-refused` | `PsReadsPending`: status refuses on a stopped pool with a pending recovery |
| `plain-stop` | `NoPlainStopUnderRecovery`: an unguarded plain `runtime down` stops the pool under the recovery |

## Down after a lost authored foreground

`native-authored-lost-frontend/AuthoredLostFrontend.tla` (HACK-2775, HACK-2780)
starts with a native authored project's foreground `hack up` Ready and its graph
owner running in its own process group. The frontend may be killed (`Kill`) or
its terminal closed (`Hangup`; with `Hup` the frontend runs its own stop, hooks
included, and retires its records, exit 129). Without hooks the owner watches its
frontend once Ready (`Watch`), stops the run itself (`BeginStop`, `FinishStop`)
and exits keeping its publication (`Exit`, `Keep`); `hack down` (`Down`) waits
for it (`WaitOwner`, at most `MaxPolls` polls) and recovers it (`Recover`, which
needs that publication and admits a removed receipt only with `AdmitRemoved`).
With `Hooks` the owner never stops by itself (`SelfStopHooks` is the rejected
design), and with `Takeover` plain `hack down` takes over the lost frontend's
stop, as it also does for a no-hook owner still running when the wait ends (an
owner from an earlier release, `Watch = FALSE`): `BeforeOk` or `BeforeFail` (a
veto), the owner's own authenticated `Cleanup` (or `CleanupUnanswered` when it
died first), `StopHosts`, `After` and `RetireRecords`. `DownCrash` stops that
`hack down` once between steps; `Recover` resumes a removed run that has no
publication left. `Rerun` follows a named refusal; after a veto it is the forced
stop without hooks. `Load` and `Unload` (HACK-2797) make the host loaded or idle
again, never forced; with `CensusBudget` a loaded host only slows the census,
the wait and the recovery, whose budgets come from the caller and from progress.

The three positive configurations explore 224 (`positive`, hooks), 230
(`positive-no-hooks`) and 122 (`old-owner`) states and check `TypeOK`,
`DoneIsStopped`, `NoDeadEnd`, `NoLiveRecovery`, `BeforeGatesStop`,
`HooksAtMostOnce`, `AfterOnlyAfterRemoved`, `HostsBeforeRetire` and `Recovers`
(`frontend # "present" ~> Stopped`) under weak fairness of the owner's stop, the
frontend's retirement, the down's and takeover's steps and the rerun; `Kill`,
`Hangup`, `Die`, a failing `down.before` and a crash are never forced. Failing
controls: `negative` (the code before #1298), `finished-publication`, `no-wait`
and `ready-only` (its rejected variants) and `no-takeover` (the hook path before
HACK-2780) violate `NoDeadEnd` with an unnamed refusal; `self-stop-hooks`
violates `BeforeGatesStop`, `replay-before` `HooksAtMostOnce`,
`retire-before-hosts` `HostsBeforeRetire`, `after-without-before`
`AfterOnlyAfterRemoved` and `unmarked-resume` (a resume that ignores the
takeover mark, `MarkGate = FALSE`) `DoneIsStopped`: `RecoverFlake` refuses the
dead-owner recovery once though the publication is there, and only a run that
carries the mark written once the owner answered its `Cleanup` may resume.
`census-fixed` (`CensusBudget = FALSE`, the fixed 3 s census before HACK-2797)
violates `NoLiveRecovery`: on a loaded host the wait's expired first census read
as a present frontend and the recovery ran against a running owner;
`census-fixed-budget` checks only `NoDeadEnd` and shows the other failure, a
recovery that outran its fixed budget with a refusal whose rerun refused again.
A crash inside a hook (its completion unknown), an owner
killed during its own stop, the runtime's proofs and the real VM are outside the
model.

## Foreground port publisher shutdown

`native-publisher-stop/PublisherStop.tla` bounds one graph and publisher, one
owner crash, one incarnation replacement and one audited successor boot. Its six
initial states include live ready/enrolled owners and the actual legacy state:
a dead owner with an exited or still-live publisher on either admitted boot. `Interrupt` maps to the
frontend's group isolation; `StopPublisher` abstracts authenticated control plus
kernel exit proof; `Recover` pins the exact old owner/coordinator/inventories;
`ReleaseBridge` maps to confirmed publisher/guest-helper retirement and registry
release, before `CleanupGuest` removes compute. `Retire` represents command success
after compute absence, publication retirement and dependency-reservation release
are verified. Publication archival itself is abstracted and may precede dependency
release in the implementation. `ReleaseDependencies` is separate from guest completion: an
interrupted release is retried during `retire_recovered_publisher` under the exact
retired owner, completion digest, provider lease and any enrolled host-pin guard. A failed or stale proof preserves capacity and evidence.
The positive configuration explores 168 states. The two guard-removal controls
must violate `NoUnsafeCleanup` at `ReleaseBridge` and `NoInterruptRace` at
`Interrupt`. The `NeverComplete` control must reach `Retire`, establishing that
the positive guards permit completion. A fifth configuration removes the
frontend lifetime watch and must violate `NoSilentOrphan` at `FrontendLost`.
A sixth configuration omits reservation release before `Retire` and must violate
`NoStrandedReservation` with `reservation = TRUE`. Real reservation-file tests
check capacity reuse, idempotent retry, stale-process refusal and preserved bytes
when the caller fence fails. The predecessor VM fixture also pauses after the
completion commit for its dependency-free project; it covers publication retry,
not reservation release. The real-file reservation tests execute on macOS CI.
A seventh configuration omits committed owner exit proof and must violate
`NoUncommittedExit` at `ReleaseBridge`. SIGHUP follows the same stop transition
as SIGINT/SIGTERM. `PublisherCrash` enters `publisher-exit-pending`: the port is
down but the child stays unreaped while the provider lease is busy. `CommitExit`
binds its identity and persists proof before entering `publisher-down` and
announcing. Services stay up until explicit stop or frontend loss. Lease contention
may stutter indefinitely; signals and control remain available. Notice emission
is abstracted with the successful commit; stream framing and ps port projection
are implementation-test obligations. Notices begin only after readiness is
flushed; startup reaping does not emit a notice or grant readiness. An early
notice must not interrupt startup cleanup or hide its failure diagnostics.
Notice delivery can fail after frontend
loss without gating cleanup; a closed-stream implementation regression covers
that boundary outside the model. Watch delivery plus stop initiation and
exact child reaping plus durable journal publication are atomic assumptions; native event/reaping tests exercise these boundaries.
No fairness/eventual recovery is claimed.
Atomic journal steps, identity and exit observations are assumptions here; real
process tests, legacy journal and opt-in published-port VM fixtures, source
compilation and Apple Silicon VM qualification remain separate evidence.
For opt-in sleeping Compose runs (`sleep-intent`, `sleeping`, `wake-intent`,
`reconciled-cleanup-only`, or unsettled `sleep_pending`/`wake_pending`),
`HostRelayRuntime::cleanup` runs `sleep::thaw_for_cleanup` under the held provider
lease before `StopPublisher` (`stop_relay_listener`) and `CleanupGuest`
(`cleanup-intent`/container removal): when crash-ambiguous `sleep_pending`/`wake_pending`
entries remain, it commits `reconciled-cleanup-only` before relay cleanup enrollment (so
an empty pending set in `reconciled-cleanup-only` still enters the thaw gate), defers
pending-set clearing on non-sleep cleanup phases such as `cleanup-intent` until
inspection confirms no container is paused, and settles those markers once containers are
confirmed removed, while `private_child.rs` refuses `docker exec` stop against a paused
container; those sleep transitions are outside this 168-state model and covered by
`startup::runtime::sleep_cleanup_tests`, `private_child::tests`,
`cleanup_enrollment::tests`, `dead_owner_cleanup::tests`, and `sleep::tests`. This
model abstracts the audited predecessor-boot proof and does not cover provider-loss
detection, concrete boot identity, host frontend hooks or filesystem power-loss
durability.

The model collapses the stopped receipt and recovery-intent completion commits.
It does not check frontend dispatch between them. TypeScript predecessor-recovery
tests cover stopped receipts with pending, completed and absent completion hints;
Rust `current_recovery_dispatch_does_not_select_historical_completion` checks the
exact completion digest rather than treating a stopped receipt as completion.
Publication-registry sync/rename is also abstracted: portable retirement tests
exercise the real writer's synchronized pending-removal boundary, fenced
reconciliation and unchanged evidence on refusal. The opt-in legacy VM fixtures
interrupt this registry commit on both admitted boots, and the predecessor
fixture also interrupts between stopped receipt and intent completion.

The publisher model permits reselecting a same-boot intent on the successor boot
as a permissive safety abstraction. The implementation refuses that unfinished
cross-boot takeover; the qualified predecessor slice starts from the legacy
Ready/Pending state before any new recovery intent. No completion claim covers
that abstract reselection. `startup::cleanup_guest(..., false)` checks startup
artifacts/listener state without removing containers; bridge release then
precedes `shutdown::stop_owned` and container DELETE in `cleanup_owned_fenced`.


A new owner process for a retained run receives a distinct native-incarnation
control generation in its startup receipt. Legacy receipts still select their
original deterministic path. This avoids admitting a new owner into an old
pending coordinator's directory; it does not acknowledge or roll over that
coordinator. Directory derivation and a real coordinator start/stop regression
cover this restored-owner boundary outside the finite publisher model.

## Dashboard shutdown

The [dashboard model](cli-dashboard/COVERAGE.md) checks a single action,
terminal restoration before waiting, child ownership, signal forwarding and
separate stdout and stderr drains. A Direct VM action requires the same
project record as the status read. Shell admission rechecks the checkout
after terminal restoration. The model has 713 states and nineteen
negative controls. See the coverage table for the bounds and PTY tests.

## Native status during startup

The [selection model](cli-authored-selection/COVERAGE.md) distinguishes
an empty project, a saved startup intent and a Ready run. It checks
branch isolation and admission. For a Ready run it also checks which
HTTPS address a status read can show after a settings or ownership
change. It has 2,473 reachable states and 29 negative controls.

## Authored Compose lifecycle hooks

The [hook model](cli-compose-hooks/COVERAGE.md) covers the four finite phases,
generation ownership, terminal handoff, late changes and recovery without
replay. It has 196 reachable states and 17 negative controls.

## Direct VM startup and recovery

The [Direct VM model](cli-direct-project/COVERAGE.md) covers engine
selection, enrollment, lost replies, interrupted startup, owner and boot
checks, finite hooks and retained data across two attempts. A persistent
host process needs a ready receipt from the same attempt. An in-place restart
requires a live session. TLC checks 2,450 states and 41 negative controls.

The [project lock model](cli-direct-lock/COVERAGE.md) kills up to three
competing frontends between any two steps. It covers older frontends, a
runtime request and a VMM command that outlive their ancestors, and lifecycle
commands. A second instance follows four generations of one lock. TLC checks
471,286 and 431,233 states and ten negative controls.

The [routed resume model](cli-direct-resume/COVERAGE.md) follows a
repeated `up` or in-place `restart` when another installed client can own
the HTTPS lease. It checks rejection before dispatch, loss of a reply and
proof of the original listener at readiness. TLC checks 122 states and
ten negative controls.

The [detached command model](cli-direct-background/COVERAGE.md) checks
the original Direct run, private input, request key publication and
retries, and admission after cancellation or an unconfirmed guest exit.
TLC checks 276 states and ten negative controls.

## Native service command environment selection

The [environment model](cli-authored-environment/COVERAGE.md) checks
selection for exec and one-off commands, including inherited layers at
the checkout root, local layers in a nested project,
changes to the reader key before dispatch, service-only delivery, source-key
fingerprints, terminal restoration and a lost reply. Direct VM startup sends the
selected source keys to the compiler. Exec sends the resolved destinations. The
model checks that a changed binding cannot move the command to the pool. An
isolated checkout skips primary inputs. An unverified or changed Git link stops
delivery. A shutdown worker checks the launch owner and accepts the selected
hook values by slot. The guest receives only its workload inputs.
A host process receives managed values in its private command frame.
TLC explores 2,482 states and checks 55 negative controls.

## Native status and stop timelines

The [command timing model](cli-command-timings/COVERAGE.md) separates a
read-only probe from a dispatched stop, and a provider error from the
command outcome. It checks exclusive trace creation and stream order
across 444 states and twelve negative controls.

## Detached native startup

The [authored startup model](cli-authored-start/COVERAGE.md) checks setup
and timeout precedence, selection of a repeat start, exclusive trace
creation and retirement of failed launches on a repeat or empty stop.
It has 991 reachable states and 21 negative controls.

The [foreground and detached owner model](cli-authored-owner/COVERAGE.md) follows a fresh
launch or a replacement through admission, boot, pinned images, managed
delivery, readiness, handoff, launcher disconnect and cleanup. It checks whether the old
generation survives a failed key or boot settings check and whether a private input
can reach an unconfirmed child. The model also checks that a shared
HTTPS lease matches the selected owner before readiness and remains
accounted for until retirement. An explicit pool refusal requires release,
a valid private reply, a clean exit and EOF. No late or cancelled refusal
can trigger another start. It has 986 reachable states and 54
negative controls.

## Authored Compose routes

The [route model](cli-authored-routes/COVERAGE.md) checks reservation,
dispatch, one-off isolation and recovery when a writer loses the proof of
which containers or hostnames are still live. It explores 140 states and
has 11 negative controls.

## Internal host aliases

The [alias model](cli-compose-aliases/COVERAGE.md) checks worktree
inheritance, local edits and selection of the effective mapping for a
Compose run. It distinguishes a hidden managed alias from an independent
route. It has 844 reachable states and sixteen negative controls.

## Address discovery for Compose one-offs

The [ingress model](cli-compose-ingress/COVERAGE.md) checks when a run
can trust the current pair, what a partial read proves and how a failed
command can update the next run without repeating the current task.
It has 400 reachable states and eighteen negative controls.

## Internal DNS and trust for Compose one-offs

The [internal override model](cli-compose-internal/COVERAGE.md) checks
which services receive DNS, branch-specific host mappings and read-only
trust mounts. A check before dispatch catches a changed store or trust
source. It has 626 reachable states and twelve negative controls.

## Foreground Compose one-offs

The [one-off model](cli-compose-run/COVERAGE.md) checks when a request
may transfer, where it records branch usage and how it publishes route
labels and environment references. It checks which status evidence
allows `--no-deps` and whether the command can start after cancellation
or execute twice. It has 1,256 reachable states and thirty-one negative
controls.

## Pinned Compose commands

The [ownership model](cli-compose-ownership/COVERAGE.md) checks the exact
project key, saved engine evidence, all selected replicas and the last
observation before log output or execution. It has 115 reachable states
and fifteen negative controls.

## Compose logs

The [companion model](cli-compose-companion/COVERAGE.md) checks service
selection, waiting for a new file, reset on rotation, cancellation and
completion with or without a Docker client. It has 384 reachable states
and thirteen negative controls.

The [Docker reader model](cli-compose-logs/COVERAGE.md) checks exit and
both pipe closures, cancellation, drain expiry and when a Docker driver
diagnostic can cause an error about disabled logging. It has 184 reachable
states and fourteen negative controls.

## Foreground Compose execution

The [Compose exec model](cli-compose-exec/COVERAGE.md) checks when the
CLI may transfer a command to another handler, start Docker or explain a
failure. It covers branch usage and a project change during a usage
update, warning or status read. It has 299 reachable states and eighteen
negative controls.

## Host commands

The [host command model](cli-host/COVERAGE.md) separates command completion
from diagnostic writes. It checks cancellation before reaping a group leader
and the evidence needed to retire an interrupted receipt. It has 371 reachable
states and twelve negative controls.

The [host terminal model](cli-host-terminal/COVERAGE.md) checks foreground
transfer, suspension, cancellation and loss of the wrapper or group leader.
It distinguishes a stopped child from an exit and checks acknowledgment,
EOF and leader exit separately. It has 393 reachable states and seventeen
negative controls.

## Native CLI terminal

The [CLI terminal model](cli-terminal/COVERAGE.md) separates a private
exec report, control EOF, child exit, terminal restoration and the receipt
query. It has 651 reachable states and fourteen negative controls.

## Native CLI stop

The [CLI stop model](cli-stop/COVERAGE.md) separates connecting from sending,
and an acknowledgment from the removal of the selected records. It has 53
reachable states and nine negative controls.

The [CLI activity model](cli-activity/COVERAGE.md) checks who records a
stop and what happens when two rotations retire a writer's file. It has
129 reachable states and six negative controls.

## CLI process exit

`cli-process-exit/ProcessExit.tla` checks how the CLI process ends
(`src/lib/process-exit.ts`, `index.ts`): the command returns, `exitWhenDone`
waits for registered holds, ends stdout and stderr, then exits. Invariants:
`NoExitWithPendingHold` (the process never ends while held work runs, including
a hold registered while waiting) and `NoLostOutput` (everything written before
the exit was delivered).

| Model operation | Source boundary |
| --- | --- |
| `Register` / `Settle` | `holdProcessUntil`: the stdio MCP session and each tool call, the foreground daemon and command timings. |
| `CommandReturns` / `SnapshotSettled` | `runCli` resolves; `waitForHolds` awaits a snapshot and loops while holds remain. |
| `EndStreams` / `Exit` | `endStream` on stdout and stderr (`end` callback), then `process.exit`. |

Bounds: three holds. The positive configuration exhausts 298 distinct states at
depth 11. Controls: `negative` (wait for one snapshot, no re-check) fails
`NoExitWithPendingHold` at `SnapshotSettled`; `no-end` (exit after
`write("", cb)` instead of `end`) fails `NoLostOutput` at `Exit`. The second
matches a measurement: with `write("", cb)` only 950 KB of a 2 MiB pipe write
arrived. `tests/process-exit.test.ts` walks both against real processes. Not
covered: whether every command that outlives `runCli` registers a hold (an
audit, listed in the PR), and a reader that never drains (the exit waits, as
the event loop did before).

## Global proxy address record

`ingress-address-record/IngressRecord.tla` checks the record `hack run` trusts
instead of asking Docker for the global proxy and DNS addresses
(`src/lib/proxy-ingress-addresses.ts`). Invariant `TrustedRecordIsCurrent`: a
record a run would trust names the running address, unless a change made
outside Hack followed the observation it came from.

| Model operation | Source boundary |
| --- | --- |
| `HackBegin` / `HackApply` / `HackEnd` | `withIngressChange` around `hack global up` (`runGlobalUpChange`), the proxy `down` in `hack global down`, and the doctor proxy repair: under the `ingress-change.lock` cross-process lock, an unsettled new token, the Compose effect, a settled new token (also after a failure). |
| `Crash` | The changer's process dies: the lock is reclaimed from a dead owner only, and the token stays unsettled until the next change settles it. |
| `ReadToken` / `Inspect` / `Write` | `resolveIngressAddresses(..., "fresh")`: the token is read before the one `docker inspect`; a read that finds both containers writes the record with that token; one that reaches the engine and finds a container gone removes it. |
| `Valid` | `resolveIngressAddresses(..., "recorded")`: trusted only when the record's token is the current one and settled. |
| `External` | A container recreated outside Hack. Not detected; a failed `hack run` checks once and refreshes. |

Bounds: two concurrent readers, two changers that each run once and may
crash at any step, addresses {stopped, 1, 2}, `MaxGen = 4`. The positive
configuration exhausts 922,875 distinct states at depth 19 (about 12 s with
two workers). Negative controls, all failing `TrustedRecordIsCurrent` at
`Write`: `negative` (no generation check) and `unsettled` (validity ignores the
settled flag), where a reader inspects while a change is in progress and the
change stops the stack; and `unlocked` (changes not serialized), where one
change settles the token while the other is still moving the containers. The same interleavings are walked
against the real record and token files in `tests/proxy-ingress-addresses.test.ts`.
Not covered: atomicity of the file writes themselves (each is an atomic rename),
Docker's own answers, and the stored per-instance override file, which is
rendered from whatever addresses the command resolved. The model has one
Docker engine; in the code a record is also trusted only for the engine it
was read from (`engine`: `DOCKER_HOST`, else the Docker context), which
`tests/proxy-ingress-addresses.test.ts` and
`tests/compose-exec-run-probes-cli.test.ts` cover.

## Runtime service per native home

`runtime-service/RuntimeService.tla` is the design model for HACK-2460: one
long-lived runtime service per native home, started on demand by its clients,
with today's one-process-per-request path kept as the fallback. Each slice that
builds one of its actions adds the test that walks it. Two clients (one of each
build) each send one mutation with an intent id, over at most two connections
each. Up to three service processes start, bind, lose the start race, crash at
any step, exit when idle, or drain after a client of the other build asks them
to retire.

Frames and replies belong to connections. A written frame stays in the
receiving process's buffer until that process reads it, whether or not the
client is still connected, and its reply reaches the client only on that same
connection. The client counts the frames it wrote that were not refused to it
before admission (`unsure`); fallback needs none. The effect is observable as
none, started or complete, and work that started may complete after its process
died (`Settle`). Inspection reads only that: complete is "done", none is "not
done", started is "unknown". It sees no process's memory, so without a service
it starts only while no process holds `service.lock`; a process that takes the
lock later has none of the old frames and never resumes an accepted intent.
After the serving process answers "accepted, no live attempt", its intent record
answers any later frame with that id.

The model makes dispatched work visible as started in the same step. An
implementation must not rely on that: each mutation's inspector distinguishes
proven absence from missing evidence (for example work a provider accepted but
has not yet made visible), and missing evidence yields "unknown", never "not
done".

State charts: [one service process](../../../docs/diagrams/runtime-service-process.svg) and
[one client mutation](../../../docs/diagrams/runtime-service-client.svg) (Mermaid sources beside them).

| Model operation | Planned source boundary |
| --- | --- |
| `Spawn` / `Connect` | The client connects, and on `ENOENT` or `ECONNREFUSED` starts the service detached with the closed environment. |
| `TakeLock` / `Bind` / `LoseRace` | `service.lock` (exclusive `flock`) is taken before a stale socket is removed and the socket bound; a loser exits and the client connects to the winner. |
| `Admit` / `Join` / `AnswerDone` / `AnswerUnknown` | The intent record is written and synced before any effect. A resent id joins a live attempt (its reply then answers both connections), gets the recorded result, or gets "outcome unknown". |
| `RefuseDraining` / `Retire` / `ExitDrained` | A draining service unlinks its socket, refuses frames it never admitted, finishes its own attempts and exits holding the lock until then. |
| `Begin` / `Finish` / `OneShotBegin` / `OneShotEnd` / `Settle` | The effect runs under the provider lease shared with one-shot processes; started work may complete without its process. |
| `Fallback` / `InspectWithoutService` / `StartInspect` / `Inspect` | The one-shot path only with no unsure frame; inspection without a service only while the lock is free; inspection reports what it observes. |

The positive configuration exhausts 1,006,849 distinct states and checks
`LockedOwner`, `OneOwner`, `AtMostOnce`, `SameBuild`, `ReportHonest` and
`NoEffectWithoutIntent`. Each guard-removal control must fail at its named
action with the same-state witness:

| Control | Guard removed | Fails |
| --- | --- | --- |
| `negative` | lock before bind | `LockedOwner` at the first `Bind` |
| `effect-before-accept` | intent record before the effect | `AtMostOnce` at `Begin` |
| `no-dedupe` | resent intent answered, not re-run | `AtMostOnce` at `Begin` |
| `fallback-after-send` | fallback only with no unsure frame | `AtMostOnce` at `OneShotBegin` or `Begin` |
| `ignore-skew` | another build never runs a mutation | `SameBuild` at `Admit` |
| `inspect-while-held` | inspection only while the lock is free | `ReportHonest` at `Begin`, after "not done" |

Four reachability controls must reach "outcome unknown" (`NeverUnknown` at
`AnswerUnknown`), an honest "not done" (`NeverNotDone` at `Inspect`), an
inconclusive inspection of started work (`NeverInconclusive` at `Inspect`) and a
completed one-shot fallback that frees the lease (`NeverOneShotDone` at
`OneShotEnd`), so none of those paths is vacuous.

Not covered: liveness (a command finishes, a drain ends); more than one intent
per client; several leases; the per-project owners, start graph and engine (an
effect is one abstract step with three observable states); joined-attempt
cancellation; event streams and cursors; dashboard authentication; the
idle-exit race between closing the listener and a queued connection (atomic
here); socket path attacks, uid checks and frame parsing; the version order
(any skewed client may retire any service); and durability of the intent write
itself.

## Global logging opt-in

`global-logging-optin/LoggingOptIn.tla` checks when Hack runs the global
logging stack (Loki, Alloy, Grafana): `src/lib/global-logging.ts` and
`hack global install` / `up` / `down` in `src/commands/global.ts`.
`logging.enabled` decides when set; unset is on only for a home that has the
stack's directory (`~/.hack/logging/`), which every install before opt-in
wrote, and the first manual install or up in such a home saves `on`.
Any save may fail (`SaveMayFail`): the run then uses its choice anyway, so
routing is not blocked, and warns that it was not saved; `unsaved` records
that warning until a later save.

| Model operation | Source boundary |
| --- | --- |
| `On` | `resolveGlobalLogging`: the config value, else whether `logging/` exists. |
| `Saved` | `resolveAndSaveGlobalLogging` (via `settleGlobalLoggingSetting`): an existing home's first manual install or up writes `logging.enabled: true`; login only reads. |
| `SaveOrReport` | The same save, and the `--logging`/`--no-logging` save in the `global up` handler: a failure keeps the setting, warns "was not saved", and the run follows the choice (`saveError`, `loggingOverride`). |
| `Install` | `globalInstall`: `materializeGlobalInstallFiles` writes the logging files only when on, then `runGlobalUp`. |
| `Up` / `UpWith` | `runGlobalUp`: on writes missing files (`materializeGlobalLoggingFiles`) and starts the stack; off stops its containers found by their Compose project label (`stopDisabledLoggingStack`), with or without its files. |
| `UpFlag` | `hack global up --logging` / `--no-logging`: saves `logging.enabled`, then `runGlobalUp`. |
| `Set` | `hack config set|unset --global logging.enabled` (no Docker effect). |
| `MoveFiles` / `MoveDir` | The compose file, or the whole directory after a first start, moved aside by hand. |
| `Down` / `Reset` | `hack global down` (`compose down`, volumes kept) and `hack global logs-reset` (`down -v`). |

Invariants:
- `FreshNeverStartsUnasked`: a new home runs the stack only after someone turned it on.
- `ExistingHomeKept`: after a start, a home that had the stack still has it unless someone turned it off or cleared the setting, even with its files moved aside.
- `OffMeansStopped` and `NoOrphanedStack`: after any start, a running stack is one the setting says is on.
- These three hold unless Hack warned that this home's choice was not saved (`unsaved`): then the run followed a choice the setting does not hold yet.
- `NoSurpriseDataLoss`: logs disappear only in a `logs-reset` step. `prevData` is `data` before the step, so this step property is an invariant.

Bounds: one home that is either from before opt-in (directory, compose file, logs, running or not) or new; every command, setting change and move, in any order. Every save may fail. The positive configuration exhausts 1,014 distinct states at depth 7.

Controls:
- `negative` (install writes the logging files whatever the setting) fails `FreshNeverStartsUnasked` at a new home's first `Install`.
- `legacy-unset-off` (unset means off) fails `ExistingHomeKept` at `Install` or `Up`.
- `off-removes-volumes` (off is `down -v`) fails `NoSurpriseDataLoss` at `UpFlag`.
- `decision-not-saved` (the first start does not save `on`) fails `ExistingHomeKept` once the logging directory is moved aside.
- `unsaved-silent` (a failed save is not reported) fails `OffMeansStopped` at `UpFlag`: `--logging` ran the stack while the setting stayed off, and nothing said so.

Writing the model found two code gaps, fixed with it: stopping only when the compose file existed, and keying the decision on that file rather than on the directory.

Tied to the code: `tests/global-command.test.ts` ("the opt-in logging stack") walks the same paths with a stub Docker, and `tests/global-logging.test.ts` the resolution and save rules.

Not covered:
- readiness (healthchecks, their bounds and the end-to-end route probe are in `tests/global-stack-state.test.ts` and `tests/global-readiness.test.ts`);
- the login path, which only reads the setting and starts routing;
- a home whose whole logging directory is removed before its first manual start, which then counts as new.

## Native build base aliases

`native-build-alias/BuildAlias.tla` models one loaded base, one attempt and a
possible restart in a different runtime incarnation. The positive run visits 23
states. The `old-order` control reaches `blocked`, where every retry sees the
same missing keeper and refuses. The other controls allow deleting the last tag,
registry fallback, or sweeping while the child holds the key lock.

| Model action | Code or external step |
| --- | --- |
| `Record` | `Aliases::prepare` verifies the keeper and writes the alias journal |
| `Tag` | `Aliases::prepare` installs the attempt alias after journal publication |
| `Solve` | `run_with_bases` starts the client with the key lock |
| `ResolveMissing` | Negative control for a registry request forbidden by the builder source policy |
| `Finish` | The supervised client exits and the build can publish a verified receipt |
| `Crash` | The coordinator exits before alias cleanup |
| `ChildExits` | The surviving client exits and releases its inherited lock |
| `LoseKeeper` | An external deletion removes the keeper tag and leaves the alias |
| `RestoreKeeper` | `aliases::sweep` verifies the alias ID and restores its keeper |
| `Cleanup` | `Aliases::drop` or `aliases::sweep_stranded` untags and removes the journal after the worker releases the key |
| `Reuse` | `run_with_bases` decides verified reuse before a best-effort alias sweep |
| `Refuse`, `Retry` | Old sweep runs before reuse and leaves the same journal on every refusal |
| `ChangeIncarnation` | The guest is replaced after the attempt ends |
| `DiscardJournal` | `aliases::sweep` discards the journal without using its tags in the replacement guest |

The verified flag abstracts a receipt already available to a retry. The model
leaves out Docker transport, filesystem durability, and tag identity races
outside the provider lease. The Rust regressions exercise journal and tag
recovery, and the classic worker wire count exercises registry isolation.

[Build alias state chart](native-build-alias/build-alias.svg)

## Keeper reclamation

`native-keeper-reclaim/KeeperReclaim.tla` models a superseded base whose keeper
is its last engine tag. `BeginPin` takes the shared image fence in
`image_ensure`; `PublishPin` publishes a tag resolution or immutable service ID
before the shared fence drops. `Reclaim` represents exclusive fence acquisition before taking the provider lease, followed by the
protected-ID scan and keeper removal. The negative
control removes the fence guard and can remove the base while pinning. The model
abstracts failed requests, multiple IDs, graph and build receipts, and Docker's
last-tag deletion behavior.

## Targeted native Compose start

[TargetedStart](targeted-start/COVERAGE.md) checks appending services and their
dependencies under the existing owner. TLC checks 1,229 distinct states and
three negative controls. They drop create ownership, replace a running service,
and report confirmed cancellation without an owner reply.

## One route of a native-format run

`native-route-publication/RoutePublication.tla` (HACK-2908) bounds one
native-format run with one HTTP route, its foreground owner, one publisher
child and the run's cleanup. The route has the hosts in `Hosts`, checked with
two: the project host and the OAuth alias host that `oauth.enabled` derives
(HACK-3048). One reservation, one relay slot and one publisher serve both. `GraphReady` is the committed `ReadyObserved`
receipt of `runtime::run_guarded`. `Reserve` is `bridges::reserve_native_route`,
which admits only a ready run; `Relay` is `bridges::start_bridges`; `Launch` is
the owner spawning the same `graph publish-bridge` child a Compose-format owner
spawns, with every host of the route; `Observe(h)` is
`publication::lookup_hostname` naming this run and reservation for host `h`.
`Report` is the owner's ready line in `native/foreground.rs`
`serve_with_storage_tool`, which runs only after `native/foreground/route.rs`
`publish` returns, and `publish` returns only once every host was observed. `PublisherExit` is the child
exiting on its own; `OwnerLost` is the owner process being killed.

`BeginCleanup` is the start of the run's cleanup, by the owner (signal, refused
publication, lost route) or by the dead-owner recovery; a live owner first binds
an already-observed exit to the publication journal (`Published::before_cleanup`,
`publication::reap_child`). `Release` is `bridges::release_native_route` inside
`runtime::cleanup_inner`, under the cleanup's provider lease: the publication
of every host of the reservation retires, then the relay stops and the slot is
dropped.
`StopContainers` is `cleanup_using_guarded`. `Reap` is `Published::reap`, after
the cleanup returned; the owner never signals the publisher.

Another instance of the same project runs beside this one (HACK-3048 slice 2):
the base instance, or a branch instance started with `hack up --branch`. Its
hosts are `OtherHosts`; `OtherClaim` and `OtherRelease` are its own launch and
cleanup, under its own reservation and slot. The compiler qualifies a branch
instance's hosts with its branch (`<branch>.<project>.<domain>`), so the
positive configuration checks two disjoint host sets. `ClaimGuard` is the
registry's claim check at launch (`check_hostname_change`, the
`hostname_claim_conflict` refusal): neither instance launches a host the other
graph owns.

The positive configuration explores 210 states (105 for the run alone, 83 with
one host, as before HACK-3048) and checks `TypeOK`,
`NoReadyWithoutRoute` (the ready line follows an observed publication of every
host), `NoStopBeforeRelease` (no container stops while the run holds a slot or
any host publication), `NoUnboundExit` (a live owner's cleanup never passes a
publisher that exited on its own without its bound exit) and `NoSharedHost` (no
host is published for both instances). `negative.cfg` drops
the publish-before-ready guard and must violate `NoReadyWithoutRoute` at
`Report`. `one-host-ready.cfg` lets the ready line follow the publication of
one host only and must violate `NoReadyWithoutRoute` at `Report`, with the
other host still launched. `stop-before-release.cfg` lets containers stop first and must violate
`NoStopBeforeRelease` at `StopContainers`. `unbound-exit.cfg` drops the bind and
must violate `NoUnboundExit` at `Release`. `retirement-reachable.cfg` must reach
a complete retirement, so the guards do not block it. `shared-host.cfg` gives
the other instance this run's own hosts and drops the claim check, and must
violate `NoSharedHost`. `unqualified-alone.cfg` keeps the check with the shared
hosts and passes in 155 states, `NeverSideBySide` included: a branch instance
whose hosts were not qualified would never be ready beside the base.
`side-by-side-reachable.cfg` must reach both instances ready together with
qualified hosts.

Outside the model: the bridge slot store shared with other runs (see
`bridge-slots`), the publisher's own journal and exit proofs (see
`publication` and `native-publisher-stop`), the HTTPS lease the frontend takes
after ready, a pool boot ending under the run, more than one route, more than
two instances, the other instance's own ready and cleanup ordering (it is this
model with the roles swapped), and every interleaving inside `Release`, which the model treats as one step. `Launch`
makes the child and its claim appear together, so the window in which a spawned
publisher has not yet written its entry is not modelled; there the implementation
relies on the publisher's own fence, which refuses once the slot is released. A dead
owner's recovery proves an orphaned publisher gone by its recorded process
identity, which the model does not represent. Nothing here ran on a real VM.


## The HTTPS lease of a routed native-format run

`native-route-lease/RouteLease.tla` (HACK-2908) bounds the frontend of one routed
native-format run, after its graph owner published the route and reported ready
(`native-route-publication`): the lease identity is recorded before the request,
the lease is held before ready and released only after removal, and the
frontend's records retire only after the release. A refused release (HACK-2959)
is modelled too: the frontend keeps only the lease record (`KeepLease`), and
`hack down` with nothing else retained (`DownRelease`) or the next start
(`StartRelease`) releases by that record; a refused `hack down` (`DownRefused`)
keeps the record so the step can be tried again. With `oauth.enabled` the
route has two hosts (HACK-3048): one lease serves both, and `Answer(h)` for
each host is a guard of `Announce`. Another instance of the project (the base,
or a `hack up --branch` instance) holds its own lease beside this one
(`OtherTake`, `OtherDone`). Lease records are keyed by the instance's branch
(`httpsLeasePath`), so the sweeps of `hack down`, the next start and the
dead-frontend recovery select only this instance's records.

![Route lease state chart](../../../docs/diagrams/native-route-lease.png)
[SVG](../../../docs/diagrams/native-route-lease.svg) ·
[Source](../../../docs/diagrams/native-route-lease.mmd)

The positive configuration explores 470 states (235 for the run alone) and
checks `TypeOK`, `NoReadyWithoutLease`, `NoReleaseBeforeRemoval`,
`NoStrandedLease`, `NoRetireOverLease`, `LeftoverOnlyAfterRefusal` and
`NoForeignRelease`. Seven negative controls each break one guard, and three
reachability controls reach a complete settlement, a `hack down` that settles
the lease after an earlier refused one, and both instances ready together.
[native-route-lease/COVERAGE.md](native-route-lease/COVERAGE.md) has the source
mapping, the controls, the regressions, the bounds and what is not modelled.
Nothing here ran on a real VM.

## Image references of a native-format start

`native-image-resolve/ImageResolve.tla` (HACK-3008) bounds the step a
native-format `hack up` runs before its plan stage when a service names its
image by tag or by repository digest. The frontend refuses a `pull_policy` and
a form it does not take, asks the runtime's pure form check for every
reference, makes sure the VM runs, resolves each reference to a content ID in
the order of its text and stops at the first failure. The planner's review is
bound to the pins, and the serving request refuses other pins.

![Image references state chart](../../../docs/diagrams/native-image-resolve.png)
[SVG](../../../docs/diagrams/native-image-resolve.svg) ·
[Source](../../../docs/diagrams/native-image-resolve.mmd)

The positive configuration explores 125 states and checks `TypeOK`,
`FormsBeforeEffects`, `PullsNeedRunningPool`, `StopsAtFirstFailure`,
`PlanHasEveryPin`, `RunsWhatWasReviewed` and `RefusedStartsNothing`.
`negative.cfg` removes the form check before the VM step and must violate
`FormsBeforeEffects`. `rebound` (173 states) lets the serving pins change and
keeps the review binding; `unbound` and `keep-pulling` each remove one guard,
and `reachable` reaches a completed start.
[native-image-resolve/COVERAGE.md](native-image-resolve/COVERAGE.md) has the
source mapping, the controls, the regressions and what is not modelled. Nothing
here ran on a real VM or against a real registry.

## The failure report of a detached native-format start

`native-owner-report/OwnerReport.tla` (HACK-3012) bounds what the launcher of
a detached native-format `hack up` prints for a start that does not become
ready. The background owner runs the start and sends one message. A start that
fails, before or after the VM is up, sends its closed error for every outcome,
and the launcher prints it as the foreground does. Only an owner that sent
nothing is reported as "not confirmed", and that text makes no claim about
what was kept.

![Owner report state chart](../../../docs/diagrams/native-owner-report.png)
[SVG](../../../docs/diagrams/native-owner-report.svg) ·
[Source](../../../docs/diagrams/native-owner-report.mmd)

The positive configuration explores 32 states and checks `TypeOK`,
`FailureIsReported`, `UnconfirmedMeansSilent`, `ClaimsOnlyWhatWasKept` and
`ReadyMeansReady`. `negative.cfg` restores the earlier gate (only a start that
reserved nothing is sent) and must violate `FailureIsReported`. `claims-kept`
and `no-drain` each remove one guard; `reachable` and `silent` reach a printed
cause and an unconfirmed start.
[native-owner-report/COVERAGE.md](native-owner-report/COVERAGE.md) has the
source mapping, the controls, the regressions and what is not modelled. Nothing
here ran on a real VM.

## A routed native-format run with lifecycle hooks

`native-route-hooks/RouteHooks.tla` (HACK-2947) bounds one native-format run
that has lifecycle hooks and the one served route. Its graph owner publishes
the route as in `native-route-publication` and its frontend takes the lease of
`native-route-lease`; this model adds the order of the hooks around them and
who stops a ready run after a loss. A failed `up.before` starts no owner, so
nothing is published. The lease is held before `up.after` and the ready
report, and released only after `down.after`. A frontend killed after ready
leaves its graph owner serving, and `hack down` takes the stop over in the
same order. A graph owner killed after ready leaves the run up: the frontend
ends as a crash would (`FrontExit`), so `hack down` selects the run by its
interrupted admission lock, removes it without a down hook and releases the
lease.

![Hooks and a route state chart](../../../docs/diagrams/native-route-hooks.png)
[SVG](../../../docs/diagrams/native-route-hooks.svg) ·
[Source](../../../docs/diagrams/native-route-hooks.mmd)

The positive configuration explores 42 states and checks `TypeOK`,
`NoPublishAfterFailedHook`, `NoHookedReadyWithoutLease`,
`NoReleaseBeforeDownAfter`, `NoDownHookAfterOwnerLoss`, `NoStrandedRun` and
`NoRetireOverRun`. `negative.cfg` restores the behaviour before HACK-2947 (the
frontend unwinds and releases its admission lock) and must violate
`NoStrandedRun` at `FrontUnwind`. Four more negative controls each break one
guard, and three reachability controls reach a settled stop, a settled
takeover and a settled recovery.
[native-route-hooks/COVERAGE.md](native-route-hooks/COVERAGE.md) has the source
mapping, the controls, the regressions, the bounds and what is not modelled.
Nothing here ran on a real VM.

## Keeping a Compose generation on its original daemon

[`ComposeEngine.tla`](native-compose-engine/ComposeEngine.tla) covers HACK-3550.
One checkout has one generation running on daemon A, with or without a retained volume.
The endpoint can switch between A, an empty daemon B, an unreadable ID and a
different client selection before any transition. A failed start can lose its
reply. A removal can finish before its result is saved.

| Model step | Implementation and regression |
| --- | --- |
| `Arm`, `Dispatch` | `selectNativeComposeEngine` in `native-compose-engine-binding.ts` checks the selected client and daemon. `runEffect` in `native-compose-generation.ts` saves that binding with the pending operation. `native-compose-command.ts` checks again before starting a workload. |
| `Observe`, `Commit` | `startNativeComposeWorkloads` checks the daemon after observing readiness. `finalizeEffect` checks before saving the result. The switch cases in `tests/native-compose-engine-binding.test.ts` cover both boundaries. |
| `Stop`, `StopChild`, `Stopped` | The saved down command checks the receipt, checks before dispatch and verifies the daemon after the inventory read. The lost-reply case proves recovery can finish on A after B is refused. |
| `Remove`, `Forget` | `native-compose-remove-data.ts` checks the daemon when confirming an old removal or saving a new one. See `tests/native-compose-down-remove-data-command.test.ts` and the separate volume ownership model below. |

After a confirmed stop, `Rebind` models the first intent on B for a project
without retained resources. In the CLI, `stoppedWithoutEngineResources`
also checks for saved file and route bindings and pending work. `admitEngine`
checks the predecessor under the mutation lock. The clean-stop regression
in `tests/native-compose-engine-binding.test.ts` verifies that inspecting
the replacement leaves the receipt untouched until a new command starts.

The positive run covers 84 distinct states. `OnlyOriginal` forbids starting the
same live generation on B. `VerifiedReady` and `ConfirmedStop` require readiness
and stop to agree with A. `KeepFacts` retains evidence while A's volume
exists. `Released` requires a new binding to leave no workload or retained
volume on A. `negative`, `final`, `recovery`, `forget` and `rebind` each remove
one check and violate the corresponding invariant. With every check enabled,
`ready`, `reset` and `rebound` reach normal startup, complete removal and
an intent on the replacement after a clean stop.

The model assumes distinct and truthful daemon IDs and treats an effect and its
adjacent check as one step. A switch and return entirely between observations
can escape detection. The model omits older receipts, transport parsing, host
hooks, per-volume ownership, real Docker and installed upgrades.

## Removing a native-format project's data on Compose

`native-compose-remove-data/RemoveData.tla` checks HACK-3019: `hack down --remove-data` for a native-format project on the Compose backend. The model covers the user's answer (confirmed or declined), the owned stop (confirmed or not), each retained volume (present, removed, or replaced by another owner at the same name), a foreign volume with a similar name, the receipt's retained facts, each volume's private witness slot, an interruption between a target's two writes, and what the command reports.

`OnlyOwned` says the command never removes a volume the project does not own. `NoRemovalWithoutStop` says nothing is removed unless the stop was confirmed. `KeptWhenNotConfirmed` says a declined prompt, an unconfirmed stop or a refused check removes nothing. `ReportExact` says the report names exactly what was removed. `ReceiptMatches` says the receipt keeps the fact of every volume not removed and none of a removed one. `WitnessHasSlot` says every witness the receipt records keeps its slot, even when interrupted: a recorded v3 witness with no slot reads as pending carrier work, so the stop would never settle and a retry could neither forget nor remove the volume. `DoneIsEmpty` says a finished removal leaves no fact and no slot behind. `Safe` is all of them with `TypeOK`.

| Control | Switches | Result |
| --- | --- | --- |
| `positive` | the change: targets are the receipt's facts, each is checked before any removal and again at its own removal, removal starts only after a confirmed stop, and the receipt is saved before the slot is retired | 69 states; `Safe` holds |
| `negative` | no label or birth check | `OnlyOwned` fails: a replaced volume is removed |
| `by-name` | targets also selected by name prefix | `OnlyOwned` fails: the similar foreign volume is removed |
| `no-stop` | removal after an unconfirmed stop | `NoRemovalWithoutStop` fails |
| `slot-first` | the slot retired before the receipt save (the order before the fix) | `WitnessHasSlot` fails: the receipt still records a witness whose slot is gone |
| `done-reachable` | positive switches, `NeverDone` | fails: a full removal is reachable |
| `partial-reachable` | positive switches, `NeverPartial` | fails: a partial removal with something removed is reachable |

| Model action | Implementation boundary |
| --- | --- |
| `Confirm`, `Decline` | `confirmRemoveData` and `validateNativeOptions` in `src/lib/native-compose-command.ts` (`--yes`, the prompt, `--json` without `--yes` refused) |
| `StopComplete`, `StopUncertain` | the saved `down` branch of `savedCommand`: removal runs only when the owned stop's outcome is `complete` |
| `Verify` | `removeNativeComposeStoppedData` in `src/lib/native-compose-remove-data.ts`: every target checked by `dockerNativeComposeDataVolumes.check` before the first removal |
| `RemoveOne`, `RemoveFails` | `removeRetainedData` in `src/lib/native-compose-generation.ts`: the receipt is rechecked, the volume checked again and removed without force, then the receipt saved without its fact and witness |
| `RetireSlot`, `SaveRecord`, `Interrupt` | `retireSlots` after the save (`SaveRecord` is the broken order's late save); `Interrupt` is a crash or a failed store write between them. `forgetAbsentRetainedData` uses the same order |
| `Finish` | `removeRetainedData` saves a fresh receipt, so the next `up` seeds new volumes |
| `Replace` | another Docker client replacing a volume at an owned name; the mutation lock serializes Hack commands only |

Regressions: `tests/native-compose-down-remove-data-command.test.ts` (running, stopped, never started, a branch instance, a similar foreign volume, a container still using a volume, an unconfirmed stop, a partial removal and its retry, a lost removal response, a volume removed before its record was dropped, a receipt save that fails after a removal, a slot left after its record was saved) and `tests/native-compose-option-refusal.test.ts`, on the fake Docker engine. Bounds: two owned volumes and one similar foreign volume. A removal whose outcome is lost (a failed or cancelled `volume rm`, or a crash before the receipt save) is not modelled; the source reads the volume back after a failed removal, and a retry drops the facts of recorded volumes the engine no longer lists before its stop (`forgetAbsentRetainedData`). The retry is not modelled either: it retires every slot the receipt no longer records (`retireUnrecordedSlots`) before removing, so a slot left by an interruption after the save cannot refuse the next seed. Regressions cover all three. **Uncovered:** a container created between the check and `volume rm` (Docker itself refuses to remove a volume in use); fsync ordering; a real Docker engine. Nothing here ran against real Docker.

## Opt-in Compose project sleep, wake and cleanup thaw

`native-project-sleep/ProjectSleep.tla` bounds the opt-in Compose-format
project sleep/wake protocol (`HACK_NATIVE_SLEEP=1`) and its cleanup thaw gate.
A sleeping run keeps its foreground graph owner alive, its HTTPS routes
published, and its containers paused in guest memory. Durable `sleep-intent`
and `sleep_pending` markers precede `POST /pause`, durable `wake-intent` and
`wake_pending` markers precede `POST /unpause`, and `sleeping` or
`ready-observed` is committed only after independent post-effect container
inspection. Any cleanup (`hack down`, dead-owner recovery, or cross-boot
recovery) enters `thaw_for_cleanup` whenever the receipt is in a sleep phase,
`reconciled-cleanup-only`, or holds unsettled pending markers; crash-ambiguous
pending state locks out future sleep/wake via `reconciled-cleanup-only`, and
non-sleep cleanup phases such as `cleanup-intent` defer clearing settled
pending markers until `verify_none_paused` succeeds.

![Project sleep, wake and cleanup thaw state chart](../../../docs/diagrams/native-project-sleep.png)
[SVG](../../../docs/diagrams/native-project-sleep.svg) ·
[Source](../../../docs/diagrams/native-project-sleep.mmd)

The positive configuration explores 226 states and checks `TypeOK`,
`NoStopWhilePaused`, `SleepingImpliesPaused`, `ReadyImpliesNotPaused`,
`IntentBeforeEffect`, `CleanupOnlyLocksOutSleepWake`, and
`DeadOwnerBlocksSleepWake`. `negative.cfg` skips `thaw_for_cleanup` before
stopping and violates `NoStopWhilePaused`; four more negative controls
(`no-pending-fence`, `early-cleanup-clear`, `no-ambiguous-lockout`,
`dead-owner-wake`) each break one guard, and three reachability controls
(`reach-sleep-wake`, `reach-ambiguous-cleanup`, `reach-cross-boot-cleanup`)
witness a full sleep/wake cycle, same-boot ambiguous cleanup recovery, and
cross-boot cleanup from `sleeping`.
[native-project-sleep/COVERAGE.md](native-project-sleep/COVERAGE.md) has the
source mapping, controls, regressions, bounds, and omissions.

## Interrupted first pool create

[interrupted-pool-create/COVERAGE.md](interrupted-pool-create/COVERAGE.md) maps
the pre-create recovery guards, missing provider binaries, incomplete machine
directories and the row-delete/owner-save crash window to portable regressions.
The finite model explores 8,164 states with six safety controls and two positive-path reachability probes.

## Bounded cold-phase and opt-in post-start guest memory return

`native-memory-reclaim/MemoryReclaim.tla` bounds the lease-fenced guest memory
return protocol in `packages/runtime-core/src/provider/lifecycle/memory_return.rs`,
`pool_users.rs`, `lifecycle.rs`, `image_load.rs`, `image_ensure.rs`,
`image_build.rs`, and `agent_v2.rs`. Default-ON cold-phase release runs only
after a cold image upload or non-reused, uncanceled build releases its fence
while the pool is strictly idle (zero live runs, zero open exec sessions, zero
active builds) and persists a durable boot-bound `dispatched` fence before
no-`sync` `drop_caches=1` + `compact=1` (8 s budget). The opt-in post-start
experiment (`HACK_NATIVE_POST_START_RECLAIM=1`, default OFF) schedules one
delayed clean page-cache release (`sync_first=false`, `drop_caches=1`,
`compact=1`) on a `0 -> 1` live-run transition and re-checks `sole_ready_run`,
no active builds, and zero guest memory PSI before dispatch. Same-boot work
admission refuses with `memory_return_uncertain` while `dispatched` remains
unsettled; ending the VM boot clears the fence.

![Bounded cold-phase and opt-in post-start memory return state chart](../../../docs/diagrams/native-memory-reclaim.png)
[SVG](../../../docs/diagrams/native-memory-reclaim.svg) ·
[Source](../../../docs/diagrams/native-memory-reclaim.mmd)

The positive configuration explores 1,132 states and checks `TypeOK`,
`NoCrossProjectReclaim`, `ColdPhaseRequiresIdle`,
`PostStartRespectsHeadroomAndState`, `DispatchedFenceBlocksSameBoot`, and
`PostStartAtMostOnce`. Five negative controls (`negative`,
`poststart-cross-project`, `poststart-over-pressure`, `no-dispatch-fence`,
`poststart-repeats`) each break one guard, and three reachability controls
(`reach-cold-reclaim`, `reach-poststart-reclaim`, `reach-uncertain-recovery`)
witness clean cold-phase reclaim, clean opt-in post-start reclaim, and uncertain
fence recovery across pool restart.
[native-memory-reclaim/COVERAGE.md](native-memory-reclaim/COVERAGE.md) has the
source mapping, controls, regressions, bounds, and omissions.
