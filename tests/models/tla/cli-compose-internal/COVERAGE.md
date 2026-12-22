# Internal DNS and trust for a Compose one-off

[CliComposeInternal.tla](CliComposeInternal.tla) checks the internal
override that a foreground `hack run` supplies to Compose. TLC visits
626 distinct states at depth 6 in [the positive configuration](positive.cfg).
Twelve negative controls exercise the transition checks.

| Property | Code and evidence | Controls |
| --- | --- | --- |
| Unsupported sources transfer before a warning or write. After the first effect, an error cannot transfer. | [Input selection](../../../../packages/hack-cli/src/compose/run/internal.rs) checks public trust files and the source of the addresses. The [ingress model](../cli-compose-ingress/COVERAGE.md) covers stack lookup before this rendering step. | `negative`, `replay` |
| Only an ingress service receives the DNS server. The host map uses the selected copy. | [Rendering](../../../../packages/hack-cli/src/compose/run/internal/render.rs) checks the service networks. [Host selection](../../../../packages/hack-cli/src/compose/run/metadata.rs) sorts the original names and qualifies them for the branch. | `network`, `share` |
| Trust mounts are read-only. Only a combined bundle may replace the container's public roots. | [Tests](../../../../packages/hack-cli/tests/compose_run/internal.rs) check the mounts, the CA-only environment, warnings and handoff when a file needs repair. | `mount`, `roots` |
| Publication to the selected store must succeed before the probe. A change observed before rename cannot authorize replacement. | [Parent directories](../../../../packages/hack-cli/src/compose/run/generated/parents.rs) stay open while [the writer](../../../../packages/hack-cli/src/compose/run/generated.rs) checks the old and new bytes. | `overwrite`, `omit`, `wrong` |
| A changed store or certificate during the probe stops dispatch. Cancellation before launch cannot start a child. Child failure never repeats the task. | [Run](../../../../packages/hack-cli/src/compose/run.rs) rechecks the selected files and inputs. [Process tests](../../../../packages/hack-cli/tests/compose_run.rs) count launches and exercise interruption. | `drift`, `late`, `retry` |

The model considers one service, one selected instance, one publication
and one optional dependency check. It assumes a routable host for the
proxy case. A missing address covers both an unavailable stack and a
disabled setting. A changed input represents an observed difference in
the trust selection, directory identity, prior bytes or installed file.
The model assumes those observations are accurate. It excludes parsing,
address discovery through Docker, certificate contents, changes after
the last observation, and filesystem races within rename. The
[one-off model](../cli-compose-run/COVERAGE.md) covers branch usage,
environment delivery and post-launch cancellation.
