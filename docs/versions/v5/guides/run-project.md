# Run and inspect a project

Use this after [Getting started](../getting-started.md). The examples use the
Compose backend. On `5.0.0-next.39`, use the `hack_v5_compose` helper from
that guide wherever a Compose example says `hack`. Notes about .38 describe
the older release.

## Start or restart

```sh
hack up --detach
hack ps
hack open
hack restart web
```

To follow Compose logs as the project starts, run `hack up` without
`--detach`. Press Ctrl-C once and wait for Compose to stop the services.
Services can use their configured shutdown periods. Hack forwards a
second Ctrl-C to the Docker client. Afterward, run `hack ps` to check
the project. Use `hack down` to remove the stopped containers.

On the native engine, repeating `hack up --detach` for a running native-format
project checks the live services and any environment or profiles you asked
for. A successful repeat leaves the existing run in place. Use `hack restart`
to apply edits. To change the environment or profiles, run `hack down` first
and start again with the new selection. Keep the same `--path` and `--branch`
on each command.

On the native engine, `hack ps --json` can report `pending` with an empty
service list. Hack recorded the start but hasn't confirmed that it reached
Ready. Check the terminal where you ran `hack up`. If it's still starting,
wait or stop it there. If it exited, use `hack down` with the same project
and branch to check for state left by the attempt.

For a routed native service, `hack ps` shows the HTTPS address on this
machine. With OAuth enabled, it prefers the host that `hack open` would
use if the current run serves it. Otherwise it shows the first host the
run published. If Hack can't confirm a port, the table shows `no address`
and the JSON service entry omits `address`.

If native setup is incomplete, a noninteractive start prints the setup
command for your installation. Review the [native setup steps](../install.md#turn-on-the-native-engine-preview)
before accepting downloads. With `--json`, read the setup state in
`error.detail.runtime_setup`. Warnings about project settings go to stderr.

For a native startup timeline, run `hack up --detach --timings`.
The timeline goes to stderr. On a repeat start, a milestone can say
`not observed` because the services started during an earlier command.
Use `--timings-file startup.jsonl` to save the records in a new file.
Choose a new name for each run. With `--json`, a successful start includes
timing records in its result when collection is available.

To time a native status check, run `hack ps --json --timings`.
The timeline goes to stderr and stdout still contains the usual JSON.
Use `hack down --timings` when you're ready to stop the project. Both
commands also accept `--timings-file`. If the file exists, Hack leaves
it alone and runs the command without collecting timings.

A native-format project can set `native.startTimeoutSeconds` up to 300
seconds on the native engine. `HACK_COMPOSE_STARTUP_TIMEOUT_MS` overrides
the project value for one invocation. The launcher checks the project cap
before a fresh start. An existing run can keep running after a deadline edit.
Save any failed-start diagnostics you need before running `hack up` or
`hack down` again, even for a different branch of the project.

For a native-format project on Compose, keep using the same Docker context
and daemon. If Hack reports a change, restore the original Docker settings
and daemon, then run `hack ps --json` for the same project and branch.
An empty list on another daemon can hide services that are still running.
In .39, after a confirmed stop, a project without storage,
private files or routes can start on a new daemon. If an older project reports
`compose_engine_unknown`, follow the [saved project recovery steps](../../reference/native-compose-commands.md#saved-operations-and-recovery).

Replace `web` with a declared service. Restarting one service skips the project
lifecycle; read the [command reference](../../reference/cli.md) before relying on
hooks or implicit dependencies. Check the app after a restart.

After editing environment files, run `hack ps` for the same Compose project
and branch. If the running environment is stale, review the suggested
`hack env apply` command. It can target a single service or restart the
whole instance. In JSON, look for `env.stale` and `env.applyCommand`.

A Compose container can be running while its health check is still starting.
Use `hack projects --json` to see each service's `state`, `health` and `ready`.
A `null` value for `ready` means Hack cannot confirm readiness.

In .39, Hack inspects the container again after a health event. A service
waiting on a health check shows `starting`. An unhealthy service shows
`degraded`. If an inspection cannot confirm a running container's state,
Hack reports `unknown`. A cached .38 status can still say `running` in
these cases. Check the app directly.

### Route serving and DNS status

In .39, `hack up`, `hack status` and `hack open` report whether
each project route is serving (`serving`, `not serving`, or `serving unknown` when runtime
observation is unavailable) and whether its hostname resolves locally
(`resolves`, `unconfigured`, `wrong address`, or `unknown` when a lookup fails
or times out).

- When DNS is `unconfigured` or `wrong address`, output includes the single
  command to repair it (`hack global install` on Compose, `hack doctor --fix`
  for built-in native domains, or `hack global dns activate --domain <suffix>`
  for custom native domains) and, when a serving container publishes a direct
  loopback TCP binding matching the route's upstream port, a working loopback
  URL preserving the published bind address (for example `http://127.0.0.1:<port>`
  or `http://[::1]:<port>`).
- Failed or timed-out lookups report `dns: "unknown"` with no repair command.
- `hack status --branch feat` shows the selected copy's routes. On Compose,
  Hack reads the scheme, port and serving state from each branch container.
  Routes unique to a stopped replica stay marked as stopped even when another
  replica is running.
- Stopped projects never mark routes as serving and omit loopback URLs.
  `hack open` warns without launching a browser only when a project route is
  positively observed as stopped (`serving: false`); when serving is `true` or
  `"unknown"`, or for explicit external URLs outside the project, the URL is
  still opened or printed. In headless environments, `hack open` still writes
  only the URL to stdout and prints route notes to stderr.
- `--json` includes structured `routes` entries on `up` and `status` and
  route fields (`serving`, `dns`, and when applicable `resolved_addresses`,
  `dns_fix_command`, `loopback_url`, `hint`) on `open`.

## Read logs

```sh
hack logs web --no-follow --tail 100
hack logs web
hack logs --loki --since 2h --pretty
```

The first command prints a snapshot. The second follows live output in an
interactive terminal. When you pipe the output or use `--no-interactive`,
it prints a snapshot unless you add `--follow`.

With global logging off, `hack logs web --since 2d --until 1h` reads
container logs from two days ago through one hour ago. Use `--compose`
to bypass Loki for a snapshot without a time range. Loki history and queries
(`--loki`, `--query`) need the optional logging stack or a configured Loki
URL. Turn on the local stack with `hack global up --logging`. Without
either, those requests fail with `E_LOGGING_OFF`. Slim environments omit Loki.

If you pin a Compose copy with `--expect-compose-project`, Hack checks
the saved Docker connection and the checkout that owns each selected
container before showing logs. If the project name changed, refresh
the listing and select the copy again.

On Compose, `hack logs --services api,worker` can show a container and
a persistent lifecycle process together. To wait for the first output
of a persistent process, run `hack logs worker --follow`. Use Ctrl-C to
stop following it. For scripts,
`hack logs --json` is a stable line-per-event stream; `--max-line-bytes <n>`
bounds each entry's message and raw text separately in UTF-8 bytes. The stream's fields are in the "Logs JSON stream" reference
page of the current source. A native-format project on the Compose backend
writes the same stream for `hack logs --json`, with its service argument,
`--follow`, `--no-follow` and `--tail`; `--services`, `--since`, `--until` and
`--max-line-bytes` are not supported there yet.

## Open a saved route

For a native-format project on Compose, `hack open` uses the route saved by
the last start of that instance. On `5.0.0-next.38`, a missing start or
missing HTTP route can both produce `E_NATIVE_PROJECT_UNSUPPORTED`. Check
that the project has an HTTP route, then start it from the project root.

```sh
HACK_RUNTIME_BACKEND=compose hack up -d
HACK_RUNTIME_BACKEND=compose hack open
```

Use your installed v5 launcher for both commands. If you selected a branch,
repeat the same `--branch` on both. A saved address can still exist after a
stop, so check the app separately.

In .39, services can start with an `open` preference even
after you remove the last route. Check `error.detail.reason` in
`hack open --json`. For `not_started`, start that instance. For
`no_http_route`, add an HTTP route under `routes.http` and start the
same instance again.

## Stop

Use `hack activity --json --project <name> --limit 50` to read recent lifecycle
actions, newest first. The private log records registered project, branch and
service names, origin, backend, outcome, error code, failure phase and duration.
It excludes environment values, command lines and paths. Logging failures do not
change the lifecycle command's exit code.

```sh
hack down
```

Use ordinary shutdown after review. Inspect reported failures rather than issuing
broad cleanup commands. `hack projects prune --project <name>` scopes stale
registry and container cleanup to one project family.

A `kill timeout` warning means a service used its grace period and the
runtime forced it to stop. Check `killTimeouts` in `hack down --json` for
the service names and the time each waited in milliseconds. Hack omits
the field when it has no confirmed timeout. It never estimates a Direct VM
timeout from the total duration of `hack down`. Direct guests in .39 and
earlier do not report this detail.

Direct VMM normally allows 3 seconds per service, subject to the time left
for shutdown. Docker Compose normally allows 10 seconds. Set
`shutdown.grace` in a native project or `stop_grace_period` in a Compose
file. The `--timeout` override only applies to Compose.

If the first start of a native-format project on Compose was interrupted,
check the original Docker engine and run `hack ps --json` for the same
project and branch. Even an empty service list can leave private file helpers.
In .39, `hack down` gives recovery instructions for a pending first start.
On .38, it can say the project never started. In .39, use `hack down --recover` with the
same selection. Recovery skips project shutdown hooks and keeps data volumes.

`hack down` keeps the project's data. On the native backend, or for a
native-format project on the Compose backend, `hack down --remove-data` deletes
it as well. It asks first (`--yes` skips the question; `--json` needs `--yes`),
stops the project, then removes only the data volumes Hack created for it.
Nothing is removed if the stop cannot be confirmed. On the Compose backend,
`--json` lists the removed volumes; see
[removing the project's data](https://github.com/hack-dance/hack/blob/next/docs/reference/native-compose-commands.md#removing-the-projects-data).

## Back up and restore volume data

After `hack down`, `hack data export` copies the project's own Compose named
volumes into verified tar files under `~/.hack/data-backups/` (or `--out <dir>`).
Volume keys must fit the 251-byte limit for `<key>.tar`.
It refuses while the project runs and skips external and foreign volumes.
`hack data import <backup>` restores one into the project's volumes after
checking every tar’s bytes and tree digest against the manifest. It also verifies
the restored files. It never overwrites a
volume that holds data. Use `--from-project <name>` to restore a backup taken
from another Compose project, such as a branch instance. If a refusal reports a
helper container it could not track or confirm removed, run the `hack data cleanup --nonce …`
command it prints. In .39, this also applies to helpers checking
whether a bind mount can reach the data. Cleanup reads the run's record under
`~/.hack/data-cleanup/` and removes the container only on the same engine the
export or import used. These commands work on Compose only; see
[Data backup](https://github.com/hack-dance/hack/blob/next/docs/reference/data-backup.md).

## Native backend

If a service fails while a Compose project is warming up on native, Hack
keeps the project's data. On .39, a retry of the whole project waits up
to 35 seconds for cleanup. On .38, run
`"$HOME/.hack-next/bin/hack-next" ps` to identify the failed service. Fix
the cause and wait for the previous run to stop before you repeat
`"$HOME/.hack-next/bin/hack-next" up -d`. An earlier retry can return
`E_STARTUP_INCOMPLETE`. See
[Check readiness and retry a failed start](../native/start.md#check-readiness-and-retry-a-failed-start)
for when Hack can wait for cleanup.

If a Compose command contains a regular expression such as `/ready$/`,
write it as `/ready$$/` on .39. Otherwise the native engine can refuse
startup before the VM boots. Builds from `next` accept both spellings in a
command argument and pass `/ready$/` to the service. Keep using `$$`
inside an interpolation default such as `${PATTERN:-/ready$$/}`.

On the native engine, a project with a Compose file can start selected
services and their dependencies with `up`, for example
`"$HOME/.hack-next/bin/hack-next" up web`. A native-format project starts
as a whole. In both formats, `restart` applies to the whole project.
See the [native command table and
startup limits](https://github.com/hack-dance/hack/blob/next/docs/native/limits.md) for the supported forms, refusal codes,
and the equivalent Compose capabilities. Live log following is
[under verification](../native/log-follow.md).
