# hack CLI end-to-end harness

Drives the ACTUAL working-tree CLI (`bun <repoRoot>/index.ts <args>`, non-TTY
by design) against a disposable turborepo-style Bun monorepo, so changes to
init/env/worktrees/lifecycle/doctor are verified against real behavior — not
just unit tests.

## Running

```sh
bun run test:e2e:local              # tier 1 (no docker required)
bun run test:e2e:local:docker       # tier 1 + tier 2 (docker + real global infra)

bun tests/e2e/run.ts --list         # list scenarios
bun tests/e2e/run.ts --only=init    # run a subset by name
bun tests/e2e/run.ts --shard=2/6    # run one deterministic CI shard of the default set
HACK_E2E_KEEP=1 bun tests/e2e/run.ts --only=doctor   # keep temp dirs for debugging
HACK_E2E_REQUIRE_TMUX=1 bun tests/e2e/run.ts --only=lifecycle-session-recovery
```

Exit codes: `0` all pass/skip, `1` any scenario failed, `2` isolation canary
failed (nothing ran) or the launchd canary saw the real hackd plist change.

## Compose branch retention at 1, 8 and 32 instances

Run this opt-in scenario against the selected packaged CLI on a Docker host
with the usual E2E prerequisites and capacity for 32 containers:

```bash
HACK_E2E_CLI_BIN=/absolute/path/to/hack-cli HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 \
  bun tests/e2e/run.ts --only=compose-branch-scale
```

Each cohort starts all branches side by side, writes a distinct marker into each
named volume, then reads the markers before and after retaining stop/start.
Containers use no network so the test does not consume a Docker subnet per
branch. The harness owns teardown. Record the package and source identity alongside the
result. Use the application benchmark protocol for storage plateau, CPU and
memory, and qualify native separately on its own engine.

## CI tiering

The required `test` check on `next` and `main` verifies the selected jobs in
`.github/workflows/ci.yml`. A full pooled run schedules eight Bun shards.
Shards 1–4 run platform-sensitive tests on macOS and 5–8 run on Linux.
Shard 8 also runs typecheck, privacy and quality checks, and the build smoke
test when selected. When Linux shard 8 runs, the scheduled Linux shards
share the symlinked TMPDIR tests. Pull requests run the selected shards
alongside the `test focus` checks. The aggregate also checks whether
the compiler, guest, process lifetime and resource jobs ran as planned.

`docker-e2e` is a fan-in job. The scenarios run on six parallel
`docker-e2e shard i/6` runners, each with `bun tests/e2e/run.ts --shard=i/6`.
`tests/e2e/shard.ts` splits the default scenario set deterministically: it puts
each scenario in the lightest shard, longest first, using the checked-in
duration hints. Every scenario runs in exactly one shard, and
`tests/e2e-shard.test.ts` proves that for the current list. The custom-network
qualification runs as four parts (`native-config-networks-lifecycle`,
`-policy`, `-foreign-state`, `-ingress`), each with its own three-checkout startup and cleanup, so
the parts land on separate shards. With the current hints, `native-config-compose`
runs on shard 4 and `native-config-routing` on shard 5.
Shard 4 also runs `lifecycle-host-process` and
`lifecycle-session-recovery` a second time with the supervisor. The recovery
test isolates the CLI and its configuration and compatibility helpers, leaving
out only the supervisor. It checks the supervisor error, absence of ownership
and a successful `down` before exercising recovery with the complete install. The
`docker-e2e` aggregate requires all six shards when the suite is selected.
An out-of-scope skip is valid on a ready pull request or a scoped push
to `next`. The prerelease check requires each shard by name. To reproduce
one shard locally, run
`bun tests/e2e/run.ts --list --shard=i/6`, then rerun its names with `--only`.
`--shard` and `--only` cannot be combined.

When a shard fails, the process-policy scenario keeps its fixture roots and
writes its fixed-field capsule and startup diagnostic under `HACK_E2E_CAPSULE_DIR`
(`$RUNNER_TEMP/process-policy-capsules` in CI). The shard uploads that directory
as the `process-policy-capsules-shard-<i>` artifact. Those files hold counts,
enums and booleans only.


## Compiler fixture prerequisite

Suites that drive the actual config compiler need a built sidecar before they
run. `bun run test` runs `test:preflight` first, which checks an explicit
absolute `HACK_CONFIG_COMPILER_BINARY` or the checkout's
`dist/hack-config-compiler` and stops before the suite with a fixed setup
message. Prepare a checkout with `bun run build:config-compiler` (the hosted
test job already does this). When a compiler-dependent suite is run directly
with `bun test`, `tests/helpers/test-config-compiler.ts` applies the same
selection once per file: an absent or non-executable fixture fails that file
immediately with the same setup text, never a silent pass or one opaque
`E_COMPILER_MISSING` refusal per case. Current users are
`native-authored-command-dispatch`, `native-compose-file-owner` and
`native-compose-file-sources`; add the helper when a new suite depends on the
real compiler.

The `native-compose-adoption-dependency-worktrees` Docker selector uses a closed
forwarder for original-ID effects and fixed metadata/config-hash reads. First
preparation hashes its saved Compose copy before publishing `receipt.prepared`.
That one read requires a previously absent store, one canonical private staged
generation, an empty receipt and exact captured original bytes. Later saved reads
use the current prepared/publication receipt. The temporal regression evaluates
each emitted query at its actual receipt state; a final receipt cannot authorize
an earlier query retroactively. Missing interruption controls report fixed stage,
exit and control flags without printing command output or authored values.

The `native-compose-adoption-job-worktrees` Docker selector uses the current
compiled CLI and matching compiler with cached `postgres:17.6-alpine`. The static
default-bridge fixture has no published ports and never pulls. Two linked
worktrees retain their original container/network IDs and volume creation identity
through ordered adoption, down/up, restart and rollback. An explicitly declared
job must have a fresh exact-ID start and exit zero before its dependent starts.
SQL keeps the original seed separate from attempt, successful-attempt and dependent
counters; the dependent must read the current successful attempt. Exit 17 and
interrupted startup must preserve pending state without starting the dependent.
Saved stop recovery never replays the job. Cleanup refuses unknown ownership and
retains both roots if child settlement or exact retirement cannot be confirmed.

```sh
HACK_E2E_CLI_BIN=./dist/hack HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 bun tests/e2e/run.ts --only=native-compose-adoption-job-worktrees
```

This is a maintained acceptance gate, not a recorded live pass. It does not qualify
generated/managed/typed-local input, profiles, custom networks, routes, files or
builds with jobs. Fresh observed job completion plus dependent SQL readback does
not guarantee exactly-once business effects or atomic exclusion of external Docker
writers. Cancellation checks captured host child/pipe settlement; uncertain
callbacks prevent teardown rather than being treated as canceled work.
Ordinary fixture effects and CLI calls use that same bounded child owner and
write private PID/PGID plus exit, stdout/stderr EOF and fresh absence receipts.
These files are observations only: an uncancellable receipt write can finish late.
Cleanup still requires the capture's successful return and its live settlement
gate; a failed or uncertain capture permanently withholds teardown authority,
even if a later file records exit zero and absence.
Group absence refers to the captured host child's group; it does not establish
guest Docker worker completion or recursively inventory unrelated child groups.

Retained ordered-command failures may include a fixed `legacy_adoption_refusal`
stage/reason in the JSON error detail. Observer categories distinguish malformed
shape, timestamp, restart policy and membership. Probe reasons separately identify
operation admission/discovery/spawn, nonzero child exit, timeout, cancellation,
I/O budget, capture failure, UTF-8 decoding, JSON parsing, non-object row and unknown
failure. The legacy `probe` reason remains accepted for historical diagnostic
compatibility; newly observed unknown errors use `probe-unknown`. These classifications
come from the probe owner's weak association and fixed parse boundaries, never
arbitrary error properties. Scheduler
categories distinguish selection, deadline, attempts, job failure, readiness and
completion authority. They never include daemon output, resource IDs, SQL or env
values. Unknown ownership errors retain their existing fixed generic refusal.
The earlier `ordered-observation/probe` live failure does not establish which of
these newly distinguished seams failed; it remains preserved as unresolved evidence.
The disabled job restart codec accepts both `no` and the empty daemon spelling,
with zero retries still required. This is an independent compatibility correction,
not an established explanation for the earlier live startup refusal. Compose
[v5.1.2's default policy](https://github.com/docker/compose/blob/v5.1.2/pkg/compose/create.go#L551-L575)
and its pinned Moby API
[v1.54.1 disabled-policy contract](https://github.com/moby/moby/blob/api/v1.54.1/api/types/container/hostconfig.go#L267-L270)
define those two spellings.

## VM-native protected files

The explicitly selected `native-config-vm-files` scenario exercises ordinary new
containers with protected VM-native material; it does not adopt existing binds.
It uses only the cached helper image `oven/bun:1.4.4-slim`, two linked worktrees, no published ports
and no image build or pull. Application-side checks independently require exact
0400/default-root and 0600/explicit-numeric owner identity, actual owner reads,
distinct-UID `EACCES`, privileged write-open `EROFS`, exact single-file mounts and
absence from an ungranted service. Restart, saved stop with unavailable authored
material, recreation and sibling isolation retain their own assertions.

The shipping saved-stop owner retires the exact observer and singleton volume;
the fixture adds no raw removal authority. Every CLI/guest command reuses the
bounded completed-job child/EOF/absence owner. An uncertain child or failed
whole-owner observation permanently withholds teardown. The 16 MiB
successful-result threshold is not a strict disk quota: the last refused command
can already have its bounded private capture.
Full original IDs, stopped states, volume births, image IDs/tags and daemon must
match after cleanup. Unknown VM material can remain retained and fails this gate.
This maintained source is not a recorded provider pass or retained-adoption
permission qualification.

```sh
HACK_E2E_CLI_BIN=./dist/hack HACK_CONFIG_COMPILER_BINARY=./dist/hack-config-compiler HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 bun tests/e2e/run.ts --only=native-config-vm-files
```

## Command-path cache regressions

`bun test tests/e2e/run-dependency-cache.test.ts` runs the real source CLI in
isolated child homes against a recording Docker stub. It covers linked-worktree
cache selection, changed fingerprints, dependency-skip decisions and container
inspection failures. It runs in the normal Bun suite without a Docker daemon;
its passing result proves command assembly and decisions, not mounted data.
The separate live cache qualification (local `_docs/docs/plans/v5/run-cache-parity-20260916.md`)
records compiled-CLI volume readback and cleanup against an isolated engine.

The `dependency-cache`, `dependency-cache-protocol`, and
`dependency-cache-package` Docker scenarios use standalone, network-disabled
containers and exact ownership labels for cleanup. Prepare `alpine:3.20`,
`alpine:3.22`, and `node:24.22.1-bookworm-slim` locally first; CI pulls these before
the scenarios. Tests resolve installed repository digests and refuse missing
prerequisites rather than downloading during qualification. The package scenario
packs a local npm package and installs its real lockfile offline; it does not test
registry access, private credentials, or Bun installation.

```sh
HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 HACK_E2E_CLI_BIN=./dist/hack bun tests/e2e/run.ts --only=dependency-cache,dependency-cache-protocol,dependency-cache-package
```

Image invalidation checks use distinct installed digests. On ARM64, platform
invalidation changes `linux/arm64` to `linux/arm64/v8`; this verifies declared
platform identity, not cross-architecture package compatibility.

## Portable multi-service qualification

`portable-multiservice` exercises a Bun HTTP app and PostgreSQL through the selected
Hack CLI in slim mode. It needs Docker with Compose and locally cached
`oven/bun:1.4.4-slim` and `postgres:17.6-alpine`; image tags are resolved to immutable
IDs before startup, and the scenario never pulls. Missing prerequisites fail.
The app runs SQL before serving HTTP. Its database dependency checks TCP on
`127.0.0.1:5432` inside the database container so the temporary socket-only
PostgreSQL server cannot signal readiness during initialization.
The fixture uses a private internal Compose network, no published ports or `hack-dev`, and
explicitly disables Hack internal DNS/TLS. No credentials or global setup are needed.

```sh
HACK_E2E_CLI_BIN=./dist/hack HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 bun tests/e2e/run.ts --only=portable-multiservice
```

The scenario requires an empty initial database, writes and reads a marker through
HTTP using `hack exec` and `hack run`, checks an independent SQL read and bounded
Compose logs, then verifies that `hack down`/`hack up` creates new containers with
the same database volume and marker. Cleanup checks exact ownership and resource
absence; an adjacent owned canary proves unrelated containers, networks and volume
data survive that cleanup. The canary is then removed separately. PostgreSQL uses
fixture-only trust on this unexposed network. This qualifies the actual execution
host, not Codex Cloud capabilities, browser access or native VM support elsewhere.

## Portable bootstrap negative controls

`portable-bootstrap-negatives` (HACK-1143) adds negative controls to the portable
bootstrap fixture. It runs the selected CLI in slim mode with cached `alpine:3.20`
pinned by immutable ID, `network_mode: none`, no published ports and no pulls.
A `deps` producer fills a `locked-v1` dependency cache. Its install is frozen: it
fails when the lockfile's manifest digest no longer matches `package.json`, and the
workspace is mounted read-only. The `app` consumer mounts the cache read-only. It
copies the cache artifact only after a synthetic encrypted token, scoped to `app`,
matches the expected digest, so a loaded artifact proves env injection without the
scenario reading the value.

Every stage runs `hack up --detach app` and must give this result:

| Stage | Change before the stage | Required result |
| --- | --- | --- |
| `refuse-missing-key` | no key | refused; no owned container, network or volume; only the managed `.hack/.gitignore` may appear |
| `refuse-wrong-key` | wrong key | refused; nothing created; no worktree diff |
| `refuse-wrong-overlay` | `--env drift`, an overlay sealed under another key | refused; nothing created; no worktree diff |
| `bootstrap-cold` | correct key | consumer created; one initialization; one ready cache; no diff |
| `bootstrap-repeat` | none | same consumer ID and start time; same cache; still one initialization; same index; no diff |
| `refuse-wrong-key-running` | wrong key | refused; consumer unchanged |
| `refuse-stale-image` | both services pinned to an absent image ID | refused; consumer unchanged; the stale ID is not pulled and the cached tag keeps its ID |
| `refuse-frozen-lockfile` | `package.json` no longer matches the lockfile | refused; consumer unchanged; lockfile bytes kept; the new cache has an attempt but no ready marker |
| `bootstrap-changed-lockfile` | committed lockfile revision | consumer replaced on a new cache initialized once; the previous ready cache is kept |
| `refuse-corrupted-cache` | the current ready marker is overwritten | refused; consumer unchanged; no reinstall; the corrupted marker is not rewritten |
| `bootstrap-new-generation` | `hack.dependencies.cache-generation` bumped | consumer replaced on a new cache; the corrupted cache is kept for inspection |

Unchanged means the same full container ID and `State.StartedAt`. CLI output and
Git-tracked files must never contain the keys or token values, and the scenario
reads only fixed container fields because the consumer's environment holds the
token. Cleanup checks exact owner and Compose project labels, and an adjacent
canary volume must survive it.

The scenario ends with one value-free line, `portable-bootstrap receipt {...}`. For
each stage it records the outcome, the consumer transition, the command duration,
stdout/stderr bytes, Git-tracked fixture bytes, the bytes in the consumer's mounted
cache and the number of owned cache volumes. It also records the pinned image
size. It contains no env values, keys, resource IDs, image IDs or paths;
`tests/e2e/portable-bootstrap-controls.ts` refuses any other shape.

```sh
HACK_E2E_CLI_BIN=./dist/hack HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 bun tests/e2e/run.ts --only=portable-bootstrap-negatives
```

Two local tests need no Docker engine. `tests/portable-bootstrap-env-refusal.test.ts`
runs the source CLI on the same fixture against a recording Docker stub: a missing
key, a wrong key and a wrong overlay key must fail before any Compose `create`,
`run`, `start` or `up`, and the correct key must reach the `deps` bootstrap first.
`tests/e2e-portable-bootstrap-controls.test.ts` covers the stage expectations,
consumer classification, worktree diff check and receipt validation.

This does not cover WU12 storage: mount and free-space admission, generation holds,
reclamation and archives. Old cache volumes are kept, never reclaimed. A stale
image here is a pinned ID that is absent locally, not a baked-tool manifest
mismatch. A pass qualifies the hosted Linux Docker runner, not native VM support or
a cloud provider.

## Pattern fixture qualification

`pattern-p01-dependency-bootstrap` (HACK-1145), `pattern-p02-portable-toolchain`
(HACK-1146) and `pattern-p07-capability-overlays` (HACK-1151) start copies of the
checked-in `examples/patterns/` fixtures against a real engine. Each catalogue card
names its scenario in `e2eScenario`, and `tests/pattern-examples.test.ts` fails when
that scenario is not registered here as Docker-tier with a duration hint.
`tests/e2e/scenarios/pattern-fixture.ts` makes the copy. It changes only the
project name, the image (the cached `oven/bun:1.4.4-slim` repository digest with
`pull_policy: never` instead of the pinned Alpine image), a declared platform
(the daemon's architecture) and exact owner labels. Commands, mounts, dependency
labels, gates and health checks stay as the fixture authored them.
Owned-container queries list, then inspect. A container that a concurrent
`hack up` recreates can disappear in between; the helper treats only a listed ID
that Docker reports missing and `docker ps` confirms absent as removed, and
fails on any other inspection error (HACK-1296).

- P01 runs a cold and a warm `hack up --json`, a linked worktree, a `bun.lock`
  change and an installer killed mid-run under a fresh generation. Every running
  consumer must read a complete payload with a ready marker and never mount the
  killed attempt's volume. That volume must stay populated but unready, a retry
  of the same generation must be refused, and a generation bump must recover.
- P02 runs the README's `hack run --profile toolchain` commands from the primary
  checkout and a linked worktree, whose `/app/.git` is a pointer to an unmounted
  `gitdir`. A failing check must exit non-zero, `sh -c "exit 7"` must return 7, and
  a pipe filter must show how filtered output hides the failure. Ordinary
  `hack down` must keep both instances' cache volumes.
- P07 runs the laptop overlay in the primary checkout and the runner overlay in a
  linked worktree. `hack env explain` must name each source file, including an
  inherited primary-local override, without printing a value. Container metadata
  must carry each overlay's keys, both APIs must reach `upstream`, `hack exec`
  with the other overlay must be refused, and no browser opener on `PATH` or in
  `BROWSER` may run.

```sh
HACK_E2E_CLI_BIN=./dist/hack HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 bun tests/e2e/run.ts --only=pattern-p01-dependency-bootstrap,pattern-p02-portable-toolchain,pattern-p07-capability-overlays
```

These are maintained gates for the hosted Linux runner, not recorded passes on
other hosts. They do not qualify the pinned Alpine image, registry access,
credential-dependent installers, cross-worktree toolchain cache reuse or a
headless machine identity.

## Compose config-hash drift (F03)

`compose-config-hash-drift` (HACK-1124) checks that `hack run` and `hack exec`
leave running containers alone after a dependency's Compose config changes.
It uses cached `alpine:3.20` with `pull_policy: never`, a private internal
network, no published ports, and Hack internal DNS/TLS turned off. `app`
depends on `dep`. After `hack up --detach`, the scenario changes only `dep`'s
environment, so only `dep`'s config hash drifts. It then runs `hack run app`,
`hack run dep`, `hack exec app` and `hack exec dep`. After each command, both
services must keep the same full container ID, `State.StartedAt`,
`RestartCount` and config-hash label, and no one-off container may remain.

`hack run` has no user `--no-deps` flag. The legacy Compose path adds
`--no-deps` when the target service is already running, and `hack exec` maps
to `docker compose exec`, which never converges services. Two positive
controls keep the check from passing vacuously. The `hack run dep` one-off
must print the drifted value while the running `dep` still prints the old
one. A final `hack up --detach` must recreate `dep` with a new ID and config
hash. Whether that converging `up` also restarts `app` is logged, not
asserted. The scenario covers the legacy Compose backend only, not the
authored native-config path or `HACK_RUNTIME_BACKEND=native`.

```sh
HACK_E2E_CLI_BIN=./dist/hack HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 bun tests/e2e/run.ts --only=compose-config-hash-drift
```

For a managed cloud environment, repeat acceptance in a fresh task restored from
the published environment. Setup-session access does not prove task access: local
listeners and the Docker socket may be restricted even when the tools restore.
Record normal-permission failures separately from passes through the provider's
supported command-approval flow. Do not loosen permissions to turn a failed
capability check into a pass, and verify that the saved startup guidance is
available to the restored task.

The fixture sets both `NO_PROXY` and `no_proxy` to
`app,db,localhost,127.0.0.1` inside its services. Cloud-injected proxy settings can
otherwise send an internal service request through an external proxy even when
service DNS and direct HTTP work. These exceptions apply only to this disposable
fixture; host and provider proxy settings remain unchanged. In a real project,
add its internal service names to the existing proxy exceptions rather than
discarding the project's other entries.

## MCP logs on real Compose (F13)

`mcp-logs-compose` (HACK-1134, HACK-1155) starts `hack mcp serve` over stdio
and calls the logs tools against a real Compose project. Every tool call runs
the CLI under test through `HACK_MCP_COMMAND`. The fixture uses cached
`alpine:3.20` with `pull_policy: never`, a private internal network, no
published ports, and Hack internal DNS/TLS turned off. Both log backends are set
to `compose`. It has three services: `ticker` prints a boot marker and then a
numbered line every 0.2 s, `quiet` prints one line, and `bulk` prints 1500
lines of 2048 four-byte emoji (about 12 MiB) and then idles.

The scenario requires these results:

- A `quiet` snapshot completes with `cutoff: null`. A `quiet` tail stops at
  `maxMs` with a `time` cutoff and only its one line.
- A `ticker` tail stops at `maxMs` with a `time` cutoff and live lines in
  order. Another stops at exactly 5 log events with an `events` cutoff.
- A `bulk` snapshot stops at 8 MiB with a `bytes` cutoff and
  `outputTruncated`. It keeps an ordered prefix of whole lines. No result
  payload may contain U+FFFD, so a split code point fails the run. Where the
  cut falls varies from run to run, so a single pass does not prove that this
  run cut inside a code point; `tests/mcp-logs-contract.test.ts` covers that
  case deterministically. The scenario's SDK client keeps its default read limit,
  so a result over that limit closes the session. `tests/mcp-tool-result-size.test.ts`
  covers the result limit without Docker.
- With `DOCKER_HOST` pointing at a missing socket, a snapshot and a tail both
  return the closed `backend_error`. The tail ends at end of stream, not at
  `maxMs`.
- `docker restart` on the exact owned `ticker` container during a tail: the
  tail still ends in one typed outcome within its bound. Lines repeated across
  the restart are logged, not asserted (see `docs/reference/mcp-logs.md`). The
  stored history then holds `BOOT 1` and `BOOT 2` once each, with ordered
  lines. A new tail streams only the new boot. A new MCP session does not
  replay lines older than the previous session's last line.
- `hack run quiet -- false` exits 1, and an `exit 7` child exits 7 with its
  output. The MCP `hack.project.run` result reports `ok: false` and
  `exitCode: 7`, and a `true` child reports `ok: true`.

Cleanup removes only containers, networks and volumes with the fixture's
owner label.

```sh
HACK_E2E_CLI_BIN=./dist/hack HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 bun tests/e2e/run.ts --only=mcp-logs-compose
```

## Native file qualification

`native-config-files` requires the current compiled CLI, its matching compiler and
cached `oven/bun:1.4.4-slim`, which is both the workload image and the cataloged
native file and storage helper image. It pins the existing image, uses no builds or published
ports, and does not pull or activate DNS/trust. The primary and two linked worktrees
deliver distinct binary configs, encrypted managed secrets and empty files through
literal dollar-containing targets and a private runtime home outside the checkout.
The actual container checks exact bytes, mode 0444, absent unset env and EROFS on
writes. Missing-key restart must refuse before a Docker tripwire. Saved down then
retires exact members despite malformed authored input and unavailable source/key;
stopping the primary must preserve both linked containers. Metadata-only baseline
checks preserve IDs, birth/running state, complete mount rows and counts without
reading container environment values.

```sh
HACK_E2E_CLI_BIN=./dist/hack HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 bun tests/e2e/run.ts --only=native-config-files
```

`native-config-file-stop-unknown` is selected explicitly and requires kept roots.
Its owned Docker wrapper runs the real stop and then waits past the CLI child
deadline. A source-free retry must stop resources while refusing retirement:
the exact pending generation, immutable reference, unchanged stop-armed journal
and material remain. The wrapper never forges a reaping receipt or changes saved
state. Expected retention is the result being qualified; there is no interface in
this slice to clear that uncertainty. Unexpected cleanup still fails the harness.

```sh
HACK_E2E_KEEP=1 HACK_E2E_CLI_BIN=./dist/hack HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 bun tests/e2e/run.ts --only=native-config-file-stop-unknown
```

These maintained scenarios are prepared source, not evidence of a successful live
run. Source/whole/CI and compiled synthetic engine acceptance remain separate.

`native-config-protected-files` is a separate explicit selector for synthetic
0444 configs and protected 0400/0600 file secrets. It requires kept fixture roots,
the exact current compiled CLI/compiler and source hashes, an explicitly pinned
Compose plugin, cached Bun/PostgreSQL images and an inherited exact-source
`HACK_E2E_PROTECTED_FILES_SLOT_RELEASED` grant. A private launcher must supply those
pins after source and artifact qualification; the selector does not manufacture
the grant or use caller Docker credentials. It publishes no ports and performs no
pulls, builds, DNS changes or trust changes.

Retained fixture inputs use only the closed file8 source subset: no worktree
policy or authored pull policy. Cached image selection is fenced independently,
and the controlled Compose bootstrap keeps its fixed `--pull never` option.
The pre-effect mode control first refuses an explicit 0444 grant on its owned
0400 source, then changes only the declaration to 0400 and must reach the
rejecting, never-forwarding Docker shim. Canonical mapper and shim controls cover
this prerequisite separately from guest/runtime acceptance.

This selector runs only retained adoption. Ordinary new-material delivery uses
`native-config-vm-files`; no host snapshot-version oracle is applied here.
Two real linked retained checkouts bind their original readonly sources, observed guest UID/GID and
0400/0600 mode, original container/bridge/volume identities and distinct SQL
markers. Guest checks compare exact synthetic bytes through private stdin, prove
access by the observed owner, EACCES for a different non-root UID, ENOENT in an
ungranted workload and EROFS for an explicitly privileged write. No original file
is chmodded; only newly created synthetic files receive their initial modes.

A closed Docker forwarder refuses the exact whole-ID start only after the real
pending receipt is durable. Source material is then withheld while shipping saved
down recovery and rollback settle the original resources. This finite interrupted
operation control does not claim guest cancellation after arbitrary parent death.
An earlier active-source control withholds only the synthetic material directory:
restart and exec must refuse with the exact state diagnostic before effects or
journal changes, then restored source incarnation must permit normal exec.
Each SQL marker is seeded once, reads survive restart, and stopping/rolling back
one checkout preserves its sibling. Saved stop/rollback precedes exact non-force
removal: every original ID, creation birth, label, mount, policy and endpoint is
rechecked; volumes also require zero consumers. Final inventory compares the
original daemon, stopped containers, networks, volume births, image IDs and tags.
Unknown effects or cleanup failures retain private captures and fail the selector.

This selector is maintained acceptance source, with live guest/adoption evidence
still required. It does not replace the existing version-1/0444 managed-file
fixtures or admit file/build/job/health/custom-network intersections.

## Native config process-policy qualification

`native-config-process-policy` is registered in the optional `docker-e2e` CI job. It needs the
current compiled CLI, matching compiler and cached `oven/bun:1.4.4-slim`; it resolves
the immutable image ID and never pulls, publishes ports, or activates DNS/trust.

```sh
HACK_E2E_CLI_BIN=./dist/hack HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 bun tests/e2e/run.ts --only=native-config-process-policy
```

The fixture observes `SIGUSR1` delivery, delayed graceful exit and forced termination
after authored grace. Persistent monotonic heartbeats distinguish grace enforcement
from merely setting a Compose field. A double-forked child is observed after adoption
by PID 1 and then after reaping by the actual init process. Failure counters and engine
restart counts prove two `on-failure` retries before a successful third start.
Readback uses the same retained volume through a separate native profile. Unsupported
resource/logging declarations, including inactive workloads, must refuse before any
engine access or lifecycle hook. These refusal controls do not qualify resource
limits, reservations, logging policy or the full advanced signals/resources corpus.

Cleanup checks exact native ownership and separately removes its captured read-only
evidence reader. An incomplete teardown fails and preserves both private roots and
recovery identities; ordinary successful cleanup remains unchanged.

The initial-observation replay reports the original query count, protocol match and
ownership outcome. Future replay refusals may also include a fixed callsite reason
for the exact hash-pinned ownership source. Only the immediate owning caller is
matched; source drift, unknown stacks and other failures report `unavailable`.
This diagnostic emits no stack, source path, identifiers, labels or reply values,
and changes no ownership decision, query or budget. It does not reproduce wall
timing, establish the original caller mode, or recover replies that were not saved.

Each replay and the startup diagnostic also report a closed member-key histogram
for the bridge the `network-member-id` predicate inspected: counts of `hex64`,
`epPrefixed` (Docker `ep-` placeholder endpoints) and `other` keys, plus the fixed
service names observed in the `restarting` state. The keys themselves are never
emitted. This evidence classifies the flake; the diagnostics do not change the guard.

The startup readiness guard follows Docker's on-failure restart: on a failing exit the
daemon releases the container's endpoint, waits a backoff, then recreates the endpoint
(keyed `ep-<endpoint>` until the sandbox joins) for the same container ID. Containers
are inspected before the bridge, and Docker does not lock the reads together. So for a
selected, non-oneoff on-failure container inspected `restarting` or `running`, startup
stays unready (never ready, never effect authority) when its bridge membership is
missing (the backoff, HACK-1279 case 2) or is one `ep-` placeholder in the first scan
(HACK-1271). A placeholder first seen in the recheck scan is admitted only for the same
container that the first scan saw by ID or as absent (HACK-1279 case 1). A placeholder
that persists from the first scan into the recheck, or one that names any other
container, still refuses with `network-member-id`. Strict and saved reads admit none of
these shapes.

The readiness deadline bounds the `running` shapes. If it passes while the last
observation was unready only because of them, one settled check follows. That check
refuses a member that is still missing or placeholdered with the original topology
predicate, so a permanently missing member cannot stay unready. The replay harness
exposes this check as mode `settled`.

## Native config routing qualification

`native-config-routing` is an optional `docker-e2e` CI scenario using the current compiled
CLI and matching config compiler. Prepare `oven/bun:1.4.4-slim` and
`lucaslorentz/caddy-docker-proxy:2.10.0-alpine` locally first; the scenario resolves
cached immutable image IDs and never pulls. It requires the existing `hack-dev`
network and refuses any running global Caddy selector before creating its fixture.
Stopped user proxy containers and the network are preserved and checked unchanged.

```sh
HACK_E2E_CLI_BIN=./dist/hack HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 bun tests/e2e/run.ts --only=native-config-routing
```

The isolated proxy publishes no host ports and uses private tmpfs mounts instead
of anonymous data/config volumes. Requests run inside the captured proxy with exact
hostname resolution and its verified public root CA, without an insecure or
app-local fallback. The scenario checks primary and OAuth alias origins, two linked
worktrees, primary domain replacement, down/up, sibling and proxy canaries, and
foreign hostname admission before engine effects. The same required scenario also
combines finite down hooks with live routing: before sees its exact retained data
and CA-valid TLS routes; after sees its own container/network/dispatch absence while
its claims remain held. A known after-hook exit 17 keeps the stop pending and claims
held until explicit saved recovery skips the hooks. A later successful stop retires
only the primary claims. Both modes check unchanged sibling container/network IDs,
generation, data, volume creation and TLS routes; saved-source drift refuses before
hooks or teardown. Before each down, a valid managed host value is refreshed after up; both hook
phases must receive that new value while guest values remain unchanged. In-flight
env changes are separately covered by source-CLI before/after regressions with a
controlled engine stand-in; this Docker fixture does not claim to exercise that race.
Unknown hook completion is covered by the separate generation regressions; this
fixture does not create an unrecoverable orphan to simulate it.
It retires native routes and claims before removing only its exact owned proxy.
This proves same-engine Caddy
routing and fixture CA TLS; host DNS, system trust and browser access remain separate
acceptance gates. If owned teardown is incomplete, the scenario fails and retains
both fixture roots and a private identity receipt for recovery. Successful cleanup
keeps the normal harness behavior. `HACK_E2E_KEEP=1` also keeps fixtures for debugging
when an earlier assertion fails but owned teardown succeeds.

## Routed conversion through the global proxy

`config-adopt-routed` is a `docker-e2e` scenario for the conversion the desktop
app's Convert action runs on a routed Compose-format project that `hack up`
started (HACK-2967). With the Compose backend and the scenario's own
`HACK_HOME`, it runs `global install`, exports that home's local CA with
`global ca --print` and places a trust bundle beside it, then runs `up`. It
checks that both containers record the project's Compose file followed by
Hack's internal override, `compose-overrides/<project>-<digest>/@base.yml` in
that home, and that both carry the read-only CA and bundle mounts that
override adds (HACK-2982). The
import preview refuses a Caddy route by design (exit 1) and must match
`tests/fixtures/config-adopt-routed/import-preview.json`; the adoption preview
with `--stop` must be complete (exit 0). Both previews must leave the tree
unchanged.

The scenario then converts with `config adopt --stop`, runs `up`, checks that
the original containers were kept, and requests the route over HTTPS through
the published proxy port with `curl --resolve`, verifying TLS against the
exported CA. After `down` it appends one byte to the internal
override: the next `up` must refuse, name
`compose-overrides/<project>/@base.yml` and point to
`hack config adopt --rollback`. That rollback must then succeed with the file
still changed, and every file outside `.git` must be byte-identical to the
pre-adoption snapshot apart from the adoption record.

The scenario logs each command's exit code and wall time. Publication and
rollback of a routed adoption each run under a fixed 60-second proof clock
when `hack config adopt` is the caller, so a slow engine shows in those lines
before it shows as a refusal.

The CA is exported before `up` on purpose: a machine where Hack is installed
has it, `hack up` then mounts it into each service through the internal
override, and adoption used to refuse containers with those mounts. The
scenario writes the bundle itself, as a copy of the CA, because
`hack global trust` would change the host's trust store. It does not cover a
project started before the CA was exported, a storage-only project or a second
Hack home.

It runs on Linux only: `global install` also bootstraps host DNS, which on
macOS writes Homebrew's dnsmasq config outside `HACK_HOME`, while on Linux
without a prompt it only reports the plan. It skips when `DOCKER_CONTEXT` is set
(the CLI never receives it) and when the engine already has a `hack-dev-proxy`
container or data volume, because it installs and removes its own proxy. Cleanup removes the
fixture's containers, volume and network and the proxy containers and volume;
the shared `hack-dev` network stays. It needs free host ports 80 and 443, so run
it on a clean runner rather than a machine whose proxy ports are taken:

```sh
HACK_E2E_CLI_BIN=./dist/hack HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 bun tests/e2e/run.ts --only=config-adopt-routed
```

## Domain migration routing qualification

The local `domain-migration-files` scenario checks the real CLI with both default
and native backend selections. It verifies preview, old/new alias coexistence,
refusal to overwrite a later edit, and exact-byte rollback. Runtime tripwires
fail the scenario if Docker or the selected native binary is invoked. This
offline check does not prove running routes, retained volumes, DNS or TLS.

The `domain-migration` scenario belongs to the separate `host-ingress` tier and is
excluded from the default local/Docker suite. Select it explicitly with
`--only=domain-migration`; missing prerequisites then fail the run rather than skip.
Docker skip enforcement remains unchanged for the portable Docker tier.

This scenario requires `HACK_E2E_DOMAIN_ROUTING=1`,
a locally installed `node:24.22.1-bookworm-slim` image, existing Caddy ingress on
`hack-dev`, and its exported public CA (default `~/.hack/caddy/pki/caddy-local-authority.crt`,
override with `HACK_E2E_DOMAIN_CA`). It makes no global DNS or trust changes.
Build the current host CLI first with `bun run build`.

```sh
HACK_E2E_CLI_BIN=./dist/hack HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 HACK_E2E_DOMAIN_ROUTING=1 bun tests/e2e/run.ts --only=domain-migration
```

By default, probes use `--resolve` with the published localhost ingress
(`HACK_E2E_DOMAIN_INGRESS` overrides `127.0.0.1`). This proves old/new/branch route
responses and TLS, including a separate `/usr/bin/curl` probe without a CA override;
it does not prove host DNS or browser permission. Both probes use `/usr/bin/curl`
to qualify the macOS system client rather than an arbitrary PATH installation.
Both probes check the exact fixture
container identity. The scenario uses isolated Hack state, retains legacy routes,
and verifies owned containers and networks are gone after Hack-managed teardown.

After the operator has configured native DNS, add `HACK_E2E_DOMAIN_DNS=1` to the
same command. That mode omits `--resolve` from **both** probes and requires native
hostname resolution and trusted TLS for every old/new/branch name. It never falls
back to explicit address resolution. Browser permission still requires separate
verification.

## Isolation model (HACK_HOME)

Every CLI invocation runs with `HACK_HOME=<fresh tempdir>` plus
`HACK_NO_INTERACTIVE=1`, `NO_COLOR=1`,
`TERM=dumb`, and stdin closed. Global state (projects registry, global
config) must land under `HACK_HOME`, never under the real `~/.hack`.

Because the CLI must honor `HACK_HOME` for this to be safe, the runner
executes a fail-fast canary before any scenario:

1. **Probe A (read-only)** — `hack config get --global name` with `HACK_HOME`
   set; the CLI must report its global-config path under the temp dir. If it
   doesn't, `HACK_HOME` is not honored and the whole run aborts (exit 2)
   without writing anything.
2. **Probe B (write)** — a throwaway canary project is registered via
   `hack config get name`; the canary name must NOT appear in the real
   `~/.hack/projects.json` afterwards (the entry is removed best-effort if it
   does — a targeted removal, so concurrent legitimate registry writes are
   never clobbered) and a `projects.json` containing the canary must appear
   under `HACK_HOME`.

If the canary fails, fix the `HACK_HOME` override seam
(`src/lib/config-paths.ts`, `src/lib/projects-registry.ts`) before trusting
any e2e result.

### launchd guard (HACK-1313)

`HOME` stays real in this harness, so the user's hackd launchd service and its
plist (`~/Library/LaunchAgents/dance.hack.hackd.plist`) are within reach. A
`hack daemon start` under a temp `HACK_HOME` once rewrote that plist to log
into a deleted temp directory and kickstarted the real service. Three layers
stop that now:

1. The CLI never manages launchd for an isolated `HACK_HOME`
   (`resolveLaunchdAccess` in `src/daemon/launchd.ts`). It starts hackd
   directly under `HACK_HOME` instead.
2. `buildCliEnv` sets `HACK_LAUNCHD_DISABLE=1`, removes the isolated-home
   opt-in, and puts a `launchctl` shim first on `PATH`. A scenario's `env`
   cannot override these. The shim refuses (exit 1) any call that names the
   hackd service and records only its verb. Other `launchctl` calls pass
   through to `/bin/launchctl`.
3. `run.ts` records the real plist's SHA-256 and mtime before the isolation
   canary and compares them after the last scenario. It never prints the
   plist's contents. A changed fingerprint or any refused shim call sets exit
   code 2. A `hack daemon install` you run outside the suite during the run
   also trips this check.

### Daemon guard (HACK-1696)

`hack doctor --fix` and `hack doctor --migrate-env-config` run
`hack daemon start` with or without a TTY, so `HACK_NO_INTERACTIVE=1` does not
stop them. `hack global up` does the same after its Docker check when
`daemon.autoStart` is on. The command comes from `resolveHackInvocation`:
`HACK_MCP_COMMAND`, then the first `hack` on `PATH`, then the running CLI, so
taking `hack` off `PATH` does not prevent a start. That daemon does not exit
when its scenario does. `buildCliEnv` and `privateCliEnv` therefore set
`HACK_DAEMON_AUTOSTART_DISABLE=1`. An explicit `hack daemon start` still works.
A test that needs the implicit start opts in and stops what it starts:
`agent-surface-freeze` passes `0` and runs `hack daemon stop` when it finishes,
and `privateCliEnv` callers pass `undefined`. A harness outside these helpers
sets the variable itself.

The variable does not cover `hack gateway enable` or `hack gateway setup`, which
start a daemon as part of the command. `tests/gateway-e2e.test.ts` needs
`HACK_GATEWAY_E2E=1` to run.

## Tiers

- **Tier 1 (`local`)** — runs everywhere; no docker needed:
  `automation-check`, `init`, `env-secrets`, `worktree-secrets`,
  `worktree-registry`, `worktree-branch-default`, `agent-docs-sync`,
  `agent-surface-freeze`, `doctor` (doctor tolerates missing docker — it must
  report, not crash), and `lifecycle-session-recovery`. The lifecycle recovery
  scenario skips when tmux is unavailable unless `HACK_E2E_REQUIRE_TMUX=1`
  makes that capability mandatory (as it is in the dedicated Docker/tmux CI
  job).
- **Tier 2 (`docker`)** — opt-in via `HACK_E2E_DOCKER=1`; requires a running
  docker daemon, the machine's global `hack-dev` network (`hack global
  install`), and pulls `oven/bun:1`: `cache-prune`, `up-down`,
  `lifecycle-host-process`, `worktree-parallel-up`. When docker or the network
  is missing these SKIP with a reason instead of failing. Lifecycle host
  processes only start via `hack up` (no standalone lifecycle command), which
  is why that scenario is tier 2. After `down`, the lifecycle scenarios
  check for live members of the recorded process groups. An exited process
  can still answer a signal-zero probe while its parent is reaping it.

## Agent surface freeze

`agent-surface-freeze` is the negative control for surprise agent config
writes (HACK-1124, HACK-1132, HACK-1155). It seeds a scenario-owned HOME with
sentinel client config (`~/.claude/settings.json`, `~/.claude.json`,
`~/.claude/skills/`, `~/.codex/config.toml`, `~/.codex/skills/`,
`~/.cursor/mcp.json`, `~/.cursor/rules/`, `~/.ai/skills/`, including stale
`hack-cli` copies). It also commits customized `AGENTS.md`, `CLAUDE.md`,
`.cursor/rules/hack.mdc`, `.codex/skills/hack-cli/SKILL.md`,
`.claude/settings.local.json` and `.mcp.json` into two fixtures. It then runs
`init --auto`, `init --auto --compose --with codex`, `agent prime`,
`agent prime --check`, `agent onboard`, `agent patterns`, `doctor --json`,
`doctor --fix --no-interactive`, `setup sync --check`, refresh-only
`setup sync --all-scopes`, the read-only `setup migrate --all-scopes` preview,
and `setup migrate --all-scopes --apply --skip-plugin-check all` twice each
(`setup sync --check` exits 1 because the customized files are reported as
preserved; the migration apply exits 0 and removes nothing because no seeded
file is Hack-owned). After
every run it requires byte-identical hashes for those trees, no new entries
under them, and `git status` changes only under `.hack/`. Each command must
also exit with its expected code, so a usage error cannot pass as "no write".

Every call sets `HOME` and `HACK_HOME` to scenario temp dirs, so the
contributor's real HOME is never read or written. `DOCKER_HOST` points at a
missing socket and `HACK_MUTAGEN_PATH` at a stub. This keeps
`doctor --fix` free of Docker and network effects even on a Docker CI shard.
The scenario stops the isolated hackd that `doctor --fix` starts. The positive
control, an explicit `setup agents --agents-md`, must change exactly
`AGENTS.md`.

## Fixture

`fixture.ts` scaffolds, per scenario, a fresh git repo with:

- root `package.json` (workspaces `apps/*`, `packages/*`) + `turbo.json`
- `apps/web` / `apps/api` — `Bun.serve` servers ("ok web" / JSON) with
  Dockerfiles; compose runs them via `oven/bun:1` + volume mount (no build
  step) for speed
- `packages/shared` — tiny ts lib consumed by both apps (relative import so
  containers need no `bun install`)
- optional `.hack/` (hack.config.json, docker-compose.yml with caddy labels
  `caddy` / `caddy.reverse_proxy` / `caddy.tls=internal` on the `hack-dev`
  network, `hack.env.default.yaml`) following `src/templates.ts`; project
  name/dev_host are random (`e2e-<hex>.hack`) so runs can never collide with
  real projects
- helpers for linked worktrees (`git worktree add`) and commits

## Cleanup guarantees

- Per scenario, the fixture temp root and the `HACK_HOME` temp dir are
  removed in a `finally` (skip with `HACK_E2E_KEEP=1`).
- Docker scenarios run `hack down` (primary + branch instances) AND a raw
  `docker compose -p <project> down --volumes --remove-orphans` sweep in
  their own `finally`, keyed by the random fixture name (`<name>` and
  `<name>--<branch>`, the CLI's branch-instance project name).
- Every fixture name the run generates is recorded as owned
  (`docker-ownership.ts`), with a per-process journal under
  `$TMPDIR/hack-e2e-ownership/` (override: `HACK_E2E_OWNERSHIP_DIR`). Only
  Compose resources whose `com.docker.compose.project` label is an owned
  name, or `<owned name>--<branch>`, are ever removed; nothing is pruned, and
  fixtures from other concurrent runs are left alone.
- Network leak check: after each docker scenario the harness lists the
  scenario's owned networks. Any network left after the scenario's own
  cleanup FAILS the scenario; the harness then removes the scenario's owned
  containers, networks and volumes and verifies the networks are gone. The
  run prints `fixture networks: before=N after=M left by this run=K` and
  exits 1 if `K > 0`.
- Interrupts: SIGINT/SIGTERM/SIGHUP sweep the run's owned resources before
  exiting. A run killed with SIGKILL leaves its journal behind; the next
  docker run reclaims the journal's resources once that process is gone.
- The canary restores the real registry snapshot best-effort if a leak is
  ever detected (and aborts the run).

## Adding a scenario

1. Create `tests/e2e/scenarios/<name>.ts` exporting a `Scenario`
   (`name`, `tier`, `summary`, `run(ctx)`); files must NOT end in `.test.ts`
   (the unit runner globs `tests/**/*.test.ts`).
2. Use `ctx.cli({ args, cwd })` for every CLI call (isolation is applied for
   you), `expect`/`expectExit`/`extractJsonObject` from `harness.ts` for
   assertions, and `ctx.skip("reason")` for legitimate environment gaps.
3. Build fixtures with `createMonorepoFixture` under `ctx.tempRoot`.
4. Register it in the `ALL_SCENARIOS` list in `run.ts`.
5. Docker scenarios: call `requireDockerPreconditions` first and wrap the
   body in `try/finally` with `downBestEffort`.

## Native build acceptance

`native-config-build` is an optional `docker-e2e` CI scenario using the cached
`oven/bun:1.4.4-slim` base and the current compiled CLI/compiler. Its native-only
project builds a selected multistage target through a checkout-anchored context
with literal dollar characters and a context-relative nested Dockerfile. A second
job qualifies the default Dockerfile. Actual profile/argv, completed-job readiness,
changed COPY inputs under `pull_policy: "build"`, and retained data are checked.
The default-Dockerfile job omits the policy: changed COPY inputs must still reuse
its original image and marker. Exact workload image IDs independently require
that reuse and the explicit builder's changed image. This proves build decisions,
not BuildKit cache efficiency or cache reclamation.

Build arguments, platform(s), additional contexts, cache import/export, no-cache,
build pull/network options, secrets and SSH remain unsupported. Active and inactive
declarations require their exact compiler diagnostic and a separate redacted `up`
refusal before hook or Docker tripwires. This scenario qualifies the existing basic
build subset; it does not close the full advanced-build corpus requirement.

Cleanup checks captured full image IDs, fixed Dockerfile fixture labels, exclusive
generated tags and baseline absence before ID-only non-forced removal with
`--no-prune`. A generated repository's self-digest is accepted only when its hash
equals that inspected full image ID; foreign repositories or mismatched digests
still refuse cleanup. The cached base and preexisting images remain.
An already absent superseded image receives no deletion: two successful full
inventories must prove the same pinned daemon, baseline continuity, old-ID
absence and its verified current owned replacement. Current-image verification
and removal remain unchanged. Ordinary builder cache is recorded before/after
and retained; there is no general cache prune or cache
reclamation claim. Failed exact cleanup retains the private fixture and recovery
identities. Host DNS/trust, registry network denial and advanced builder features
are separate gates.

The protected-file selector admits Darwin's exact root-owned `/usr/bin/git` with
positive shared system link count, while every private artifact and alternate Git
selection remains single-link. It pins and rechecks that exact link count, owner
IDs, physical path, mode, inode and bytes throughout the attempt. This prerequisite
does not add engine authority or prove guest/lifecycle acceptance.

After Compose startup, the readiness caller and prepared effect guard re-read an
owner-issued `network-member-id` refusal in a two-second retry window (HACK-2141).
Each acquisition keeps its normal probe timeout, so a final acquisition may finish
later. Every returned result still passes the original complete ownership policy;
an unresolved placeholder never authorizes an effect or readiness. A placeholder
that persists, or resolves to a foreign container, remains refused. Other ownership
and probe failures are returned immediately. The existing strict/saved observation
functions retain their immediate refusal semantics.

`native-compose-endpoint-settlement` complements the full process-policy scenario
with 50 fresh image-only `--profile exercise up`/`down` cycles in CI. Each cycle
starts three ordinary services plus one service that exits 17 twice before
staying running. Independent Docker inspections require four new immutable IDs,
the exact fixture owner, running state, and a retry count of two; cleanup must
leave no selected containers or networks. A pending readiness probe timeout still
fails the scenario. Its cleanup uses `down --recover` on the same isolated project
and checks for remaining containers and networks. No ports, shared networks, persistent
storage, host mounts, DNS or trust are declared. Locally,
`HACK_E2E_ENDPOINT_SETTLE_RUNS=1..50` bounds a shorter debugging run; acceptance
uses the default 50.

The [compiled startup comparison](rust-cli-native-start.sh) injects stalls
into a simulated Docker client for both executables. It checks retry counts,
fresh inventory reads, owner drift, cancellation, a nonzero read exit and
explicit recovery without replaying Compose. The retry diagnostics include
the read, elapsed and remaining milliseconds, attempt number and up to eight
short IDs or volume fingerprints. A timeout between reads has no child details.
This comparison and the live 50-cycle scenario cover different failure modes.

![Endpoint settlement](../../docs/diagrams/compose-endpoint-settlement.svg)

[Diagram source](../../docs/diagrams/compose-endpoint-settlement.mmd).

### Short Compose initializer

`compose-short-oneshot` runs an unlabelled `restart: "no"` initializer behind
`depends_on` on an isolated internal bridge. Each detached `up` changes the job's
configuration, requires a new container ID, and independently verifies its real
start, exit zero and duration below one second. CI runs three repetitions. For the
50-run acceptance loop, use:

```sh
HACK_E2E_DOCKER=1 HACK_E2E_REQUIRE_DOCKER=1 HACK_E2E_COMPOSE_ONESHOT_RUNS=50 bun tests/e2e/run.ts --only=compose-short-oneshot
```

The scenario uses cached `alpine:3.20`, exercises the current-source CLI (or
`HACK_E2E_CLI_BIN`), and tears down its fixture before the harness checks for leaks.

## Compose release sweep

On a disposable Docker host with Bun pinned by `package.json`, tmux, and the
usual Docker E2E prerequisites, build the exact revision with `bun run build`
and `bun run build:config-compiler`. Cache `alpine:3.20` with
`docker pull alpine:3.20`, then run:

```sh
bash scripts/check-compose-upgrade-sweep.sh
```

The script stops on the first failure or skip. Each of its ten independent
invocations exercises plain foreground shutdown, graceful lifecycle cleanup,
and repeated interruption during forced lifecycle cleanup. It checks exit 130,
container retirement and owned runtime state through the existing scenario.
The final SDK run checks the 8 MiB cutoff and typed outcomes against Compose.
Keep the revision, CLI digest and complete output together.

On macOS a long absolute `TMPDIR` can prevent Docker from opening its CLI
plugin control socket. In a disposable scratch checkout, run the sweep with
`TMPDIR=.` to use short relative socket addresses and keep files in scratch.

Enable the Compose qualification trial on CI dispatches for the same ref:

```sh
gh workflow run ci.yml --repo hack-dance/hack --ref "$qualification_ref" -f compose_upgrade_trial=true
```

Record distinct run IDs and verify each run's head SHA and
`compose-upgrade-trial` job. Each trial requires three SIGINT passes and a real
MCP SDK pass. Missing jobs, skips, and runs built from another revision do not
count. Capture the local and hosted results independently. The dispatch adds the Compose trial to
the ordinary CI run, which retains its required checks.
