# Authored Compose hooks

[CliComposeHooks](CliComposeHooks.tla) follows one finite phase from
admission to a later command looking at its receipt. The four phases are
`before`, `after`, `down.before` and `down.after`. In each run, `advance`
means the phase allows the next effect or the final publication.

## What the model checks

- A command can run only under the selected owner. A previous uncertain
  hook, a generation without hooks, changed shutdown inputs, explicit
  recovery and a completed stop cannot admit a new shutdown hook.
- The caller saves the intent before invocation. After startup begins,
  the intent also identifies the operation, generation and pending token.
- Losing the receipt, cancellation or a surviving process group prevents
  replay. A replaced marker stays with its new owner. An unsuccessful
  phase cannot retire the pending operation or switch executables.
- A before hook can generate service inputs. Changed identity, changed
  hook selection and lost readiness cannot authorize publication.
  The modeled terminal loan ends before processing the outcome.

The positive configuration reaches 196 distinct states. The 17 negative
controls each break one rule. The [runner](../../../../scripts/lib/tla-runtime-models.ts)
checks the violated invariant and witness fields for each control.

## Implementation and limits

The [generation reader](../../../../packages/hack-cli/src/saved/compose/generation.rs)
checks saved bindings. The [writer](../../../../packages/hack-cli/src/saved/compose/mutation.rs)
conditionally publishes and clears intents. [Startup](../../../../packages/hack-cli/src/compose/authored/start.rs)
and [shutdown](../../../../packages/hack-cli/src/compose/authored/stop/bound.rs)
own the order of phases and Docker checks.

One invocation represents one ordered list of hooks. The model abstracts
filesystem identity, key selection, signal timing, process groups and
Docker observations into finite inputs. It does not establish that a
child has exited, that a terminal was restored or that Docker stopped
anything. The [dispatch tests](../../../../packages/hack-cli/tests/native_dispatch.rs)
exercise real processes. The [comparison fixture](../../../e2e/rust-cli-native-start.sh)
uses a scripted Docker client and a real pseudo-terminal.
