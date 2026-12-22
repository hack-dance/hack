# Foreground exec in the Rust CLI

[CliTerminal](CliTerminal.tla) follows one invocation from selection to
the last diagnostic. [The runtime session model](../interactive-session/COVERAGE.md)
covers admission and retirement after the guest request reaches the runtime.

| Property | Source decision | Regression and controls |
| --- | --- | --- |
| `Admitted` | `Change` and `Interrupt` may invalidate selection. `Dispatch` uses the last checks of the [inputs](../../../../packages/hack-cli/src/authored/environment.rs), [run and executable](../../../../packages/hack-cli/src/authored/command/interactive.rs) and [foreground group](../../../../packages/hack-cli/src/authored/command/interactive/terminal.rs). | The [selection tests](../../../../packages/hack-cli/src/authored/tests.rs) replace the runtime and introduce a linked worktree. The [compatibility PTY tests](../../../native-interactive-exec.test.ts) exercise background groups and opt-outs. `negative`, `background` and `cancel-before` each omit one final check. |
| `Scoped`, `Canceled` | [Control::wait](../../../../packages/hack-cli/src/authored/command/interactive/control.rs) closes the control socket and can signal only its unreaped child. The [command controller](../../../../packages/hack-cli/src/authored/command.rs) gives cancellation precedence over delivery. | The [foreground PTY test](../../../../packages/hack-cli/src/authored/tests/interactive.rs) cancels with an unresponsive child and a blocked diagnostic reader. `shared-group` targets the caller's group and `cancel-after` loses the signal. |
| `Restored` | `Receive`, `Close` and `Reap` are separate. A missing report, closed socket or abrupt exit still requires the frontend's own restoration attempt after reap. | The PTY test compares terminal modes and checks them again inside the receipt query. `early-restore` treats EOF as child exit. `skip-restore` proceeds without restoring. |
| `Once`, `Correlated` | `Observe` can read evidence only for this session, run and service. The compatibility path is available only before spawn. | The PTY test counts invocations, swaps the runtime, and returns a different service. `replay` hands off after dispatch. `other-session` attributes someone else's receipt to this command. |
| `Confirmed`, `Preserved` | `Finish` accepts only a [matching completed report](../../../../packages/hack-cli/src/authored/command/interactive/report.rs) with EOF. A retained receipt does not invalidate a known exit. A failed restoration prevents a successful exit. | The decoder tests split reports at every byte. The PTY test sends a foreign session, malformed or oversized data, a forged message on stdout, and a retained completion. Controls are `lost`, `foreign`, `unclosed`, `retained` and `restore-error`. |

TLC from the pinned TLA+ tools 1.7.4 release (TLC2 2.19, Temurin
17.0.20.1, one worker, 512 MiB heap) reached 651 distinct states to depth
nine. Each of 14 controls violated its named invariant. The runner verifies
the last witness state.

There is one caller, one child, one terminal, at most one signal and one
evidence read. A reported completion represents a zero exit. `retained`
means a completed command with outstanding bookkeeping. `uncertain` is
a refusal with a receipt. An unavailable probe includes an invalidated
runtime identity. Progress events carry no exit information. The model
orders observations at the frontend, including the final socket drain
before accepting a child's exit. It assumes correct descriptor isolation,
process identity, parsing and an honest runtime. It makes no claim about
scheduling, signal latency, successful terminal repair, races after the
last pin check, VM effects or eventual receipt removal.
