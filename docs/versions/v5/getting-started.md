# First project

Start here: [1. Install](install.md) → **2. First project**.

You need Hack installed, `hack global install` run once on this machine, and
Docker running. Hack runs your services with Docker Compose. Compose is the
default backend everywhere; the native backend is a separate
[preview for Apple Silicon](native/start.md).

```mermaid
---
title: First Compose run
---
sequenceDiagram
  autonumber
  participant You
  participant Hack
  participant Compose
  You->>Hack: init
  Hack-->>You: Review .hack files
  You->>Hack: up
  Hack->>Compose: Start services
  You->>Hack: open and logs
  Hack-->>You: URL and output
  You->>Hack: down
  Hack->>Compose: Stop project
```

## Set up your repository

From the repository you want to run:

```sh
cd your-project
hack init
```

Follow the service and domain prompts. Discovery suggests services from your
app's packages and writes one native-format `.hack/hack.config.json`
(`"schema_version": 1`) with no Compose file; review the images and commands it
proposes. If `.hack/` already exists, review that setup instead of replacing it.

To bring an existing Compose app (or use the legacy Compose layout), run
`hack init --compose --manual` for a scaffold, then put your service
definitions in `.hack/docker-compose.yml`. Adjust relative build and mount
paths for that file's location. Keep the original Compose file until the app
works under Hack.

For a non-interactive setup, `hack init --auto` uses discovery defaults. If it
warns **"No runnable service was found"**, discovery wrote a placeholder `app`
service in `.hack/hack.config.json`. Set that service's image and command to
how your app really starts before `hack up`.

Check `.hack/hack.config.json` with `hack config validate`: its images,
commands, routes and mounts should match your app. Commit the `.hack/`
configuration, but never the project key `.hack.secret.key` or local env
layers. [Project setup](guides/init-project.md) explains discovery, custom
domains and the legacy `--compose` layout.

The desktop project's **Config** tab shows routes, service dependencies and
which file supplies each setting. Choose **Viewing as** to inspect a checkout
and **Env** to select an overlay. Save edits to the layer shown. Route changes
offer a restart, and env-only changes apply the next time a service starts.
The OAuth alias suffix defaults to `gy`. To use a custom suffix, set
`oauth.tld` to one DNS label, such as `dev-test`.
Use `hack config show --json` for the same Compose model from the CLI.
Config omits recognized credentials from service and dependency diagnostics
and hides env overlay names, keys and scopes that contain recognized credentials.
Env cells and Source mask values under password and session credential keys,
including `DB_PWD`, `SESSION_ID` and `COOKIE`. Config also masks recognized
Stripe secret keys under ordinary names.

## Start and open

```sh
hack config validate
hack up --detach
hack ps
hack open
```

`hack up --detach` starts the services in the background and ends with the
project's address, such as `https://your-project.hack.local`. If it stops
before the project is ready, look for the `!` line: it names the blocker and the
command to run next. To see Docker Compose's full output, run `hack up` in the
foreground.

`hack ps` lists services with their address and state. `hack ps --wide` adds
container names, exit codes and ports. `hack ps --copies` lists this project's
checkouts and branch instances together.

`hack open` opens the app in your browser. If a project has several addresses,
choose the app's route. Sign in or load a page that reads data to check the app
itself.

### How long a first start takes

A first start can take minutes. Later starts are faster because the images
exist and the database is already migrated. `hack up --detach` runs in two
phases, each with its own limit:

| Phase | What happens | Limit | Raise it with |
| --- | --- | --- | --- |
| Images | Build or pull images, create containers | 30 minutes | `HACK_COMPOSE_IMAGE_TIMEOUT_MS` |
| Start | Start containers, wait on `depends_on` | 90 seconds without progress | `HACK_COMPOSE_STARTUP_TIMEOUT_MS` |
| Start, while a one-shot runs | The same phase, counted as a whole | 30 minutes in all | `HACK_COMPOSE_STARTUP_CEILING_MS` |

A **one-shot** is a service that runs once and exits, such as a migration.
Another service waits for it with
`depends_on: <name>: condition: service_completed_successfully`. While a
one-shot runs, the 90 seconds do not count down; the 30-minute ceiling limits
the whole start phase.

Values are milliseconds. Set them for one command, or set the two start limits
for the project in `.hack/hack.config.json`:

```sh
HACK_COMPOSE_STARTUP_CEILING_MS=3600000 hack up --detach
```

```json
{
  "compose": {
    "startupTimeoutMs": 180000,
    "startupCeilingMs": 3600000
  }
}
```

If the start hits the ceiling while a one-shot still runs, the
`E_STARTUP_TIMEOUT` error names that service. Wait until `hack ps` shows it
`exited`, read `hack logs <service>` if its exit code is not 0, then run
`hack up --detach` again. Don't run `hack restart` or `hack down` while a
migration runs: both stop it mid-run.

Foreground `hack up` has no start limit.

## Read logs and stop

```sh
hack logs --no-follow --tail 50
hack logs --follow
```

The first command prints recent lines. The second keeps watching; Ctrl-C stops
watching, not the project. Plain `hack logs` follows in a terminal; without one
(a script, a CI job, an agent) or with `--no-interactive`, it prints what exists
and exits unless you pass `--follow`. Logs can contain secret values, so don't paste raw
logs into a public issue.

```sh
hack down
```

This stops the project. It keeps named volumes, so your data survives, and it
leaves the shared proxy running for other projects. In a foreground `hack up`,
Ctrl-C also stops the project, but skips `down` hooks; use `hack down` when the
project declares them.

A native-format project (`"schema_version": 1` in `.hack/hack.config.json`)
accepts both forms too. Its foreground `hack up` prints the address line and then
follows the service logs; Ctrl-C there runs the same stop as `hack down`, down
hooks included. `hack up --detach`, `hack restart` and `hack down` end with the
same closing lines as above.

## Next steps

- [Run and inspect](guides/run-project.md): selecting services, log history and
  restarts.
- [Branches and worktrees](guides/parallel-work.md): run several copies at once.
- [Share environment and secrets](guides/share-environment.md).
- To start a project at login, use `hack up --detach --always` and install the
  login daemon with `hack daemon install`. `hack doctor` explains why a project
  can't start automatically.
- If something fails, run `hack doctor` and see [Troubleshooting](troubleshooting.md).
