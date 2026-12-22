# Compose lifecycle log selection and follow

[CliComposeCompanion](CliComposeCompanion.tla) follows one request for
a fixed Compose label. The CLI can read the project log, run Docker, or
do both. A request for a persistent process can wait for the first log
without ever starting Docker.

| Property | Implementation and regression | Negative controls |
| --- | --- | --- |
| `Selection` | [Route selection](../../../../packages/hack-cli/src/compose/log_snapshot/lifecycle.rs) checks the journal and partitions services. [Preparation](../../../../packages/hack-cli/src/compose/log_snapshot.rs) rechecks the route before output. [Tests](../../../../packages/hack-cli/tests/compose_logs/lifecycle.rs) cover mixed and persistent names, unknown services, legacy files, invalid state and late creation. | `negative` admits an unsafe input. `changed` ignores a changed selection. `omit` drops a requested container. `persistent` and `unknown` dispatch a lifecycle-only request to Docker. `late` skips an absent log on follow. |
| `CleanStart` | [The cursor](../../../../packages/hack-cli/src/compose/log_snapshot/lifecycle/tail.rs) discards the prior partial line on observed truncation or replacement. The terminal test writes partial lines across both changes. | `splice` keeps a partial line from the previous file. |
| `NoReplay` | [The reader](../../../../packages/hack-cli/src/compose/log_snapshot/reader.rs) owns errors and cancellation after dispatch. Tests replace the log with a symlink, interrupt a terminal and close a pager. | `replay` transfers after a refused replacement. `cancel` transfers after interruption. |
| `StayAttached`, `Complete` | [The reader](../../../../packages/hack-cli/src/compose/log_snapshot/reader.rs) waits for the companion and any [Docker reader](../cli-compose-logs/COVERAGE.md). Tests cover a late file and the last unterminated stderr record before a nonzero exit. | `detach` drains a live companion. `docker`, `drain` and `idle` finish with an active client, unread snapshot or waiting lifecycle-only follow. |

TLC explored 384 distinct states to depth 6 with one worker and a 512 MiB
heap. Each of the thirteen negative controls violated its named invariant
with the expected final-state evidence.

The bound is one selection, an optional Docker reader, one generation
change and one partial line per generation. The model treats a verified
Docker exit and both EOFs as one observation. It assumes that the file
poll reports an observed change and that the reader can resume after
writing. It gives no liveness guarantee. It omits byte offsets, timestamp
parsing, repeated rotations between polls, actual OS identity checks,
real Docker and live Loki.
