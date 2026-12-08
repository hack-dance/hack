# Private native Compose hostname claims

> Contributor reference: this page documents an internal filesystem admission API for Hack contributors rather than end-user CLI documentation.

`openNativeComposeRouteClaims` is an internal filesystem admission API. It does
not activate routes, inspect Docker, start or stop containers, modify ingress, or
prove application readiness. It is inactive until command integration supplies
fresh ingress ownership checks and complete lifecycle verification.

The caller supplies `root` under the selected user Hack home (`compose-routing`),
`binding: { engineId, proxyId, networkId }` from verified public Docker observations,
and `owner: { composeProject, ownerToken }` from the private instance receipt. A
configuration-file path override is not the Hack home. The namespace is keyed
only by the verified stable engine ID. Replacing the proxy or network therefore
does not create a second namespace that could bypass an existing hostname claim.
The existing home is not chmodded; new directories are user-owned `0700` and files
are `0600`. The API pins ancestor and private-directory descriptors, refuses
symlinks/rebinding, and rechecks named and descriptor identities around effects
(see [Directory checks and the read path](#directory-checks-and-the-read-path)).

`acquire({ hostnames, generationIdentity })` sorts and deduplicates canonical
lowercase ASCII DNS names. It records all intended random claim tokens in a
private immutable attempt before publishing any claims. Each claim contains only
the hostname, public ingress binding, Compose instance/owner nonce and random
claim token. The full file is written and synchronized privately before a hardlink
publishes it exclusively. Competitors cannot consume a half-written claim; missing,
malformed, foreign or changed ownership refuses. Failed acquisition rolls back
only newly published claims whose exact inode and content remain proven. Existing
same-owner claims remain, and adoption requires their durable prior attempt.
If rendering, generation publication or freshness fails after acquisition but
before effects, `rollback(attempt)` accepts only that live unarmed preparation.
It records exact deletion intent before durable aborted intent and then removes
only newly acquired exact claims;
adopted claims remain. Reopened, armed, completed and retained attempts refuse.

The returned attempt carries a private reference with attempt and generation IDs
plus exact immutable intent/reservation device, inode and digest anchors. The
reservation pins every acquired claim before returning. Persist this reference in
the private generated-document metadata; never put these anchors in engine labels
or public logs. `reopen(reference)` validates the saved reference and claims for
saved operations without gaining live completion authority.
`assertHeld(reference)` makes the same validation, also proves that every
claim of the attempt is still active with its original token and inode, and
returns the same attempt. A caller that needs both reads the journals once
(HACK-2992).
Issued attempts, references, anchors and hostname arrays are frozen. Live
capabilities bind their originally issued reference separately from caller input;
retargeting an object cannot complete another attempt. Operation options and proof
callbacks are captured before the first asynchronous check.

Before starting **any** engine effect, call `markEffectsPossible(attempt)`. It
synchronizes an append-only armed marker. The caller must hold the existing
instance mutation lock across acquisition, effects, completion and retirement;
this module adds no global controller, JSON registry or second lock. Only the
same live armed attempt can call `complete({ attempt, assertTransition })`.
The callback must run after the engine child exits and is reaped, then freshly
verify the requested routes on the exact new generation and the absence of
obsolete route containers. Completion clears only this attempt's uncertainty.
Current, pending and newly claimed hostname unions remain claimed until explicit
verified retirement.

`retain(attempt)` records conservative retention. An armed attempt without its own
complete marker is also retained implicitly. Reopening, an absent PID, age, stopped
containers, or an engine snapshot cannot clear it. `down --recover` must preserve
these claims: an unknown/interrupted Compose child may outlive the CLI. A later
attempt cannot arm or release past unresolved effects. This API provides no
automatic recovery or takeover of that uncertainty.

`release({ keepHostnames, assertAbsent })` retires only this owner's claims outside
the keep set. The callback must verify exact-ingress route absence and that every
obsolete route container is **absent**, not stopped. With an empty keep set for
normal down, all owned containers must be absent. Failed or unavailable proof
preserves claims. Exact deletion intent is synchronized before unlinking; a
changed inode/content refuses, and interrupted deletion resumes only after fresh
proof. Other owners' claims and ingress/network resources are never deleted.

Reads use nonblocking, no-follow descriptors with regular-file, UID, mode, link
count, bounded bytes, timestamps and named-inode checks. Each artifact is bounded
to 64 KiB and each journal scan to 8 MiB; these are persistence/input budgets, not
service or runtime resource limits. No plan, environment values, arbitrary labels
or Docker credentials are stored. Errors are fixed and redacted.

This is a cooperative same-user boundary, not an atomic filesystem/Docker
transaction or protection against a hostile process with the same UID. Filesystem
checks alone do not prove route or engine ownership. Tests cover publication races,
kill/interruption retention and filesystem refusal; root command integration must
qualify real Docker routing, saved operations and normal/recovery cleanup separately.

## Directory checks and the read path

The store holds a descriptor on every directory from the filesystem root down
to the store root, on its own eight directories, and on each attempt directory
it reads. One check of a held directory compares the descriptor with the name:
the same inode, a directory, the expected owner and mode. The deepest held
directories are also resolved to their canonical path. A path that resolves to
itself has no symlink in any component, so one resolution covers every
directory above it.

Every held directory is checked:

- when the store opens;
- at the start and end of each journal scan and at the start of each scan of
  the release records;
- directly before every effect: a mkdir, the creation and the hardlink of a
  record, an unlink, a rename and an rmdir;
- directly before a caller's proof callback (`assertAbsent`,
  `assertTransition`);
- at the end of every operation, before its result returns.

Each file read also checks the file's own directory, with the same tests,
before and after the read. A file is accepted only when its directory was the
held one, at a canonical path, on both sides of the read.

The cost of a read therefore follows the number of journal and claim files,
plus a fixed number of full checks per operation. It does not grow with the
number of files times the depth of the Hack home. Before HACK-2988 every file
read ran two full checks, and a full check resolved every held directory.

What changed in strength: the owner, mode and identity of the folders *above*
a file's directory are sampled at the points listed, not around each file. A
replaced folder that is still in place at the next full check is refused, as
before, and no effect, proof callback or result comes before that check. A
folder that is replaced and put back between two checks is seen by neither
design; a hostile process with the same UID is outside this boundary.

Opening an existing store writes nothing. It creates no directory and syncs
none, so a caller that only reads (`reopen`, `assertHeld`, `verifyAbsent`)
never syncs. A missing directory is created and synced with its parent at
once. The directories an instance found existing are synced, each with its
parent, before that instance's first write of any kind. A directory left by a
writer that stopped between its mkdir and its sync is therefore durable
before any record is linked into it. Before HACK-2988 every open ran mkdir on
all eight directories and synced each with its parent: 16 syncs per open.

Regressions in `tests/native-compose-route-claims.test.ts`:

- a store root replaced by a symlink, a store root replaced by a new
  directory that holds the moved namespace, and a claims directory replaced
  by a copy, each made after the store opened and at the open of a claim
  file: a release refuses before its proof callback and unlinks nothing; a
  read-only `reopen` refuses;
- an attempt directory replaced only while its files are read, by a copy
  without its uncertainty markers, and put back when the next full check
  starts: refused at that read, and the proof callback does not run;
- an existing store opened and read: no mkdir and no sync; the first write
  after it syncs all eight directories and the store root's parent before its
  first mkdir;
- a partly created store: each directory found is synced before the next one
  is created;
- a Hack home six folders deeper adds 66 `lstat` calls to an open, a `reopen`
  and an `assertHeld`, with one journal and with five.

Not modelled in TLA+: the checks sample a filesystem that another process may
change at any time, and no finite model of that adds to the cases above. No
lifecycle transition of a claim changed.

## Settled retained lifecycle attempts

After a retained lifecycle receipt commits, `compact({ references })` runs under
that operation's instance mutation lock. The original adoption reference and the
latest committed operation reference remain pinned. Unreferenced completed,
aborted or explicitly recovered stopped attempts can be removed only when the
surviving journals prove every active claim with the same token and inode.
Reserved and uncertain attempts remain. This does not release a hostname or earn
completion authority.

Retirement first atomically moves an obsolete attempt out of `attempts` into
`retired`, synchronizes both parents, then deletes only validated private journal
files, including token-named temporary files left by interrupted publication.
A later compaction resumes interrupted cleanup. Post-commit cleanup is best-effort:
failure cannot change the settled receipt or successful command result. Pre-operation
cleanup still refuses unsafe state before lifecycle admission. Directory handles and
immutable-file cache entries are closed/discarded as their attempts retire.
Successful repeated retained operations therefore keep two attempt directories
(the adoption and latest operation), with a constant descriptor count. An
operation may temporarily add one attempt. This bound applies when the pinned
journals witness every live claim. If an older attempt is the sole witness for a
claim (for example after removing a hostname from config), compaction preserves
the entire history until that claim is safely released or witnessed again.
Directories preceding intent publication, empty or containing only validated
token-named temporary files (including zero-byte files), are removed under the mutation lock.
Existing byte limits still apply;
unsafe or unresolved histories refuse rather than being silently discarded.

Container binding, runtime and routing projections batch immutable IDs within a
fresh observation, with at most 64 IDs per command. Every selected ID must occur
exactly once; missing, duplicate, foreign or malformed rows refuse. Each caller
still checks every projected ownership/policy field and retains its original
before/after inventories, engine fences and phase deadlines. No observation is
cached across an engine effect.
