# Native Compose storage witness foundation

> Contributor reference: this page documents an internal storage-witness protocol for Hack contributors rather than end-user CLI documentation.

This protocol foundation sits beneath the
[directory-xattr carrier](native-compose-storage-xattr-carrier.md) that ordinary
native Compose `up`, `restart`, `run` and storage-bearing saved `exec` use. It
adds content proof to the metadata guard described in
[ownership](native-compose-ownership.md): identical volume labels, name and
`CreatedAt` alone cannot detect an empty replacement, so the CLI enrolls and
verifies volume witnesses through that carrier.

The protocol binds a random marker leaf and independent 256-bit token
to the engine, instance owner, physical volume name, logical storage, admitting
generation and pending operation token. Marker names, contents, hashes and private
paths must stay out of public receipts, errors, argv and logs. A marker detects a
replacement that lacks the enrolled witness; it does not prove all database bytes
are intact, and a copy containing the original witness is outside this guarantee.

`prepareNativeComposeStorageWitness` runs under the existing generation mutation's
opaque material authority. The caller must prove either that the selected new
volume is genuinely absent or that an explicit adoption selected an exact stopped
volume. Adoption records the current birth but cannot prove historical continuity.
The generation owner first publishes a required version-three receipt containing
an `Expected` intent bound to the exact pending generation and operation token.
This precedes even creation of the witness slot, so a crash with an empty or absent
slot cannot fall back to an older receipt. It then creates an immutable private
expectation with exclusive publication, file
synchronization and directory synchronization before any provisioning or seed
callback. An existing slot, including an empty interrupted slot, refuses. The
expectation is never deleted or replaced to admit a retry.

`enrollNativeComposeStorageWitness` consumes the same invocation's opaque
capability before awaiting effects. The transport must refuse an existing marker
path, symlink or special file rather than overwrite it. After one seed attempt,
fresh read-only observation must match the exact marker and volume metadata. Only
then does the owner append and synchronize an immutable completion record. The
private reference pins both directory identities and both journal file identities
and hashes. A fresh read-only proof precedes attachment of that exact reference as
`Enrolled` in the version-three receipt. The current generation and pending token
are rechecked after the final filesystem await immediately before publication.
The owner privately issues and consumes a one-use completion proof bound to that
same live authority and generation. A fabricated reference or caller-supplied
no-op verifier cannot publish enrollment. Copied, reused or revoked capabilities
cannot authorize another seed or completion.

`verifyNativeComposeStorageWitness` reads and compares those records and the
observed marker. It does not create, write, delete or repair storage. Missing or
changed metadata, content, completion, engine or private journal identity refuses
before the caller's workload action. A pending expectation after interruption
remains uncertain even if a matching marker was written. There is no automatic
promotion or seed replay. Explicit reconciliation of such an expectation is a
separate recovery contract; saved resource stop must retain its witness anchor.
Explicit `down --recover` may stop saved engine resources, but returns incomplete
with `Expected` preserved, the pending generation retained and dependent ownership
retirement skipped. A stopped engine alone does not complete enrollment.

The archive codec accepts one bounded regular USTAR member with the exact random
leaf, permissions and token. It rejects encoded links, special files, extensions,
extra members, noncanonical raw numeric fields, bad checksums and nonzero padding,
and extracts nothing on the host.
Rejecting an encoded hardlink is not a claim about the daemon's file link count.

The required version-three decoder rejects missing, unknown or duplicate witness
entries, mismatched retained births and detached `Expected` bindings. Existing
v1/v2 readers refuse that format. An enrolled store requires fresh marker proof
before and after startup/run, including both final receipt boundaries. Missing
carrier authority refuses before a workload effect. Ordinary startup, run and
storage-bearing exec supply the Docker directory-xattr carrier; a daemon outside
the cataloged linux/arm64 and linux/amd64 platforms, or a missing cached helper
image, refuses before any hook, intent or volume effect. Resume
never infers enrollment from metadata, scans arbitrary marker names or auto-enrolls
a legacy volume. Failed, pending and completed witness state remains monotonic
through stop and recovery; storage capture never downgrades a v3 receipt.

The Docker directory-xattr carrier is the implemented transport: one fresh owned
helper container per proof, an exact cataloged local image ID, `--pull never`,
`volume-nocopy`, no image-declared volumes, bounded output and deadlines, exact
carrier ownership and saved cleanup. Docker copy alone does not provide an
exclusive marker write, so the archive codec below has no CLI carrier. Remaining
gates are PostgreSQL data roots, filesystem crash durability of the seeded
attribute, fresh-install acquisition of the pinned helper image, and daemons
other than linux/arm64 and linux/amd64, which refuse until their own artifact is
qualified. Explicit interrupted-enrollment reconciliation remains a separate
recovery contract. This foundation never downloads a carrier or helper. Store
and source-CLI tests use synthetic observation ports and engine transports; they
do not qualify Docker write or archive semantics.

The separate [directory-xattr owner and helper source](native-compose-storage-xattr-carrier.md)
uses a create-only token without a PostgreSQL data-root directory entry. Required
version-three expectation/reference records and tagged artifact/journal-bound intent keep
it distinct from USTAR under the same version-three receipt owner. It adds
injectable cold provisioning and fresh read-only proof ports. The Docker port
serves ordinary Compose startup, run and saved exec on the cataloged platforms.
PostgreSQL data roots and crash durability remain unqualified; a passing source
control is not runtime acceptance for them. Required finite carrier intent survives unknown
helper outcomes even after enrollment; saved recovery stops resources without
retiring that anchor. Its offline controls do not qualify a carrier.

Ordinary image-only `up` and `restart` can coalesce the opening and
closing witness checks within each of the two read phases immediately before
pending publication and effect entry. This applies only to already enrolled
directory-xattr storage with an exact unchanged storage merge, no hooks, build,
projection, recovery or newly declared volume. A speculative ownership read can
preview that merge but cannot publish it. A birth addition repeats the original
fully fenced path. Each qualifying phase keeps a fresh closing kernel proof and
exact source, generation and receipt-incarnation checks. No proof is reused across
pending publication or effects. The opening preparation proof and the
post-workload receipt proof remain separate. The one-volume offline counter is
three full proofs before effect entry rather than five; it establishes call
ordering and count, not CPU savings or atomic observation across the daemon and
private filesystem.

Within one command and one mutation lease, a verification whose code since the
previous proof performed only reads may reuse that completed kernel proof. It
still runs every host check (anchors, expectation, completion and binding). It
skips the three helper carriers only when the engine, generation and reference
are the same and its opening material binding (receipt identity and hash, lease
token, checkout anchor and generation) is byte-identical to the binding that
opened and closed the recorded proof. A receipt publication in between, such as
pending intent, a storage birth or completion, changes that binding and forces a
full proof. A refused or failed verification clears the record. Nothing is
persisted: every later command or lease, including the first after an engine
restart, opens with a full proof. Callers claim adjacency from code structure,
never from timing:

- the warm `up`/`restart` enrollment tail (no newly declared volume) reuses the
  effect-entry proof of the same generation; a new volume seeds and proves in
  full;
- the first pre-spawn guard of an `up`/`restart` without build, routing or file
  material reuses the enrollment-tail record;
- saved `exec` reuses its opening proof before the process. Its closing proof
  after the process stays fresh.

Final receipt verification proves once after the workload when no route, after
hook, or new or saved file material needs a completion step. Otherwise it proves
again after that step. A warm image-only, unrouted `up` without hooks therefore
proves four times (opening, prepublication, effect-entry and post-workload)
rather than six. With `HACK_NATIVE_COMPOSE_PHASE_TRACE=1`, each performed
verification proof emits one `storage.proof` span; a reused proof emits none.
These counts establish call ordering and helper invocations, not wall time.
The remaining per-command cost is an accepted known v5 limit; see
[performance diagnostics](../performance.md#known-v5-limit-storage-witness-startup-cost).

The one-off `run` path separately omits the enrollment-tail read that
would immediately repeat its mandatory pre-spawn witness read. `up` and `restart`
keep that tail read; when warm it is the adjacent reuse above. Cold enrollment still seeds once and verifies before
publishing its enrolled reference. The one-volume cold-run control reaches the
actual pre-spawn boundary after eleven helper calls rather than fourteen; it
intercepts the workload there and does not qualify Docker execution or timing.
Post-effect generation and final receipt proofs remain separate.

## Seeding new storage from existing data (HACK-2905)

`hack config adopt --finish` (wired in a later change) moves an adopted
project's data into new Hack-owned volumes. The native owner side has two
transitions. Neither adds a trust path: the targets are created and enrolled
exactly as a fresh native volume is, and no original volume is ever enrolled,
written or removed. [The model](../../tests/models/tla/native-finish-copy/COVERAGE.md)
checks the sequence and its [state chart](../diagrams/native-finish-copy.mmd)
shows it.

### Seed

`seedNativeComposeCommandStorage` runs on an instance that has never had a
current generation, a retained birth or a witness. Its pending operation is
`seed`:

1. The pinned helper dependency is checked and every target name must be absent
   (the same cold-absence check as a first `up`).
2. For each declared volume in turn: `initial-create` enrollment through the
   Docker directory-xattr carrier (provision, marker seed, three-carrier
   proof), then the caller's `fill`, which must return only after its copy is
   verified. No project container may exist before or after each fill.
3. After every fill, the full witness re-proof runs on every target. A fill
   that lost a target root's marker refuses here.
4. The effect's normal finalization proves again and the receipt commits the
   generation current and **stopped**. Nothing is started.

A seed holds `storage-create` authority only, never workload (`effect`)
authority. While it is pending, `up`, `restart`, `run`, `exec` and
`down --recover` all refuse, so a target that may hold a partial copy is never
mounted and never committed by another path.

| Interrupted at | State left | Next step |
| --- | --- | --- |
| Before the pending intent | No intent, no volume | Seed again |
| Enrollment of a target | Pending `seed`, an `Expected` witness or an unsettled helper journal | Seeding again refuses (`E_RECOVERY_REQUIRED`); abandon, then seed again |
| A fill or the re-proof | Pending `seed`, every armed target `Enrolled` | Seed again with the same generation: each enrolled target is re-proved, emptied (root and marker stay) and filled again |
| After the commit | Current and stopped | Done; abandon refuses |

### Abandon an unused seed

The target names are fixed by the instance and storage name, so a retry cannot
choose new ones. `abandonNativeComposeUnusedSeed` removes them only with both
proofs:

- **Journal (generation store).** No generation was ever current, the pending
  operation is `seed`, and every witness entry is `initial-create`, bound to
  that exact pending generation and token. Since a seed starts only on a fresh
  instance and blocks every other operation, no workload can have mounted a
  target.
- **Engine (`removeNativeComposeUnusedSeedVolumes`).** A present target must
  carry this instance's owner, instance and storage labels and a
  `storage-provision` nonce whose private provision record in this checkout
  names exactly that volume; an enrolled target must also still have its
  enrolled birth. No container, running or stopped, may reference it, and
  `docker volume rm` runs without force. An absent target is already done.

The store then removes those targets' private witness slots (otherwise the
next seed's exclusive slot creation refuses) and writes a fresh receipt. A
crash at any point leaves the pending seed, and abandoning again is safe. A
leftover helper container that still references a target makes abandon refuse
until it is gone.

### Copy helper

`createNativeComposeFinishCopy` runs in the pinned witness helper image (GNU
tar 1.35, coreutils and findutils in `oven/bun:1.4.4-slim`), never pulled,
with `--network none`, a read-only root filesystem, `no-new-privileges`, and
only the file capabilities tar needs to keep owners and modes (`CHOWN`,
`DAC_OVERRIDE`, `DAC_READ_SEARCH`, `FOWNER`, `FSETID`, `MKNOD`, `SETFCAP`).
The source is mounted read-only; the target must carry this instance's owner
labels. One container name per target fences concurrent or leftover helpers.

- **Space.** `du -sB1` (allocated) and `du -sb --apparent-size` on the source,
  `df --output=avail` on the target, measured again before each volume. It
  refuses unless free ≥ allocated + max(10 %, 1 GiB), with
  `E_NO_SPACE`: "Not enough free disk to copy storage db: needs 13.2 GiB
  (14173392077 bytes), 8.0 GiB free (8589934592 bytes)."
- **Copy.** Only into an empty target:
  `tar --format=posix --xattrs --xattrs-include='*' --xattrs-exclude='user.hack.storage.*' --acls --numeric-owner --sparse --one-file-system -cpf - .`
  piped to `tar … --same-owner --same-permissions -xpf -`. Extracting `./`
  applies the source root's owner and mode to the target root but leaves its
  witness xattr in place; the re-proof checks that.
- **Verify.** A manifest of both sides, sorted by path bytes: type, permission
  bits, owner, group, size, link count, hard-link group, mtime of files and
  directories, sha256 of file bytes (or symlink target, or device number),
  every xattr including POSIX ACLs (the target's witness marker excluded).
  The entry counts and the manifests' sha256 must match; otherwise the target
  is not used. Sockets are skipped on both sides, since tar does not archive
  them.
