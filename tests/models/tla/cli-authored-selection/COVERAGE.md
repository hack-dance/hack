# Selecting a native project during startup

[CliAuthoredSelection](CliAuthoredSelection.tla) starts with a selected
native-format checkout, branch and existing runtime home. A saved startup
intent can explain why no services are visible. Only a matching Ready
receipt lets a command proceed to the separate live checks.

| Property | Source and transition | Regression and controls |
| --- | --- | --- |
| `Identity`, `NoBorrow` | `Inspect` selects one [branch record](../../../../packages/hack-cli/src/saved.rs). The [runtime library](../../../../packages/runtime-core/src/provider/native_input/mod.rs) checks the review and its namespace. A concurrent intent must agree with a Ready receipt. | The [namespace test](../../../../packages/runtime-core/src/provider/native_input/tests.rs) changes the expected namespace and saved run. The [store tests](../../../../packages/hack-cli/src/authored/tests.rs) change the branch, shape and review. Controls `foreign`, `invalid`, `mismatch`, `sibling`. |
| `NoFalseEmpty`, `Fresh` | `Change` and `Check` represent the second [identity and absence checks](../../../../packages/hack-cli/src/saved.rs). An admission lock alone cannot establish absence. An intent can coexist with admission. Mutation or recovery excludes a local answer. | The [store tests](../../../../packages/hack-cli/src/authored/tests.rs) install a record, replace a file with identical bytes, retain recovery and remove a start during admission. Controls `empty`, `admission`, `publish`, `rename`, `edit`, `lock`, `recover`, `admit`, `root`. |
| `ReadyOnly`, `Ownership`, `ClosedLogs`, `Explain` | `Report` selects the [status and finite log answers](../../../../packages/hack-cli/src/authored.rs) and [service refusals](../../../../packages/hack-cli/src/authored/command.rs). A pending start cannot enter an empty-store launch or stop check. | The [CLI test](../../../../packages/hack-cli/tests/commands/intent.rs) checks two branches, JSON and text, closed commands, both stop paths, an invalid intent and no runtime invocation. Controls `negative`, `owner`, `logs`, `explain`. |

## Showing the address of a Ready run

`ResolveAddress` starts only when `Report` offers a Ready receipt for
`ps`. The inputs represent the effective [machine selection](../../../../packages/hack-cli/src/native/https.rs)
and [compiler preference](../../../../packages/hack-cli/src/config/resolve.rs).
`Observe` samples the provider reply. `Display` checks the [address](../../../../packages/hack-cli/src/authored/address.rs)
again after the [observation](../../../../packages/hack-cli/src/authored/observe.rs).
The [isolated regressions](../../../../packages/hack-cli/src/authored/tests/routes.rs)
use a synthetic reply and real checkout, compiler, private machine file
and output code.

| Property | Regression and controls |
| --- | --- |
| `Authority`, `OneRead` | An ungranted settings file defers before a request. A mismatched reply never causes a second request. Controls `authority` and `replay`. |
| `Served`, `Preferred` | The run serves the requested branch alias, a new preference names a host outside the run, or the machine or run changes. Controls `preference`, `unserved`, `port-change`, `host-change`, `changed-receipt`, `foreign-reply`, `stopped` and `cancel`. |
| `FrontendPort` | Test the setup port, a private setting, explicit port 443 and a partial environment override. Controls `partial` and `upstream`. |

TLC 1.7.4 with one worker and a 512 MiB heap reached 2,473 distinct states
to depth eight. All 29 negative controls failed the expected invariant
with the expected witness fields.

The bound is one command, one selected branch, one possible sibling and
one change during selection. Status adds one service, up to two published
hosts, one preferred host and one outcome during the live read. A change
to an effective URL drops the hint. An unrelated reply or changed receipt
cannot supply a service row. Source precedence is abstracted to the
effective setting. Tests cover the file and environment order. The model
omits URL formatting, DNS and actual reachability. It treats record validation,
directory identity and byte comparison as accurate. It assumes a stable
initial lock and recovery check. It omits a change after the last check,
filesystem durability, signals, timing output and guest behavior. Offering
a Ready receipt only begins the live checks. See the [startup](../cli-authored-start/COVERAGE.md)
and [stop](../cli-stop/COVERAGE.md) models for their separate decisions.
