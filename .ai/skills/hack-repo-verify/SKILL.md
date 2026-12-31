---
name: hack-repo-verify
description: Select and run Hack repository tests, model checks, CLI harnesses and native runtime qualification. Use to verify a Hack change or investigate a failing check.
---

# Verify a Hack change

Identify changed behavior and its likely failure before choosing a test. Prefer the
closest regression, then the applicable full gates. Preserve required checks; after
they pass, stop unless new evidence warrants more work. Read-only/document edits
need link, contract and generation checks, not an unrelated runtime exercise.

For release-host acceptance of the v4.3.0 transition, use the
[stable upgrade qualification procedure](../../../docs/qualification/v4-upgrade.md).

## Portable and native commands

From repo root, the [toolchain](../../../.hack/README.md) supports these tasks:

```sh
hack run --profile toolchain toolchain -- test tests/tla-result.test.ts
hack run --profile toolchain toolchain -- test
hack run --profile toolchain toolchain -- check
hack run --profile toolchain toolchain -- models
hack run --profile toolchain toolchain -- rust
hack run --profile toolchain toolchain -- rust-check
hack run --profile toolchain toolchain -- build
```

Use the current branch's `./dist/hack` as the outer CLI when testing candidate CLI
behavior; installed Hack may bootstrap the tools but is not current-source proof.
Container `exec bun index.ts ...` exercises source. Container `dist` is Linux-only;
native `bun run build` creates the separate host executable. Execute it after build.

For native setup use root `mise.toml`, the Bun pin in `package.json`, and
`bun install --frozen-lockfile`. Native gates are `bun run typecheck`, `bun run check`,
`bun run test`. Focused CLI checks: `bun run --cwd packages/cli typecheck` and
`bun run --cwd packages/cli check`; lint changed tests/scripts explicitly with
`bunx ultracite check <paths>`. These entry points first run
`bun run check:bun-version`, which fails when the running Bun differs from the
`packageManager` pin that CI installs. A Bun ahead of mise's shims on `PATH`
(for example mise's `latest` install) bypasses the checkout's `mise.toml`; use
`mise x bun@<pin> -- bun run <script>` instead. `HACK_ALLOW_BUN_VERSION_MISMATCH=1`
proceeds with a warning for a deliberate experiment; such a result is not CI evidence.
Raw `bun test <paths>` does not run the guard.

The storage fence cost experiment is opt-in:
`HACK_TEST_STORAGE_FENCE_COST=1 bun test tests/native-compose-storage-fence-cost.test.ts`.
Its four integration cases launch thousands of real source-CLI subprocesses;
host load can exhaust a storage proof or command budget before reaching the
request-count assertion. The default suite reports those cases as skipped and
still runs the small request-log quota regression. A default pass does not
qualify the opt-in counts or their integrated safety counterexamples. Keep
the exact counts and production capture/proof limits when running the experiment;
report a timeout or refusal as inconclusive, never as a cost improvement.

CI's "Config compiler" job also runs compiled-bundle CLI checks
(`scripts/check-config-compiler-cli.ts`, `scripts/check-native-*-plan-cli.ts`,
`scripts/check-native-config-import-cli.ts`) that `bun run test` does not. For
compiler, native planning or config-import changes, run them locally after
`bun run build` and `bun run build:config-compiler` with
`bun run check:native-plan-cli`. `tests/native-plan-cli-wiring.test.ts` fails when a
new `scripts/check-native-*-plan-cli.ts` is missing from that command or from CI.
CI also lints those scripts and runs their transport tests; lint changed ones explicitly.

For Compose daemon changes and host-process ownership, build the current supervisor
and run the autostart and controller regressions with the binary required:

```sh
cargo build --locked --manifest-path packages/lifecycle-supervisor/Cargo.toml --target-dir .hack-local/target/lifecycle-integration
HACK_TEST_REQUIRE_SUPERVISOR=1 HACK_TEST_SUPERVISOR_BINARY="$PWD/.hack-local/target/lifecycle-integration/debug/hack-lifecycle-supervisor" bun test tests/autostart-lifecycle-intent.test.ts tests/lifecycle-supervisor-controller.test.ts
```

When bundle contents change, test candidate daemons with the release layout and
every shipped CLI present. Identify the daemon owner by its executable path.

In CLI reap tests, wait for a complete, newline-terminated PID before sending
the signal and starting the exit deadline. Check that a delayed PID still passes
and that omitting the signal trips the deadline.

For foreground Compose shutdown, test a client that exits 0 on the first interrupt
while services keep running. Check the project's container IDs before fixture
teardown, as in `attached_interrupt_waits_for_survivors_when_compose_exits_early`
in [the lifecycle tests](../../../packages/hack-cli/tests/compose_lifecycle.rs).

For desktop release-unit checks, run Cargo from `apps/desktop`. Both mise and
rustup read [the desktop toolchain](../../../apps/desktop/rust-toolchain.toml).
Clear an inherited `RUSTUP_TOOLCHAIN` when using rustup. Check `rustc --version`
there before running the [desktop checks](../../../apps/desktop/TESTING.md).

Provider crash durability requires a synchronous commit acknowledged on the
mounted data directory before abrupt provider exit. Qualification must restart
on a new boot using the same disks and read the committed row back through SQL.
Restarting PostgreSQL alone exercises database recovery within one provider boot.

Runtime-core and other candidate bundle changes must at least `cargo check` every target and feature set
built by `scripts/build-native-candidate.sh`; host-only checks do not cover the
guest's libc API. Read that script for the current invocations. With Rust 1.97.1,
check the host runtime bins with the script's exact features, the
`packages/relay-guest` binary on `aarch64-unknown-linux-musl`, and runtime-core's
`hack-storage-root-witness` binary on that target with
`--features storage-root-witness-tool`. For musl checks, use the script's Zig
compiler/linker for cross-target C dependencies. `sh scripts/check-runtime-core-cross.sh`
(pinned Rust and Zig, `aarch64-apple-darwin` and `aarch64-unknown-linux-musl`
targets installed) runs `clippy -D warnings` for macOS with default and all features
and for the musl storage tool, from Linux or a Mac; the Linux `Candidate core` leg
runs it on every PR that selects that job. It compiles macOS-gated code; it does not run
macOS tests. Linux checks do not replace the macOS host check or
actual candidate bundle build. List target/feature commands and results in the
ready note; do not infer guest compilation from host tests or green hosted jobs.

Off macOS, authored (native-format) dispatch refuses every native-engine form with
`E_NATIVE_PROJECT_UNSUPPORTED`, so a refusal row for a form macOS supports still passes
on hosted Linux CI (#1422). State each such row's platform with
`tests/helpers/native-authored-platform.ts` (`unsupportedEverywhere`, `supportedOnMacos`,
`refusedOnMacosAs`); they check the row against the source's macOS form checks on any host.

For native lifecycle regressions, choose the boundary the change affects:

- If guest exec can be blocked, exercise ordinary `down` with a foreground owner
  and live in-container relay, including interrupted cleanup. Direct graph
  cleanup can miss an earlier exec in the owner path.
- For guest RPCs that unlock admission, derive terminal and uncertain replies
  from the pinned provider. Cover both transport failures and timeout replies
  returned by the guest.
- When receipts gain mutable progress, interrupt after each new durable write.
  Retry against the original enrollment and verify that progress is accepted and
  unrelated identity drift is refused.
- For generation-bound readiness or mutations, test a different run ID and a
  restore that reuses the run ID with different container identities. Check the
  selection at the effect boundary and verify that a stale request leaves the
  replacement untouched.
- For receipt-pinned guest helpers, exercise a warm cache after the staged file
  vanishes, and reboot into a newer bundle with guest tmpfs cleared. Verify exact
  helper identity or refusal before allocation.
- If Native provisioning returns `guest_command_failed`, check the guest networking
  tool inventory for names that differ only by case. They collide when staged on
  a case-insensitive filesystem. Record the filesystem and host load with each
  restart measurement.

After merging runtime changes, run the whole `bun run test:local` suite on the
merged tree, not only the previously touched test filters. A clean text merge can
break source-order/model-binding tests when an entry point becomes a wrapper.
Audit those readers after a wrap or rename: inspect the function holding the
steps, retain every step assertion, and assert that the entry point delegates to
it. Report the whole-suite result separately from focused tests.

Rust default gates are `bun run check:local` and `bun run test:local`. Add `--all-features` to equivalent Cargo commands for feature
changes; the toolchain Rust tasks already enable all features. Keep default coverage.

Candidate and config-compiler CI on Linux and macOS runs pinned cargo-nextest 0.9.151, one process per
test and zero retries, then `cargo test --doc` with the same feature selection.
Explicit target selections (`--lib`, `--test <name>`, etc.) skip doctests, matching
Cargo; explicit `--doc` uses Cargo alone.
Pass Cargo build, feature and target options through this wrapper; use
`cargo nextest` directly for nextest-specific options such as `-E`.
This prevents another test's spawned child from inheriting a briefly non-CLOEXEC
macOS descriptor and delaying EOF. `bun run test:local` and `bun run test:config-compiler` share the isolating runner.
A name filter matching nothing exits 4 with pinned nextest 0.9.151, whereas
stock Cargo exits 0 with zero tests. The wrapper preserves that nonzero result.
`bun run test:local` probes `cargo nextest
--version`, matching the subcommand it executes. A missing or different version
prints one fallback line and retains `cargo test` (one libtest thread on macOS),
leaving the installed nextest alone. CI and qualification reports/repetitions
require the exact pin. The nextest test group preserves
the admission-pool tests' serialized host-wide disk probes. A manual CI dispatch
with `rust_repetitions=20` runs 20 consecutive default and 20 all-feature Mac suites,
stopping at the first failure, and preserves per-pass JUnit counts/timings.

For shared fixture paths, check the final name after any truncation. Preserve
process and fixture identity, and guard against paths left by earlier runs.
Use `ci:mac` for macOS-only candidate fixtures. Scope injected faults to the
launching invocation and verify attribution with two overlapping callers in
one process. Nextest's process isolation cannot exercise that overlap.

`bun run test:local` does not enable `native-stream-relay`, so
`stream_relay_contract` reports zero tests. This default pass does not qualify the
relay contract. With Zig 0.15.2 available, run the local all-features equivalent:

```sh
cargo test --locked --manifest-path packages/runtime-core/Cargo.toml --target-dir .hack-local/target --jobs 2 --all-features --test stream_relay_contract
```

The hosted all-features job covers this contract; retain the default gate as well.

Before a full CLI suite, explicitly prepare the ignored compiler with
`bun run build:config-compiler` on the host, or the toolchain `config-compiler` task
inside Linux. Root `test`/`turbo:test`, direct CLI `test`, and no-argument toolchain
`test` check its protocol and usability before launching the suite. An absolute
`HACK_CONFIG_COMPILER_BINARY` selects the caller's compiler and survives Turbo's
environment filtering; no fallback, build or download occurs during preflight.
Host and container `dist` remain separate. This checks compatibility, not exact
source provenance. Raw `bun test <paths>` remains available for focused tests;
it bypasses the suite preflight and does not prepare compiler-dependent fixtures.

Stage intended changes before starting focused Bun tests. The checkout write
guard compares full Git status entries, including index status. Staging a
file during the run changes its entry even when its contents stay identical.

All test files share one Bun process. `bunfig.toml` preloads
private tmux isolation before the state guard: every run owns a short socket
directory and stops its server in `afterAll`, including assertion failures.
`privateCliEnv` forwards that socket root, never inherited `TMUX`. Direct
`Bun.spawn`/`spawnSync` tmux calls require a private 0700 directory registered
by the fixture with `registerPrivateTmuxRoot`; a separate socket fixture must
stop its own server before removing its root. The E2E scenario runner owns a
separate tmux scope and closes it in `finally`. All Bun and Node child-process
calls receive an explicit live environment with inherited `TMUX` removed and
a registered private `TMUX_TMPDIR`, even when a caller supplies a minimal env.
Scripts therefore inherit isolation too; a script that deliberately resets its
environment or names an explicit socket must maintain that isolation itself.
`Bun.$` uses the live environment by default, but an explicit `.env(...)` is
not wrapped: supply the private `TMUX_TMPDIR` in that object too.
The exact-environment compiler transport tests use
`withCompilerFixtureEnvironment` only around a freshly-created pure compiler
fixture that reports its input/env and never invokes tmux. Only that exact
executable keeps the explicit compiler env; other children in the callback
and every child outside it remain isolated. Keep the PATH-only assertions.
The fixed `/usr/bin/env -0` native-state probe remains unwrapped so the global
state guard can still detect Bun's stale native environment. Tmux cleanup is
registered last, after the checkout guard has finished spawning Git children.

`bunfig.toml` also preloads
[the global-state guard](../../../tests/helpers/global-state-guard-preload.ts) for
every `bun test` run: a test or file that leaves the environment, cwd, umask,
exit code, a guarded global function or a process listener changed fails with a
`[global-state-guard]` message naming the file. The guard restores the
environment, cwd, umask and exit code so later files run clean; it keeps
replaced functions, which may still protect unsettled work. It keeps a test's
leftover listeners until its file ends, then puts the file's listeners back, so
a later `process.emit` is not blamed for them. Removing a leftover `SIGINT` or
`SIGTERM` handler also drops whatever cleanup it would have run, so stop what
it owns in the file's own teardown. Fix the named file's restore
(`try`/`finally` or `afterEach`), not the later failures. To emit a real signal
in a test, use `withOwnedProcessListeners` from
`tests/helpers/owned-process-listeners.ts`; it puts the listeners it took off
back even when the test times out, with `once` listeners kept `once`.
Restore environment keys with `restoreEnv` from `tests/helpers/env.ts`: Bun keeps
a deleted `HTTP_PROXY`-style key for `fetch` and `Bun.spawn` without `env`, and
the guard reports that as `native env <KEY> changed`.

For release workflow edits, run the pinned syntax/context check also enforced by CI:
`mise x actionlint@1.7.12 -- actionlint -shellcheck= -pyflakes= .github/workflows/ci.yml .github/workflows/release.yml .github/workflows/release-prepare.yml .github/workflows/prerelease.yml .github/workflows/bun-crash-experiment.yml`.
This validates event globs and reusable workflow contexts; Bun YAML parsing alone does not.

`bun run privacy:check` scans Git-tracked files. Stage reviewed new source/tests
before the final gate, or rerun it after staging: an earlier pass does not cover
untracked candidate additions. Keep private artifacts excluded from the index.

When editing links in versioned guides, install the locked dependencies in
`site/`, then run `bun run docs:prepare` and `bun run docs:check` from the
repository root. A target present in the checkout can be missing from the
pinned corpus published for that version.

## Match the harness to the claim

| Change | Existing loop and required observation |
| --- | --- |
| CLI flags/output/config | Closest `tests/*.test.ts`, then current-source CLI invocation; assert exit, stdout/stderr and rejection |
| Doctor installation diagnostics/IDs | Closest CLI checks plus `tests/doctor-desktop-check-ids.test.ts` and CLI typecheck; reuse an existing installation diagnostic row when it fits, rather than expanding the retained Desktop taxonomy |
| Local CLI workflows | `bun run test:e2e:local`; [harness](../../../tests/e2e/harness.ts) provides isolated `HACK_HOME`, temp roots, timeout and cleanup |
| Docker workflows | `bun run test:e2e:local:docker`; use `HACK_E2E_REQUIRE_DOCKER=1` and `HACK_E2E_REQUIRE_TMUX=1` when their availability is acceptance, so missing prerequisites cannot become green skips |
| Env/worktrees | Overlay/target/primary/linked-worktree tests, secret-key inheritance and local overrides |
| Lifecycle/processes | Shell/stdin/TTY, signal/process-group ownership, hook failure, restart and persisted readback |
| Rust state/recovery | `packages/runtime-core/tests/` plus module tests; malformed/stale ownership, crash window, resume and data preservation |
| TLA models | `test:models`, [model mappings](../../../tests/models/tla/README.md), [runner](../../../scripts/check-tla-models.ts) and expected positive/negative controls |
| Consumer instructions | [ownership](../../../docs/agent-guidance.md), `bun run generate:agent-plugins`, affected examples and source/render tests |
| Native authored command slices | `tests/native-authored-command.test.ts` (unsupported matrix), `tests/native-authored-command-dispatch.test.ts`, `tests/native-authored-project-{start,run,observe,logs,exec,recovery}.test.ts` and the [command contract](../../../docs/reference/native-authored-commands.md); the dispatch "source CLI" cases need the prepared compiler (`bun run build:config-compiler` or absolute `HACK_CONFIG_COMPILER_BINARY`) and fail without it; `native-authored-project-start` and `native-authored-project-exec` are nondeterministic on a local macOS host, so a single local pass or failure is not proof; live acceptance runs host-serialized on one prepared macOS provider slot |
| Native VM/routing/reclamation | [candidate guide](../../../docs/guides/native-candidate.md), relevant acceptance gate and isolated host fixture; Linux checks cannot qualify macOS effects |
| Resource/performance claims | [performance skill](../hack-repo-performance/SKILL.md), matched workload and measured boundaries |
| Bun runtime crashes | Read-only history: `bun run ci:bun-crash-census -- --since <UTC> --until <UTC>` (failed test-suite job logs: every `test shard i/n` job, or the `test` job of a run from before the split, since `test` is now the logless fan-in; `--scan-passing` for all; `--job NAME` selects by exact name or a `*` pattern such as `"test shard *"`; a `warning:` line means no job matched or a selected job ran no Bun, so its zero is not evidence). Matched reproduction: the gated [experiment](../../../.github/workflows/bun-crash-experiment.yml), which spends hosted macOS minutes and needs an explicit go-ahead; never loop on a shared host. Its default `focused` mode loops `tests/native-https-owner.test.ts` (where both original segfaults happened); `full` needs a budget of at least 40 minutes because one full suite takes 30-35. A run never starts unless its estimate fits the remaining budget, so read `summary.json` for the verdict and per-mode crash, failure and skipped-for-budget counts. Both share [the classifier](../../../scripts/lib/bun-crash-classify.ts) |

For preview discovery, give Native and Compose separate synthetic homes. Use a
Native fixture that has never run `init`. Both `init` and a seeded registry can
hide a missing registration. With Native selected, run `hack up --path <checkout>`.
Before any other project read, run `hack projects --json` from outside the
checkout. Record the project's ID and check that the same ID is listed after
`down`. Test a missing working directory separately from a missing executable.

Before counting projects, check the response shape. `hack projects --json`
returns `.projects`. For `hack projects --observe --json`, require `.ok` to be
`true`, `.data.schema` to be `hack.projects.observe.v1` and `.data.projects` to
be an array. Reading `.projects` there can silently turn a missing field into a
zero count. Match each fixture's `project_id` across both listings and the
registry entry's `id` in the same home. If only the observation is empty,
investigate the discrepancy before reporting zero.

For Linux sign-in cleanup, run a real short-lived helper and trace only the
isolated fixture CLI. Cover a failed first group signal, an injected `EPERM`
while the helper is still alive and the `ps` fallback in separate cases. In each
case, verify that the helper stops before cleanup returns. A cancellation
message alone cannot establish that the helper stopped.

Recovery tests that inject `recoverHttps` do not prove shared HTTPS owner release. Use a killed-frontend regression
spanning project recovery and the real owner socket with fake runtime dependencies; assert lease release, completed
recovery and subsequent startup, then qualify that routed recovery scenario on Apple Silicon.

For readiness waits on a persistent guest control session, keep a dependency unhealthy past the peer idle deadline
(11 seconds for a 10-second deadline); verify periodic `Facts` exchanges preserve the session and a probe-less
dependent connects during initialization. A shorter readiness test cannot establish this.

Read [CI](../../../.github/workflows/ci.yml) for current hosted gates. A local pass
does not mean CI ran.

When a new PR job is meant to block merges, inspect the target branch's effective
rules and trace the job into a required check. Verify that the check rejects
failure, cancellation and missing evidence for a selected job.

A required-check success notification or empty/successful `statusCheckRollup` does not prove full CI completion.
Match the `pull_request` CI workflow's `headSha` to the PR head and require `status: completed`, `conclusion: success`,
alongside every visible check and review thread; a queued or absent workflow leaves exact-head CI unverified.

A `ci:mac` PR can prove a cold Apple Silicon build finishes. To verify cache
saves and Intel builds, dispatch full CI on the branch and check both results.
Verify the cache restore separately on a subsequent run.

Hosted CI runs the `bun run test` file set on eight `test shard i/8` jobs;
light PRs run the four Linux shards and report deferred macOS paths.
Ready changes to `native-authored-*` in `src/backends/`, `src/lib/`, `tests/`,
`tests/helpers/` or `tests/fixtures/` keep the native-authored Mac tests on
shard 1 when other Mac tests are deferred. `ci:mac`/`ci:e2e` opt into selected tiers;
`ci:full` opts into all ordinary PR tiers. Ready CLI-source PRs (`src/`, `index.ts`, `packages/cli/`) retain Linux x64
Config compiler and relocated acceptance, including refusal HOME/output contracts.
The required test fan-in rejects selected compiler failures, cancellations and
unexpected skips. The existing Linux lane also
builds the release bundle. Ready Rust-input PRs retain Linux
candidate/compiler checks while deferring macOS. Protected CI inputs retain full
Linux/Docker/build tiers. Apart from the native-authored tests and guest crate
exception, ready PRs defer macOS unless labeled `ci:mac` or `ci:full` or targeting
`main`, which retains Intel. Ready PRs that change env storage, init or
the E2E harness run six Docker E2E shards. Global install inputs also select
a Linux pass with Docker absent from `PATH` in `test focus`. The required
`test` check waits for both when selected. On integration pushes and merge
groups, `test` waits for the Docker shards and `docker-e2e` reports their
result. Light PRs otherwise skip build smoke and Docker. Ordinary `next`
integrations defer Intel to explicit release qualification. Deferred
platform/Docker evidence comes from next pushes. Lead readiness requires green Linux jobs,
clean persistent review and handled bot findings; list pending Mac/Docker jobs.
The required `test` check is their fan-in. Every planned shard and the enabled
Linux process-lifetime job must succeed; failure, cancellation or an unexpected
skip fails. A planned out-of-scope lifetime skip passes. Drafts deliberately fail with
`skipped: draft`. Next pushes can select tests only after a successful predecessor;
the active next push finishes while newer pushes replace only the pending run.
After a batch merges, no further merge proceeds until a next run completes,
unless the batch verifier ran the same checks on the combined tree. Main and explicit full dispatches retain release-host
coverage. Prerelease plan/publish require exact-head `release-full` evidence from
the selected run's latest attempt, including every shard and compiler host.
[`scripts/test-shard-plan.ts`](../../../scripts/test-shard-plan.ts) splits the files
by the durations in `scripts/test-shard-durations.json`. A file with no recorded
duration is planned at 5 s. Each shard runs each of its files in its own
`bun test ./<file>` process and prints a start line and a result line per file.
In the pooled layout, portable fixtures can stay on Linux when they match the
macOS pattern only in synthetic diagnostic text, such as the native refusal
CLI suite. Verify its Linux assignment and the full pool coverage after moving
a file.
It stops a file after 12 min (temporarily 20 min for storage activation command,
run first in its shard), and stops the shard at 30 min or on cancellation.
When it stops early it names the running file, the files not started and the
slowest files. Each shard first checks that the eight shards cover the files
`git ls-files` lists exactly once. To reproduce one shard locally, run
`bun scripts/test-shard.ts plan --shard=i/8` or
`bun scripts/test-shard.ts run --shard=i/8`. To check the split after adding
or moving tests, run `bun scripts/test-shard.ts verify --count=8`. To refresh the
durations, download the `test-shard-durations-<i>` artifacts and run
`bun scripts/test-shard.ts update-durations --source=<run> <files>`. If a shard
starts overrunning, count missing timing entries and compare elapsed times for
the same planned file prefix. Refresh weights from multiple passing hosted runs
on the affected platform before raising limits. A per-file
process does not share module state with other files, unlike one `bun test` run. Existing unsupported remote/gateway/native-app checks are
not default local-product requirements; use them only for explicitly scoped work.

## Verify the verifier

When isolating checkout pollution, check the suspected ignored paths at the
repository root directly before and after the run. Compare file contents as well
as existence so an overwrite is visible. A clean `git status` can hide both new
and modified ignored files.

Treat unavailable prerequisites, ignored tests, cached results and timeouts explicitly.
For socket-shutdown tests under nextest, assert actual EOF and let the CI
watchdog bound hangs. For process-group teardown, use the production census
to distinguish retired zombies from live members and report the last usable
process state on failure.

Before an ignored native graph fixture, read its prerequisites in the
[runtime README](../../../packages/runtime-core/README.md). Some fixtures require
a caller-prepared pool: use the managed provider, engine and network-tool setup,
start the required socket capacity, load the pinned image, and verify runtime
status before invoking the test. Record the current-source test executable and
candidate bundle separately. An unprepared-pool failure does not exercise the
scenario; preserve its evidence and fix setup before rerunning.

TLC must explore the intended states; its negative control must fail the named
invariant with the expected trace, not merely return nonzero. A small abstract model
needs source mapping and implementation regression evidence; use
[hack-repo-tla](../hack-repo-tla/SKILL.md) for model changes or trace checks.

Do not overlap stateful runs against one checkout, daemon, port range or runtime.
Record owned resources before a live run, use bounded fixtures and verify cleanup.
A harness outside `privateCliEnv` and `buildCliEnv` sets
`HACK_DAEMON_AUTOSTART_DISABLE=1` for every CLI run: `doctor --fix`,
`doctor --migrate-env-config` and `global up` start a daemon that outlives the run,
even with `HACK_NO_INTERACTIVE=1`. `gateway enable` and `gateway setup` start one
regardless of it.
Never hand-edit managed internal state or prune unowned resources to repair a test.
Report exact command, source/executable, host/container context, result, skips/cache
and remaining gate. Do not upgrade a mocked/unit result into live runtime evidence.
