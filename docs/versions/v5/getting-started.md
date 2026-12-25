# First project

Start here: [1. Install](install.md) → **2. First project**.

This walkthrough uses **v5 with Docker Compose**. Run
[Compose machine setup](install.md#set-up-the-machine) and start Docker.
For Hack VMM on Apple Silicon, follow [Try native](native/start.md) instead.
For stable v4.3.1, use [the v4 guide](/docs/v4).

On the [v5 prerelease](native/install.md), Compose shares the standard Hack
home by default. [Stop the stable daemon](native/install.md#stop-stable-hackd-before-a-compose-run)
before you start and use only the candidate CLI until you finish. In a new
terminal, define this helper for the examples below.

```sh
hack_v5_compose() {
  HACK_RUNTIME_BACKEND=compose "$HOME/.hack-next/bin/hack-next" "$@"
}
hack_v5_compose --version
```

Check for `5.0.0-next.38`. The helper applies the override to each command
without changing your shell's default engine. In the text, `hack` refers to
that same CLI. For a standard v5 build, replace the helper above with
the following definition to keep every command in this tutorial on Compose,
including on an Apple Silicon Mac that would select native.

```sh
hack_v5_compose() {
  HACK_RUNTIME_BACKEND=compose hack "$@"
}
```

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

In your project directory, initialize the checkout once.

```sh
cd your-project
hack_v5_compose init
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
hack_v5_compose config validate
hack_v5_compose up --detach
hack_v5_compose ps
hack_v5_compose open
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
HACK_COMPOSE_STARTUP_CEILING_MS=3600000 hack_v5_compose up --detach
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
hack_v5_compose logs --no-follow --tail 50
hack_v5_compose logs --follow
```

The first command prints recent lines. The second keeps watching; Ctrl-C stops
watching, not the project. Plain `hack logs` follows in a terminal; without one
(a script, a CI job, an agent) or with `--no-interactive`, it prints what exists
and exits unless you pass `--follow`. Logs can contain secret values, so don't paste raw
logs into a public issue.

```sh
hack_v5_compose down
```

This stops the project. It keeps named volumes, so your data survives, and it
leaves the shared proxy running for other projects. In a foreground `hack up`,
press Ctrl-C once and wait for Hack to check that the containers stopped.
A second Ctrl-C forces the stop. Use `hack down` when the project declares
`down` hooks, which Ctrl-C skips.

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
- With a standard v5 install, use `hack up --detach --always` to start a project at login and install the
  login daemon with `hack daemon install`. `hack doctor` explains why a project
  can't start automatically.
- If something fails, run `hack doctor` and see [Troubleshooting](troubleshooting.md).
