# External environment delivery

[CliExternalDelivery.tla](CliExternalDelivery.tla) follows a command from
selection through a provider response and its last check before delivery.
The [positive run](positive.cfg) visits 186 distinct states at depth 4.
Seventeen controls check the safety properties below.

| Property | Implementation and tests | Faults |
| --- | --- | --- |
| Contact a provider only for eligible winners. | [Resolution](../../../../packages/hack-cli/src/config/environment/external.rs) and [repository exclusion](../../../../packages/hack-cli/src/config/environment/external/layout.rs) check the whole request. An explicit single-key read can retrieve a setting. A host command cannot inject one. | hidden, bad, repo, control, injected, inspect |
| Deduplicate locations. Settle the whole request before giving values to the consumer. A failed provider cannot transfer or retry. | [Reader lifetime](../../../../packages/hack-cli/src/process/check.rs), [host selection](../../../../packages/hack-cli/src/config/environment/host.rs) and [synthetic provider tests](../../../../packages/hack-cli/tests/external.rs) cover size, malformed answers, cancellation and late changes. | repeated, incomplete, cancel, negative |
| A changed selection or newly referenced interpolation name stops delivery. Accept only the exact Caddy alias edit Hack made. | [Compose validation](../../../../packages/hack-cli/src/compose/external.rs) runs before and after approval and again after hooks. [Caddy aliases](../../../../packages/hack-cli/src/compose/oauth.rs) use a conditional update of the previous document. | layers, key, model, hook |
| A successful Compose launch uses generated names. Its freshness record hashes the location, never the answer. | [Bindings](../../../../packages/hack-cli/src/compose/managed.rs), [fingerprints](../../../../packages/hack-cli/src/compose/freshness.rs) and [the Linux workflow](../../../e2e/rust-cli-compose.sh) cover delivery, replacement, inspection and shutdown. | original, at-rest, lost |

The model abstracts two keys with one or two locations, one command,
one change and one delivery boundary. An approved self-edit represents
an exact conditional publication. An external edit uses a separate
transition outcome. The success condition checks completed runs only.
The model assumes observations are truthful. It does not establish OS
signal behavior, provider authentication, repository detection, YAML
parsing, race freedom after the final check or Docker internals.
