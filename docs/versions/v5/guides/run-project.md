# Run and inspect a project

Use this after [Getting started](../getting-started.md). The examples use the
Compose backend. On `5.0.0-next.38`, use the `hack_v5_compose` helper from
that guide wherever a Compose example says `hack`. The `next` development
branch includes changes that are still missing from this prerelease.

## Start or restart

```sh
hack up --detach
hack ps
hack open
hack restart web
```

For a native-format project on Compose, keep using the same Docker context
and daemon. If Hack reports a change, restore the original Docker settings
and daemon, then run `hack ps --json` for the same project and branch.
An empty list on another daemon can hide services that are still running.
On the `next` branch, after a confirmed stop, a project without storage,
private files or routes can start on a new daemon. If an older project reports
`compose_engine_unknown`, follow the [saved project recovery steps](../../reference/native-compose-commands.md#saved-operations-and-recovery).

Replace `web` with a declared service. Restarting one service skips the project
lifecycle; read the [command reference](../../reference/cli.md) before relying on
hooks or implicit dependencies. Check the app after a restart.

A Compose container can be running while its health check is still starting.
Use `hack projects --json` to see each service's `state`, `health` and `ready`.
A `null` value for `ready` means Hack cannot confirm readiness.

On `5.0.0-next.38`, a cached daemon refresh can show `running` while a
health check is still starting or has failed. A failed inspection or
malformed health result can also leave that status. Check the app directly.

On the `next` branch, Hack inspects the container again after a health event.
A service waiting on a health check shows `starting`. An unhealthy service
shows `degraded`. If an inspection cannot confirm a running container's
state, Hack reports `unknown`.

### Route serving and DNS status

On `5.0.0-next.38`, check the service with `hack ps` and use `hack doctor`
to diagnose local DNS. On Compose, `hack open --json` can include a `hint`
and report `dns: "unresolved"` or, on macOS, `dns: "unconfigured"`.
It does not check whether the route is serving.

On the `next` branch, `hack up`, `hack status` and `hack open` report whether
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

The first command is a finite snapshot. The second follows live output until
Ctrl-C. Both read container logs, and so do `--since` and `--until`. Loki
history and queries (`--loki`, `--query`) need the global logging stack, which
is opt-in: turn it on once with `hack global up --logging`. Without it they
fail with `E_LOGGING_OFF`; they are unavailable in slim environments.

`--services api,worker` reads several services at once. For scripts,
`hack logs --json` is a stable line-per-event stream; `--max-line-bytes <n>`
bounds each line. The stream's fields are in the "Logs JSON stream" reference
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

On the `next` branch, services can start with an `open` preference even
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

If the first start of a native-format project on Compose was interrupted,
check the original Docker engine and run `hack ps --json` for the same
project and branch. Even an empty service list can leave private file helpers.
On `5.0.0-next.38`, `hack down` can say the project never started while the
start is still pending. The `next` branch gives recovery instructions for
this case. To stop the pending start, use `hack down --recover` with the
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
command it prints. On the `next` branch, this also applies to helpers checking
whether a bind mount can reach the data. Cleanup reads the run's record under
`~/.hack/data-cleanup/` and removes the container only on the same engine the
export or import used. These commands work on Compose only; see
[Data backup](https://github.com/hack-dance/hack/blob/next/docs/reference/data-backup.md).

## Native backend

If a service fails while a Compose project is warming up on native, Hack
keeps the project's data. On `5.0.0-next.38`, run
`"$HOME/.hack-next/bin/hack-next" ps` to identify the failed service. Fix
the cause and wait for the previous run to stop before you repeat
`"$HOME/.hack-next/bin/hack-next" up -d`. An earlier retry can return
`E_STARTUP_INCOMPLETE`. See
[Check readiness and retry a failed start](../native/start.md#check-readiness-and-retry-a-failed-start)
for when Hack can wait for cleanup.

On the native engine, a project with a Compose file can start selected
services and their dependencies with `up`, for example
`"$HOME/.hack-next/bin/hack-next" up web`. A native-format project starts
as a whole. In both formats, `restart` applies to the whole project.
See the [native command table and
startup limits](https://github.com/hack-dance/hack/blob/next/docs/native/limits.md) for the supported forms, refusal codes,
and the equivalent Compose capabilities. Live log following is
[under verification](../native/log-follow.md).
