# Native startup test distribution

> Contributor reference: this page documents internal CI test-shard balancing for Hack contributors rather than end-user CLI documentation.

The startup fixture tests are split across three files so CI can schedule their
cases independently. Each file creates its own harness from
`tests/helpers/native-authored-start-fixture.ts`: case ownership, temporary
roots, environment restoration and settlement stay local to that harness. Each
file also drains its own overrun bodies and their owned cleanup at teardown.
Importing the helper registers no tests.

## Compiler fixture

Each capability check still launches a process. The fixture answers `--protocol`
with a shell builtin because that reply is fixed for the case. An intentionally
malformed reply still exercises the refusal path. Compile, resolve and plan
requests still reach the script over stdin. On macOS the script uses the
repository's pinned Bun. Other platforms retain the optional Node transport
and Bun fallback. Tests that supply the real compiler keep using it.

The slow-compiler wrapper runs before this choice. Both deliberate delays,
the deadlines they test and the process cleanup checks stay in place.
To compare fixture changes, run the same case in each direction on one host
and compare assertions as well as elapsed time. Measure whole files on CI
before updating scheduling estimates.

## Original split

The original file passed 62 macOS cases in 9m05s in
[CI run 43135239769](https://github.com/hack-dance/hack/actions/runs/43135239769).
The reported case times total 544.79 seconds. The cost is distributed across
real fixture start/stop cycles: the slowest cancellation case took 57.43 seconds,
and persistent-process and hook-retirement cases took 42–48 seconds. Two cases
also deliberately exceed the compiler's ten-second default deadline. Those
waits, assertions, ownership guards and case budgets are preserved.

Registration blocks were balanced using those recorded case times. Their sums
were approximately 181.41, 181.99 and 181.41 seconds. The initial shard
estimates rounded each file to 182 seconds. The current estimates live in
`scripts/test-shard-durations.json`. The split let the scheduler distribute
work across runners. Its effect on total runner time and workflow duration
requires separate measurements.

The partition preserves all 49 test-registration sites, including loops that
expand to the measured cases and platform-conditional cases. Test registration
ASTs were compared before and after extraction. The lifecycle and recovery
files retain the existing macOS pool classification through their shared helper.
Full pushes still discover and run every file exactly once.

Local Linux checks cover the portable cases, source/registration preservation,
typechecking and shard coverage. macOS-only cases skip on Linux. A successful
hosted macOS run is still required to qualify their behavior and new timing;
this change does not qualify a real VM on an Apple Silicon machine.
