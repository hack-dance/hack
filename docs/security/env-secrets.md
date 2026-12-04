# Env secret security decision and remaining qualification

Status: bounded source review, 2026-10-17, for HACK-1127. This records a
no-format-change decision and required follow-up, not complete security or
cryptographic qualification. No real keys or secrets were accessed or migrated.

## Decision

Keep the existing AES-256-GCM formats while closing concrete custody and recovery
gaps. Do not introduce a new cipher, deterministic encryption, recipient format,
or post-quantum label as part of key-file hardening. A new format needs a separate
migration contract and appropriately scoped independent cryptographic review.

The existing construction uses random 12-byte IVs, 16-byte authentication tags and
SHA-256 of key text as the AES key. Generated key text encodes 32 random bytes;
hashing a human password does not give it that entropy. These facts are verified
in `src/lib/project-env-config.ts` and `src/lib/secret-store.ts`; they do not
establish nonce-collision budgets or password-hardening suitability.

[NIST SP 800-38D](https://csrc.nist.gov/pubs/sp/800/38/d/final) specifies GCM.
NIST's [June 2026 revision consultation](https://csrc.nist.gov/pubs/sp/800/38/d/r1/2prd)
is a pre-draft, not a replacement final standard. Hack's current 128-bit tags do
not depend on the short-tag support proposed for removal.
[FIPS 203](https://csrc.nist.gov/pubs/fips/203/final) specifies ML-KEM for establishing
a shared key; it does not replace symmetric file encryption or solve local key
custody. A recipient-sharing design must first define identities, authenticated
recipient keys, revocation limits and recovery. No recipient implementation,
hybrid composition, interoperability or performance claim is made here.

## Envelope v2 for project env values (2026-12, HACK-2878)

This supersedes the no-format-change decision above for project env values only.
The encrypted secret store keeps its v1 envelope.

A project whose key is a v2 key (`hack-env-key-v2:` followed by the base64url of 32
random bytes) writes `v2:<salt>:<tag>:<ciphertext>`:

```
context = encode("hack.env.value.v2", layer id, layer file label, scope, name)
okm     = HKDF-SHA-512(ikm = project key, salt = 32 random bytes, info = context, L = 44)
key     = okm[0..32)      nonce = okm[32..44)
AES-256-GCM(key, nonce, plaintext, associated data = context)
```

- AES-256-GCM is kept. The project key is only HKDF input; each value has its own
  one-use key and nonce, so no key carries a growing number of random nonces.
- `encode` length-prefixes each field. The layer id is 16 random bytes stored as
  `id` in the layer file. The label is the layer's role as Hack selected it: the
  file name between `hack.env.` and `.yaml`, except that `hack.env.local.yaml`
  is `default.local` as the machine-local base layer and `local` as the shared
  overlay of that name. A file whose role changes stops opening.
- The context is in both the derivation and the associated data. A value moved to
  another variable, scope, layer file or project does not open.
- A layer with v2 values is `version: 2`, which Hack v4 refuses to parse, so a v4
  CLI cannot rewrite it and drop the `id`.
- The generations do not mix: a v2 key opens only v2 values and a legacy key only
  v1 values. Inside a project there is no v2-to-v1 downgrade to accept.
  A format-2 layer holds v2 values only; a legacy key neither reads nor writes
  secrets in one.
- Hack creates a key only when it finds none and no env layer of the project in
  this checkout holds ciphertext; a layer it cannot read or parse also stops it.
  With ciphertext present and no key, it refuses instead of leaving the
  project's secrets under two keys. This check covers the current checkout
  only. A key written to the shared location in a repository also serves its
  other checkouts and projects, which are not inspected yet; that comes with the
  rotation command.
- Only `node:crypto` is used. There is no new dependency, no public-key step and
  no post-quantum label; none applies to symmetric encryption under a 256-bit key.

What this does not do:

- Existing projects keep their legacy key and v1 values, with every v1 limit in
  the threat model, until a rotation command moves them. That command is not in
  this change.
- Replacing a whole layer file with an older copy of itself, `id` and all, is not
  detected. Neither is copying a whole layer into another project that uses the
  same key and the same file name.
- An editor of the repository can still delete an entry or replace a secret with
  a plain value.
- The key prefix is a format, not proof of randomness. A legacy key typed by hand
  is hashed once with SHA-256 as before; refusing typed keys for encryption ships
  with the rotation command.

## Decision record: recipients and key wrapping

Hack has no recipient, key-wrapping or other public-key feature for env secrets
today. If one is ever added, it must be hybrid post-quantum from its first
version: a classical key agreement combined with a standardized post-quantum KEM
(ML-KEM, [FIPS 203](https://csrc.nist.gov/pubs/fips/203/final)), so that the
result is safe if either holds. Encrypted env files are committed and kept
forever, so a classical-only wrapping would expose every wrapped key to a later
attacker who kept the repository. This does not change symmetric encryption, which
already uses 256-bit keys.

## Threat boundaries and artifacts

Assume public Git, forks, caches and downloaded artifacts can be retained forever.
An attacker can modify a repository, copy ciphertext or obtain an old key. A
compromised collaborator or runtime with plaintext access can disclose that
plaintext; storage encryption does not prevent it. Changing a key cannot withdraw
old plaintext, keys or ciphertext already copied. Long-term ciphertext retention
therefore remains part of the threat model even after rotation.

| Surface | Current treatment | Publication policy |
| --- | --- | --- |
| Shared YAML env files and legacy inline `v1:` values | Values may be plaintext or AES-GCM ciphertext; names/scopes and other configuration remain visible | Public only after reviewing every plaintext field and accepting metadata disclosure; ciphertext alone is not blanket approval |
| Checkout/shared project key, environment key override | Decrypts selected project values; worktrees may share key custody | Private only; forbidden in public history, images, argv or logs |
| `encrypted_file` store | One authenticated encrypted map; project scoping is inside plaintext | Private by default; a public-copy decision requires reviewing envelope metadata, custody and retained history |
| `cloud` shim | Uses encrypted local storage; a provider label is not proof of a managed KMS | Apply the encrypted-file policy; qualify actual provider behavior separately |
| Native keychain backend | Delegates storage/access to Bun and the OS | Never export credentials to qualify tests; preserve native approval boundaries |
| Local YAML layers (`hack.env*.local.yaml`) | Can hold plaintext, including migrated v4 values; new files are 0600 but existing modes are preserved | Local-only; inspect ownership, permissions and Git tracking |
| Mux temporary env files and background output stores | `$TMPDIR/hack-mux-env-*/env.json` and `<HACK_HOME>/commands/<id>/` can hold plaintext | Private custody; delayed/partial redaction is not erasure |
| Materialized dotenv/Compose files and runtime injection | May contain plaintext by design | Private only; inspect synthetic fixtures for leakage, not production values |
| Backups, session archives, application output and private ledgers | May contain plaintext, keys or historical disclosures | Private only until independently reviewed; no complete-redaction claim |

The inline `v1:` and encrypted-store envelope authenticate no associated data.
Inline ciphertext is not bound to its variable, project or path; the store scopes
entry names inside its encrypted map. Cross-context controls now pin the outcome:
ciphertext moved to another key (project, `HACK_ENV_SECRET_KEY` or store key) is
refused with a fixed, value-free error, and every move that keeps the key is
accepted. The [threat model](env-secrets-threat-model.md#cross-context-substitution-accepted-under-v1)
lists the accepted moves as residual risk; binding them needs a future envelope
version. Existing negative controls also reject altered or truncated payloads,
invalid IV/tag lengths and oversized ciphertext. Passing those controls does not
prove all backends, exports or endpoint behavior safe.

A synthetic-sentinel scan (`tests/env-secret-sentinel-scan.test.ts`, CI `test`
job) enforces the artifact policy above for one primary checkout and one linked
worktree: after env set, materialize, exec, Compose generation, env apply, logs and
doctor and a careless `git add -A` commit, no value or key appears in tracked files,
Git objects, output, child argv, HACK_HOME or caches for that encrypted-entry
fixture. Its plaintext allowance is the private, ignored, mode-0600 `.hack/.env`;
that is a fixture boundary, not a product-wide inventory. Local YAML layers can
also hold plaintext, as can mux temporary payloads and captured background
output. Existing local YAML modes are preserved, so check them explicitly. The generated
`.hack/.internal/compose.env.override.yml` must hold `${HACK_ENV_...}` references and no
value (HACK-1273), and must also be private and ignored. The fixture checks value
delivery to the exec'd command and the `docker compose` client; it does not
prove arbitrary output or project-key environment overrides are contained. The
`HACK_ENV_*` references share global values across services and keep distinct
references for service-scoped overrides. Global values also reach Compose under
their own names for interpolation. Hack checks the merged shell and managed
environment before writing the override or launching Compose and refuses an
oversized environment with `E_ENV_TOO_LARGE` and byte counts only
(`src/lib/compose-managed-env.ts`, `src/lib/spawn-env-limit.ts`); see
[Runtime behavior](../env.md#runtime-behavior). The reference values go only to `docker compose` invocations that read the
override; the `docker inspect`, `logs` and `events` children Hack starts around Compose
get the same environment without them.
Its limits are listed in the threat model.

## Key writes and rotation

Project-env key creation publishes a complete mode-0600 key file only when the
path is free, and, when no key exists in a git checkout, runs under a cooperative
lock in the git common dir, so concurrent first users in primary and linked
checkouts converge on one key. Explicit encrypted-store provisioning stages and
syncs a mode-0600 sibling and atomically replaces a regular key; key-path and
immediate parent symlinks refuse. A store key generated on first use is published
only when no key file exists, so concurrent first users adopt one key instead of
replacing a key the store is already encrypted with. Store set/delete have their
own cooperative lock. `tests/secret-key-provisioning-convergence.test.ts` proves
both convergence cases across eight worker processes. None of this coordinates
rotation of a key with its ciphertext, and Hack v4 writers take no lock.

Before rotating real data, preserve a private recoverable key/ciphertext snapshot,
validate recovery, inventory every overlay, linked-worktree override and backend,
and stop competing writers using supported ownership controls. Do not overwrite
or discard the only old key. Use a hidden prompt or managed stdin for secret input.
Do not print secrets to verify equality or recovery.

A future crash-safe rotation implementation must define one durable commit point
for a versioned key/ciphertext generation and recovery rules before implementation.
It must retain the old decryptable generation until the new generation has been
verified, reject concurrent/stale writers and downgrade attempts, and test crashes
before/after each durable step. Keychain and environment-backed keys need their
own custody and rollback contracts; a two-file rename sequence is insufficient.

The [proposed paired rotation protocol](env-secret-rotation.md) records the
ordering model and compatibility gates. It is not a production rotation command.

## Remaining acceptance

HACK-1127 stays open for a complete backend/export inventory, leakage controls
beyond the synthetic scan (a real engine, application output, crash reports,
archives, the keychain backend and the native runtime), context binding for the
accepted cross-context moves, nonce/usage limits, crash-safe paired rotation and
interrupted recovery, and independent review where a new construction is proposed.
Synthetic Git-history, output, argv and cache scans, concurrent key provisioning
and cross-context controls now exist as regression tests; they are evidence for
the paths they exercise, not complete qualification. Compare maintained alternatives only against a concrete distribution
and migration design; this decision does not claim they have been benchmarked or
qualified. Production rotation, private off-machine backup and publication require
their actual authorized destination and scope.

See [env configuration](../env.md) for current selection and compatibility rules.
