# Logs JSON stream

`hack logs --json` writes newline-delimited JSON (ndjson): one object per line
on stdout. This stream is a stable contract, `hack.logs.v1`, for scripts and for
the desktop app's Logs tab. Fields may be added in v1; none are removed or
renamed.

```sh
hack logs --json --no-follow --tail 200
hack logs --json --services api,worker
hack logs --json --services api --max-line-bytes 65536
```

## Lines

```mermaid
stateDiagram-v2
  [*] --> start: first line, carries schema
  start --> log
  log --> log
  start --> notice
  log --> notice
  notice --> log
  log --> error
  start --> error
  error --> end
  log --> end
  start --> end
  end --> [*]: last line
```

Every line has `type` and `ts` (ISO 8601). Lines also carry `backend`
(`compose`, `loki` or `native`) and, when known, `project` and `branch`.

| `type` | Meaning | Extra fields |
| --- | --- | --- |
| `start` | Always the first line. | `schema: "hack.logs.v1"`, `follow`, and when set `services`, `since`, `until`, `max_line_bytes` |
| `log` | One log entry. | `entry` (below) |
| `notice` | Information for a person; safe to ignore. | `message` |
| `heartbeat` | Reserved for a quiet follow; current backends do not send it. | none |
| `error` | The backend failed; an `end` follows. | `message` |
| `end` | Always the last line of a stream that finished. | `reason`, and sometimes `phase`, `message` |

Only the `start` line has `schema`. A stream that stops without an `end` line
was interrupted, for example because the reader stopped the process. A
finite Compose read waits for both output streams and the process exit.
If Docker reports that its logging driver cannot read logs and the local
logging stack is off, an implicit snapshot can emit a Loki `error` inside
the Compose stream. It then closes with `exit:1`. An explicit `--compose`
keeps the original Docker diagnostic and exit status.

`end.reason` is `eof` when the backend finished cleanly, `closed` when a Loki
follow closed cleanly, `exit:<n>` when the backend process exited with status
`n`, and `error` after an `error` line. Native follow can also end with
`native_log_service_stopped` (the followed service stopped) and adds `phase`
and `message` to a failed end. Treat `error` and `exit:<n>`
with nonzero `n` as failure; the other reasons are a normal finish.

### `entry`

| Field | Meaning |
| --- | --- |
| `source` | `compose`, `loki` or `native` |
| `message` | The log text, without the service prefix or timestamp |
| `raw` | The line as the backend returned it |
| `service`, `instance`, `project` | Where the line came from, when known |
| `stream` | `stdout` or `stderr`, when known |
| `timestamp`, `timestamp_ns` | Engine time, when known |
| `level`, `fields` | Parsed from structured (JSON) log lines |
| `truncated` | `true` when `message` or `raw` was cut to a byte bound |
| `partial` | `true` when the stream ended before the line's newline |

## Options

Compose logs read the resolved project using its saved Docker connection
settings. If an overlay specifies a separate Docker config, Logs uses its
context and TLS paths with the launcher's plugin directories. Application
values from the project overlay are excluded from the Docker log process.

- `--services a,b` selects services. Hack adds a positional service to
  the list. Compose reads persistent processes from the lifecycle log
  and sends the remaining declared services to Docker. An unknown name
  goes to Docker only when no lifecycle state or log exists and the
  command is reading a snapshot. Loki uses the list to build its selector.
  For native logs, pass one service as the argument.
- For a lifecycle log, `--tail` counts lines before service and time
  filtering. The entry keeps the original message in both `message` and
  `raw`. With `--follow`, Hack waits for a missing file. A mixed stream
  finishes when Docker exits and its output drains. A lifecycle-only
  stream keeps waiting until you stop it.
- `--max-line-bytes <n>`: keep at most `n` UTF-8 bytes of each entry's
  `message` and `raw`, cutting on a character boundary. A cut entry has
  `truncated: true` and no `fields`. `n` is a whole number from 1 to 1,048,576.
  It requires `--json`. Native logs do not accept it yet; native follow
  already cuts lines at 64 KiB and marks them `truncated`.

## Refusals

A refusal before the stream starts, such as an invalid option, is not a
stream. With `--json` it is one standard envelope on stdout and a nonzero exit:

```json
{ "ok": false, "error": { "code": "E_USAGE", "message": "--max-line-bytes requires a whole number from 1 to 1048576." } }
```

With `--expect-compose-project`, Hack checks the saved Docker connection
before and after listing containers. A stale project key, an incomplete
listing or a selected container with unknown or foreign ownership gives
`E_COMPOSE_FAILED`. A saved Docker connection or daemon mismatch gives
`E_USAGE`. These refusals precede the `start` event, even if the requested
service only writes to the lifecycle log.

On the native backend (`HACK_RUNTIME_BACKEND=native`), a refused follow keeps
stdout for stream lines only: the same envelope, as one line, goes to stderr.

## Native exceptions

Native `hack logs --json --no-follow` still prints one snapshot object, not
this stream. For a native-format project on the native engine, see
[authored native commands](native-authored-commands.md).

## Native-format projects on the Compose backend

A native-format project (`.hack/hack.config.json` with `schema_version`) on the
Compose backend writes this same stream, with the same records as a
Compose-format project, from the same writer. `backend` is `compose`, and
`project` is the generated Compose project name, the `composeProject` that
`hack ps --json` reports. The service argument, `--follow`, `--no-follow` and
`--tail` work as for plain logs. `--since`, `--until`, `--services`,
`--max-line-bytes`, `--query`, `--loki`, `--profile` and `--pretty` are refused
with the envelope above before anything is read.

Ctrl-C or SIGTERM ends a follow without an `end` line, so the stream reads as
interrupted, and the exit status is 130 or 143. Every line written is one whole
record; text the stream held without a newline comes out as one entry with
`partial: true`.
