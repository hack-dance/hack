# Pull-request CI evidence

> Contributor reference: this page documents Hack's internal pull-request CI selection policy for contributors rather than end-user CLI documentation.

A PR uses a light tier by default: typecheck, lint/privacy, secret scan, docs
checks when relevant, and selected Linux unit files on four Linux shards. It normally defers
macOS, Docker E2E and state models. Ready PRs changing CLI
source (`src/`, `index.ts`, `packages/cli/`) retain the existing Linux x64
Config compiler job, including its release build and relocated CLI acceptance.
This deliberately covers activity recording, HOME writes, output envelopes and
refusals through any shared CLI source, rather than maintaining a fragile list
of lifecycle helpers. Changes to acceptance scripts retain that job through the
protected-script full-tier rule. Unrelated test/docs PRs retain the lighter tier.
Ready Rust-input PRs retain the Linux Candidate core leg and both Linux compiler
hosts (including Rust checks); macOS stays in the heavy tier. This covers
non-Markdown inputs under runtime-core/config-compiler (including pins, fixtures
and generated data), plus all relay-guest inputs. Ready PRs that
change protected CI inputs (including workflows, selectors, scripts, suite helpers,
manifests, lockfiles and Rust toolchains) automatically run the full Linux,
Docker, state-model and build tiers. They defer macOS to the `next` integration
run unless labeled `ci:mac` or `ci:full`. This macOS rule applies to every PR
whose base is not `main`, including missing diffs or unavailable base policy.
A ready PR that changes a
non-Markdown file under `packages/hack-vmm/`, `packages/hack-image-store/` or
`packages/hack-vm-protocol/` runs the guest-protocol job on both Ubuntu and
macOS (the `guest_macos` output).

Ready PRs and scoped `next` pushes that change `native-authored-*` files in
`src/backends/`, `src/lib/`, `tests/`, `tests/helpers/` or `tests/fixtures/`
include all `tests/native-authored-*` files from the macOS test pool.
An otherwise light PR
runs them together on `test shard 1/8` and retains the four Linux shards.
The ordinary Mac tier splits them across its regular shards. Both use the same
per-file runner and required `test` check. This selection leaves compiler hosts,
Candidate core, guest-protocol and Docker unchanged. Drafts stay light.
Ready PRs targeting `main` retain the full tier, including the Intel compiler.
Linux unit-test preflight still prepares its matching compiler. The last Linux
shard lists selected macOS
files in its summary as **deferred to the integration run**, before typecheck or
tests can fail. A green test check qualifies only the tests actually run.

| Ready PR into `next` | Docker qualification |
| --- | --- |
| Nonempty diff limited to the model registry, `tests/models/**`, `docs/**`, and files other than `Cargo.toml` and `Cargo.lock` in `packages/runtime-core/`, `hack-vmm/`, `hack-vm-protocol/`, `hack-vm-agent/` and `hack-image-store/` (`packages/runtime-core/Cargo.lock` is also allowed) | Skip Docker E2E, runtime images and Linux process lifetime |
| Any other changed path, including a `Cargo.toml` in those crates | Follow the existing scope policy |
| `ci:e2e` or `ci:full` | Follow the label's existing qualification policy |

The exception leaves the compiler, candidate, state-model, build and docs
selections under the existing policy. The workflow checks both sides of
renames. Integration pushes continue to qualify Docker under the existing
push policy. `dist/hack` links `runtime-core`, `hack-vmm` and `hack-vm-protocol`,
so a `next` push that changes their non-test, non-Markdown files runs the Docker
tier even when nothing else changed. `ci:e2e` does the same on a ready PR. The static guard tests stay selected in the Linux pool for
ordinary PRs; they run in both pools.
The task-catalog guard checks recipe provenance digests in `.hack/tasks.json`
against the checkout.

Both required names, test and docs site, always report. The named Docker fan-in
passes an expected out-of-scope skip. Adding ci:mac enables the selected macOS
unit pool and native host jobs under their usual input gates; ci:e2e enables the
Docker/runtime-image/lifetime tier under its usual gates. The labels combine.
ci:full selects every unit file and ordinary native/Docker tier, state models and
build smoke. Ordinary `next` pushes and PRs into `next` omit the Intel compiler;
`main` PRs/pushes and explicit full dispatches retain it. Removing a label restores
the default tier, including the protected-input and `main` exceptions. A selector
fallback alone widens files; the independent shell guard also enables full
Linux/Docker/build tiers, with macOS selected separately as described above.
Adding/removing labels, pushing, changing readiness or retargeting recomputes
scope; metadata edits can cancel the active run.

The required `test` fan-in also depends on `config-compiler` and
`linux-process-lifetime`. Every selected compiler host must succeed; its planned
out-of-scope skip passes. When native tiers are selected, the required check
also waits for their macOS compiler hosts, including Intel on release/full-main
runs. When that
tier is enabled, failure, cancellation, missing results or an unexpected skip
fails `test`, even when every unit shard passed. Its planned out-of-scope skip
passes. Branch rules are unchanged.

Drafts keep the same deferrals even when labeled and both fan-ins fail with
skipped: draft. GitHub accepts skipped required jobs, so a skipped job alone is
not merge protection. Marking ready recomputes the default or labeled plan. Linux
results never qualify deferred macOS evidence.

## Selection and uncertainty

`scripts/ci-test-selection.ts` parses module syntax without executing it. A test
runs when it changed or when any module it imports transitively changed. The
graph follows relative imports, re-exports, literal dynamic imports, CommonJS
imports and the current root/workspace path aliases. Unknown aliases, unresolved
local imports and computed imports keep their dependent tests in the always-run
set. External dependency changes are covered by the lockfile/manifest fallback.
Suite preloads are implicit dependencies: changing one or a module it imports
transitively selects every test. Unresolved preload dependencies also select all.

The always-run set also includes source readers and subprocess-based test
support, contract/protocol/transport/schema/DTO/compatibility tests, source,
wiring, reference and generation checks, and the reasoned exceptions in
`ALWAYS_RUN_TESTS`. Source-reader detection deliberately includes fixture-only
reads: false positives spend minutes rather than omit evidence. Tests that read
docs, CLI reference, environment matrices or generated files must remain in this
set. Add an explicit exception whenever a new observation cannot be recognized
by the source-reader rules. A documentation-only change classifies source-reader
tests from their source text and does not parse their import graphs. Suite
preloads still parse, including source-reader preloads, so their imported
production modules keep the full-set rule.

Tests also always run when an imported source module refers to the CLI entry
point or built binary, launches a process, uses Bun shell execution or creates
a worker. These runtime edges can observe the whole CLI without importing it.
Aliases of the standard process, worker and Bun shell APIs are conservative.

On PRs, CI executes policy code and dependencies from the base commit, with the
merge checkout supplied only as data. A separate shell rule in the workflow
forces the full set for policy/scripts, workflows, suite helpers, lockfiles,
package manifests and selector configuration. `next` pushes use the same trusted
policy from `event.before`, with the new checkout supplied as data. A missing,
zero, unavailable or non-ancestor base forces full. The base must also have a
successful completed `next` push CI run: missing, running, failed or cancelled
predecessors and API errors force full, so supersession cannot lose coverage.
If the base predates the selector, bootstrap selects the full set. The independent
shell applies PR tiers after either policy path, including old base policies.
On ready PRs its full guard also enables Linux native hosts, Docker, state
models and build smoke. The guest-protocol and native-authored exceptions above
also apply when a ready PR changes protected files alongside those paths.
Draft fan-ins fail and keep heavy tiers disabled.
The `resource_e2e` output enables the dedicated Ubuntu Docker resource
inventory and desktop CLI contract job on full plans and changes to the
resource implementation, desktop resource files, or Docker inventory test.
The required `test` fan-in accepts success when enabled and a skip when
disabled. This job runs independently of the broader Docker suite.

The `build_smoke` output enables the state models and `CLI build smoke`, a Linux
job that builds the CLI and the release archive. `test` applies the same
success-or-planned-skip rule to it, and the prerelease check requires it by name.

No PR install script executes while computing scope. The base archive supplies
the working directory, Bun configuration and dependency lockfile for the policy.
PR metadata edits do not start CI. After retargeting, push a new revision or
close and reopen the PR to qualify it against the new base. Readiness and
push events still start runs. A new PR head cancels the active run. Same-head
events queue behind it, and GitHub keeps at most one pending run per PR.

Merge queue requests qualify GitHub’s combined commit with the full Linux
unit pool, compiler hosts, candidate, Docker, build smoke, models and docs.
macOS coverage stays with the PR and integration policies. When Linux shard 8
is scheduled, the Linux jobs split the full list in
`scripts/test-shard-symlink-temp-files.json` by estimated duration, even on
PRs that select a subset of tests. Each listed file runs once on Linux with a
symlinked `TMPDIR`. The regular Linux steps omit those files. If shard 8 is
absent, Linux keeps its regular assignment. macOS keeps its regular assignment
in either case. Each shard reports one result per executed file and saves
separate timing files for its regular and symlinked runs. The required `test`
check waits for the whole matrix.

Config, lockfiles, manifests, workflows, scripts, fixtures, scenario/model data,
Rust/guest inputs, unknown paths and deleted modules select the full unit set.
An empty or unavailable diff does too. Documentation Markdown still runs the
always-run set. These rules intentionally sacrifice some savings when a graph
cannot represent a dependency.

Selected files retain their macOS/Linux pools. The deferral summary lists
selected Mac paths left for integration. It excludes the native-authored
Mac tests when shard 1 already runs them.
Integration pushes, ready PRs into main and ready PRs labeled ci:mac or ci:full
admit macOS shards when their selected pool is nonempty. Full discovery and
independent Git enumeration still agree before filtering. Duplicate/unknown
selections fail. Every selected file runs exactly
once per active host pool or is explicitly deferred. `BOTH_POOL_FILES` deliberately
runs the named daemon files on both hosts so Linux-only cases are exercised too.
It also runs the three CI selection policy tests (`tests/ci-change-scope.test.ts`,
`tests/ci-test-selection.test.ts` and `tests/ci-trusted-policy.test.ts`) on Linux,
so a PR that changes the policy runs them before merge. The duration table budgets
about 42 Linux seconds for the three.
It also runs the portable `open --json` subprocess contract in
`tests/local-network-hint.test.ts` on light PRs' Linux shards, while preserving
its macOS hint checks in the macOS pool. A change to CLI commands or shared
output modules therefore checks this contract before integration. This adds no
macOS minutes per PR; the duration table budgets about four Linux seconds when
the file is selected. `DOCTOR_OUTPUT_TESTS` does the same for the Doctor test
files that would otherwise run only on macOS: a pull request that adds or
rewords a Doctor row runs every Doctor test on its Linux shards, where the cases
that need macOS skip themselves. Together they take about two Linux minutes when
all are selected, most of it in `tests/doctor-fix-noninteractive.test.ts`. A
test fails when a Doctor test file would run only on macOS.
`tests/native-compose-up-usage.test.ts` is listed for the same reason: it holds
the usage errors of `up`, `restart`, `down` and `ps` for a native-format project
on the Compose backend, which need no engine, and takes about ten Linux seconds.
`tests/native-compose-engine-reads.test.ts` is listed for the opposite reason:
the platform pattern would keep it on Linux, and its direct Engine API reads on
a Unix socket also have to hold on macOS, where a Docker context is the usual
selection.
`tests/native-compose-storage-docker-client.test.ts` runs on both hosts for a
different reason: each host's C compiler builds the fake Docker client of the
storage command fixture, storage command tests of both pools use that client,
and this file holds it to the shell client it replaces. It takes about a second.
The
deferral report separates files already run on Linux
from files awaiting all execution; both still await macOS qualification.
Each file retains its suite
working directory and Bun preload.

### Which pool a test file runs in

The pool of a test file is stated in `scripts/test-pools.json` and nowhere else.
The planner looks the file up. It reads no test source for this, so a word in a
comment or a string cannot move a test, and a file changes pool only when the
table changes in the same diff. A file the table does not name runs in the Linux
pool.

| Part of the table | Pool | What it lists |
| --- | --- | --- |
| `macos_platform` | macOS | Files whose code reads the host platform (`process.platform`, `platform()` of `node:os`), in the file or in a test helper function it imports |
| `macos_cli_paths` | macOS | Files that start the CLI and assert on a path, a link or a file mode. Such tests have found Mac-only failures (a temp folder behind a symlink, a volume that ignores case) without naming a platform |
| `macos_stated` | macOS | Files that need macOS for a reason the code does not show, each with the reason |
| `linux_stated` | Linux | Files the two rules above would keep on macOS that run on Linux all the same, each with the reason |
| `macos_unreviewed` | macOS | Files an earlier word match kept on macOS that nobody has checked since. Removing an entry sends the file to Linux. Do not add entries |
| `linux_unreviewed` | Linux | Files the CLI rule would keep on macOS that ran only on Linux before the table existed. Do not add entries; a new file gets a reason in `linux_stated` |

`tests/test-pools.test.ts` runs on every pull request and compares the table
with the code. It parses the test files with the TypeScript compiler, so only
code counts, and it follows imports through test helpers by name: a helper
module with one platform-gated function gates only the tests that import that
function. A new test file that reads the platform, or that starts the CLI and
asserts on a path, fails this test until it is listed. The failure names the
file, the place in code and the exact line to add or remove. A file with no such
code that still needs macOS goes in `macos_stated`.

```bash
bun scripts/test-pool-scan.ts          # print what the table lacks
bun scripts/test-pool-scan.ts --write  # rewrite the two scanned parts
```

The two scanned parts are a record of the code. The other four are decisions:
review a diff that moves a file out of a macOS part as a loss of macOS coverage
for that file.

On macOS the temp folder is behind a symlink. Linux uses a dedicated
symlinked `TMPDIR` step for these cases. When a file that asserts on a link, a
file mode or a path leaves the macOS pool, add it to
`scripts/test-shard-symlink-temp-files.json`. The files that left the macOS pool
when the table was introduced and make such an assertion are in that list.
A file whose fixture resolves its temp root (`realpath`) before it builds any
path may stay off that list. Its `linux_stated` reason says so. The planner
balances the fixed list independently of the regular files. Shards 5 through 8
normally share it. If only shard 8 runs on Linux, it runs the whole list.

The candidate job follows its crate, its config-compiler path dependency, guest, launcher, helper/toolchain and CI
inputs. The compiler's native host matrix follows its crate/build/toolchain/CI
inputs. CLI source changes retain Linux x64 compiler acceptance even when
macOS is deferred. These are job
input gates, separate from the unit import graph.

The relocated CLI check adds one Linux x64 Config compiler job and no extra
Mac job. A change to the native-authored files above can still require the
focused Mac shard. A Linux measurement
on the 5002cf87 base with Bun 1.4.4 and Rust 1.97.1 took 59.5 seconds for the
eight relocated CLI scripts, 0.7 seconds for the CLI build, and 41.9 seconds for
compiler preparation with cached dependencies (102.1 seconds combined). These
are component timings, not the whole hosted lane: that job also runs schema,
transport/unit and release-install checks plus setup. Its separate release-install
check needs host sandbox privileges and is verified in hosted CI. The lead's
Mac batch reported roughly 80 seconds for all nine acceptance scripts once the
release build exists; that is Mac evidence, separate from this Linux measurement.

The Intel compiler lane runs on ready PRs into `main`, `main` pushes and explicit
full dispatches. Native-tier PRs into `next` and ordinary `next` integration runs
retain ARM macOS and both Linux compiler hosts. Intel-specific regressions on
`next` therefore surface during release qualification; the
prerelease gate requires that lane explicitly. macOS ARM qualification remains
separate from candidate tests because their repeated setup is small compared with
the compiler's transport and bundle checks.

`next` pushes share a non-cancelling concurrency group: the active run finishes,
including jobs waiting for macOS capacity. GitHub retains at most one pending run;
a newer push replaces that pending run, so intermediate revisions may not run.
As described above, a cancelled or missing predecessor forces full selection,
so replacing a pending run cannot omit its merged changes from coverage.
After one batch merges, the lead makes no further merge until a `next` run
completes, unless the batch verifier ran the same checks on the combined tree.
A cancelled or merely queued run does not satisfy that rule. The existing
non-cancelling workflow group protects the active run, but GitHub can replace
pending runs, so it cannot enforce a completed checkpoint between batches.
No job-class concurrency split is needed: it would duplicate scheduling and
could leave acceptance without matching platform evidence.

Integration retains all selected macOS coverage. Deferring unlabeled PR macOS
jobs reduces competition for the same hosted runner pool; it does not reserve
macOS slots or guarantee a queue wait bound.
`main` pushes, manual runs and merge queue requests each use a unique group.

## Historical replay

Run `bun run ci:selection-replay -- --repository=owner/repository --count=30 --read-logs --plant-failures`.
It prints one JSON record per merged PR: revision, changed paths, full/selected
reason, selected files and platform pools, ready/draft policy, run/attempt counts,
known failed files, hidden failures and evidence gaps. No historical code runs:
source snapshots come from Git objects. The failure audit models integration
coverage, with light-PR deferrals reported separately. Deferred historical macOS
failures are not PR Linux qualification. Final selections and historical failed
revisions are evaluated separately, so a later fix cannot erase an earlier
selection bug. A label present at merge cannot mask a narrower historical plan.

The replay follows merge time, paginates run/job history and includes rerun
attempts and interrupted unit jobs. It reads structured check annotations and
private checkout evidence: the file runner annotates every non-passing file. Dedicated
native/compiler/Docker jobs retain their own tests and are checked against their
historical input gates. Exit 1 means a known failure would have been hidden.
Exit 2 means history/annotations were missing or a failure could not be attributed
to a file; this is inconclusive, not proof of safety. `--skip-logs` is the limited
inventory mode, disabling historical failure audits. With `--read-logs`, the
replay privately reads checkout and failure logs, including interrupted
runs. It reads checkout's recorded merge SHA and validates its parents before
loading the source tree and its diff against the actual tested base. The run
API's PR head SHA can omit tests added on the base, so it is never substituted
for the tested merge tree. Missing, ambiguous or unavailable checkout evidence
is inconclusive; complete historical failure audits require `--read-logs`.
Each audited job reports its tested checkout revision. The replay combines
annotations with named file outcomes and assertions emitted before cancellation.
A cancelled file without a failure record has an unknown outcome; it is not
counted as a test pass or an observed failure. Logs are never printed. Unit fixtures deliberately
omit a failed file to prove both log and annotation detectors reject it.

`--plant-failures` independently follows static relative runtime imports/exports
from an omitted test and adds a virtual failing edit to a source dependency,
preferring a transitive edge. It recomputes selection with only the source path
added to the diff; the test itself stays unchanged. The expected failing test
must be selected or covered by a full fallback, otherwise the replay exits 1.
A subset without a source witness is inconclusive (exit 2). Full plans use an already covered
test edit and provide no reverse-import evidence. Historical code never executes.
The report names the expected failing test, edited dependency, edge depth,
original coverage and resulting mode. This synthetic check exercises selection
edges; it does not execute the planted failure or prove every runtime dependency.
Historical subset counts and real failures within those subsets must accompany
the zero-hidden-failure result; full fallbacks alone provide no selection proof.
The replay mirrors the workflow's protected-input guard but models the deployed
policy, rather than treating every pre-deployment base as a bootstrap full run.
Transient GitHub read errors (timeouts, connection resets and HTTP 502/503/504)
have at most three attempts, each bounded to 60 seconds. Authentication, quota,
missing resources and output-guard refusals fail immediately; no raw logs print.

Every `main` push retains the full test, Docker and release-host matrix. A manual
`gh workflow run ci.yml --ref next -f full=true` obtains release evidence at the
current `next` SHA. Freeze merges first and wait for that run before dispatching
the prerelease. Every prerelease now needs this explicit full run. The plan and
publish gates require successful `selection_mode=full` and
`ci_evidence=release-full` steps in the `test` fan-in, every compiler architecture,
every shard and every other job successful, with no skips. Full unit selection
alone is not release evidence. Missing or subset-only evidence refuses the plan
and prints the full-dispatch command. Required CI statuses must belong to that
run's suite and the exact jobs of its latest attempt; cancelled/failed full
attempts cannot expose an older green result. Newer failed, cancelled or unfinished
scoped attempts also block older full evidence; only successful scoped runs may
be skipped. For a newer scoped push at the same SHA, the refusal also names the
run and tells the operator to wait for success or use `gh run rerun RUN_ID`.
An older full run cannot supersede that red or unfinished evidence. A new full
dispatch can supersede it once the dispatch succeeds.
External app requirements retain
their own exact-head/app identity checks. Stable release preparation remains
push-only on `main` and rejects cancellation.

Bun download caches are keyed by OS, architecture, Bun pin and lockfile. Cargo
registry/target and Zig build caches also include the runner image, Rust/Zig pins
and Cargo locks, with separate candidate/compiler target trees. No build, test or
qualification step is skipped on a cache hit. Source changes still go through
Cargo's fingerprint checks. Hosted timings, rather than a cache hit alone,
determine whether these caches save time.
Native caches restore on PRs and save only on trusted pushes or manual dispatches,
avoiding a separate multi-GB target cache for every PR. Image OS remains in the key;
routine image version updates do not create new entries. Native cache transfer
time is part of the hosted comparison.

The storage activation command file has a temporary 20-minute hosted budget and
runs first in its shard after a 12-minute timeout on a slow hosted Mac. Other
files keep their 12-minute budget, explicit CLI limits override the exception,
and the 30-minute shard deadline still wins. This adds bounded headroom, not a
measured speedup; splitting the eight-case file remains the next cost reduction.

Lead readiness uses a clean persistent review, answered/resolved bot findings and
green Linux jobs. Pending macOS/Docker jobs are listed, not awaited. The lead tests
combined heads on a Mac, merges batches, and the next push qualifies their selected
platform/Docker integration evidence. Problems found there become follow-up PRs.
Nothing merges between a prerelease dispatch and publish.
