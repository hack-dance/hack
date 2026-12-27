# Choose where a command runs

Hack can run a command in three places.

| Command | Runs in | Use it when |
| --- | --- | --- |
| `hack exec <service> -- <command>` | A service container that is already running | You need that container's files or processes. |
| `hack run <service> <command>` | A new, one-off container for that service | You run a task such as a migration or a test. |
| `hack host exec -- <command>` | Your host shell, with the project's environment | The tool is installed on the host, not in a container. |

```sh
hack exec web -- node --version
hack run web node --version
hack host exec --scope web -- node --version
```

Replace `web` and the command with your project's actual service and tool.
`hack host exec` also accepts `--service web`, the name `hack env` commands use
for the same scope. The three examples report the installed Node version in three execution contexts; they
install nothing. The host path needs Node on the host.

To work in the project directory with those values, run `hack host shell --scope web`
or `hack env shell --service web`. Both open your login shell on the host.
The default host view converts service addresses in host and URL variables
to loopback. Add `--target compose` to keep the container addresses and
skip the host overrides. Exit the shell to return to your previous environment.

In a terminal, press Ctrl-C to cancel the command or Ctrl-Z to suspend
it. Run `fg` in the same shell to resume. A program can still read a
prompt from the terminal when its standard input comes from a pipe.

For a finite task with piped input, use `hack host exec --timeout 60 -- <command>`.
The timeout is in seconds. Hack stops the command's process group and exits
with status 124 on timeout. Without `--timeout`, there is no deadline.
`--lifetime persistent` labels a long-running command for inspection and
keeps it attached.

Use `hack host ps` to check a host command's lifetime, CPU time and exit
status. If the wrapper disappeared while the command is still running,
review the process before starting a second copy. Listing commands never
stops them.

Hack options go before the command tail. After the service name or `--`, everything
is passed through unchanged, so a child's `--json` or `--help` is never read as a
Hack flag.

For a running Compose service, foreground `hack exec` reuses the files from
`hack up`. An ordinary request skips the initial status check. When you pin
the copy with `--expect-compose-project`, Hack first checks that every
matching replica belongs to this checkout, including stopped replicas.
You can pipe data in and capture the command's output. If the service's
environment changed since startup, Hack warns on stderr. Run
`hack restart web` to apply the new values to `web`.

Use `hack exec --branch review-work web pwd` to run a command in a
specific Compose copy. In a linked worktree, Hack reports the selected
branch on stderr. It updates the checkout's local usage time and leaves
the tracked branch registry unchanged.

If the command exits with status 1, Hack checks whether the service is
running. For a stopped service, Hack suggests `hack up -d` or `hack run`.
If the service is running, you get the command's own error. Hack never
retries the command.

For a foreground Compose task, `hack run` checks whether the selected
service is running. If it can reuse the service's dependencies, it adds
`--no-deps`. When the check fails or you select a different environment,
Compose handles the dependencies. You can pipe input to the task and
capture its output. Hack returns the task's exit code.

Use `hack run --branch review-work web pwd` to run a one-off task in
the same Compose copy. Hack prepares that branch's hostnames and records
usage in the checkout. In a linked worktree, you can omit `--branch`.
Hack reports the selected branch on stderr so you can pipe the task's
output to another command.

When your task uses managed environment variables, `hack run` prepares
references for the other services too. Compose can then start a dependency
with its own values. The generated file contains only variable names and
references. Use `hack env explain api.PORT` to see which layer supplied `PORT`
for the `api` service. For an encrypted layer, Hack rechecks the key
source before launch. If you change the layer or its key while a command
is starting, check the running service before retrying. Hack never replays
a command after handing it to the runtime.

To give a Compose task a name for a service on your host, run
`hack internal extra-hosts set api.test host-gateway`. Check the file
that supplied each managed alias with `hack internal extra-hosts list --origins`.
Run `hack restart` to apply changes to containers that are already running.

A one-off `hack run` uses the checkout's aliases immediately. A local value
overrides `internal.extra_hosts` in project settings. Both take precedence
over inherited values. The list command shows only managed files.
In a linked checkout that
inherits from a primary, `hack internal extra-hosts unset api.test` hides
the managed alias here and leaves the primary file unchanged.

Only services on the `hack-dev` network get the internal DNS server.
Hack mounts your local CA read-only when available. If the combined
trust bundle is missing, run `hack global trust` to make internal TLS
work for tools that use the system's public roots.

With internal DNS enabled and the global stack installed, `hack run`
can use the proxy and DNS addresses that Hack recorded for the current
Docker engine. If the record is missing or the stack has changed,
Hack looks up both containers once before starting the task.

If a task that used recorded addresses fails, Hack checks those addresses
once. If they changed, Hack updates the override for the next invocation
and tells you on stderr. The task keeps its original exit code. Hack never
repeats it automatically because it may already have done some work.
Retry it yourself if the failure was a name or connection error.

```mermaid
---
title: Compose commands with internal DNS and an installed proxy
---
flowchart TD
  E[hack exec] --> F[Reuse stored files]
  F --> X[docker compose exec]
  R[hack run] --> Q{Trusted address record?}
  Q -- yes --> O[Prepare the override]
  Q -- no --> I[Look up both containers]
  I --> O
  O --> RUN[docker compose run]
  RUN -- succeeded --> D[Return task exit code]
  RUN -- failed --> A{Used the record?}
  A -- no --> D
  A -- yes --> C[Check both addresses]
  C -- unchanged --> D
  C -- check failed --> D
  C -- changed --> U[Update the next run]
  U --> D
```

## Manage services in the terminal

Run `hack tui`. Use the arrow keys to select a Compose service. Press
`U` to start it detached, `D` to stop it, or `R` to restart it. The
dashboard checks the project and service again before running the local
command. If the selection disappears or the project changes, it cancels
that request. Service actions are unavailable for Native and host processes.

Lowercase `u`, `d` and `r` still apply to the entire project. Press `?`
for shortcuts. Pressing `q` while the dashboard checks a service cancels
the request. Once a command has started, `q` restores the terminal and
waits for that command to finish.

## Browse a service's files

```sh
hack files ls --json api .
hack files cat --json --branch feature-search api /app/search.config.ts
```

`files` reads the lowest-numbered running Compose replica owned by the
selected checkout. Relative paths start in the container's working
directory. A linked worktree selects its branch instance the same way as
`hack exec`. To choose another checkout, pass `--path <checkout>`. A saved
launch keeps its environment selection if you change the project default.
If you pass `--expect-compose-project` and the project name or recorded
Docker connection has changed, refresh the listing before reading files.

Without `--json`, `ls` prints each source and a quoted name, separated by
a tab. `cat` writes text exactly as stored, including the final newline if
present. Use `--json` for binary files and files larger than 64 KiB.

With `--json`, both commands return a `hack.files.v1` success envelope.
The `entry` describes the resolved target. For directory listings,
`entries` includes direct
children, including dotfiles. Each entry has a `source` of `worktree`,
`volume` or `container`. The deepest actual mount determines the source.
Worktree entries also carry `hostPath` for the corresponding checkout path.
Files read through an SSH or TCP Docker endpoint stay in the container or
its named volumes. Listings are limited to 2,000 children. If the listing
exceeds the limit, the command fails without returning a partial list.

`cat` returns the first 64 KiB with an `encoding` of `utf8` or `base64` and sets
`truncated` if there are more bytes. These commands use `sh`, `readlink`,
`stat`, `timeout` and `head` in the container.

## Overlay and scope

These two words answer two different questions.

- An **overlay** answers "which environment?" It is a named set of values, such
  as `qa` or `staging`, stored in `.hack/hack.env.<name>.yaml`. You choose it
  with `--env <name>`. A value in an overlay wins over the same key in the base
  file, `.hack/hack.env.default.yaml`.
- A **scope** answers "who receives this value?" Inside every env file, values
  sit under `global` (every service and the host), under a service name (only
  that service), or under `host` (only commands that run on the host).

One env file shows both. This is the `qa` overlay, with three scopes:

```yaml
# .hack/hack.env.qa.yaml
values:
  global:
    API_BASE_URL: "https://api.example.com"
  api:
    PORT: "4000"
  host:
    PORT: "4100"
```

| Command | Overlay | Scope it reads | `PORT` |
| --- | --- | --- | --- |
| `hack up --env qa` | `qa` | `global`, then each service's own | `4000` in `api`; not set by this file elsewhere |
| `hack run --env qa api env` | `qa` | `global`, then `api` | `4000` |
| `hack host exec --env qa -- env` | `qa` | `global`, then `host` | `4100` |
| `hack host exec --env qa --scope api -- env` | `qa` | `global`, then `api`, then `host` | `4100` |
| `hack up` (no default overlay set) | base only | from `.hack/hack.env.default.yaml` | not from this file |

Only host commands (`hack host exec`, `hack host shell`) take an env scope with
`--scope`. It only chooses which values Hack injects. The command still runs on the host.

Within each file, Hack applies `global`, then the service, then `host`. A later
file wins over an earlier one whatever the scope, and machine-local
`.local.yaml` files come last.

To choose the overlay:

- `--env <name>` selects that overlay.
- `--env base` (also `default` or `none`) selects the base file only.
- With no `--env`, Hack uses the project's default overlay, if
  `.hack/hack.config.json` sets `env.defaultOverlay`. Otherwise it uses the base
  file only.

See [Share environment and secrets](share-environment.md) for how to list
overlays and set values.

## A running project keeps its overlay

For a Compose file on the Compose backend, `hack exec` and `hack run` use
the running project's overlay when you omit `--env`. `hack down` and
`hack restart` do the same. Projects with a native project document follow
the separate rules below.

```mermaid
---
title: Which overlay exec and run use
---
flowchart TD
  Start["hack exec or hack run"] --> Given{"--env given?"}
  Given -->|no| Recorded{"Project running?"}
  Recorded -->|yes| Running["Use the running overlay"]
  Recorded -->|no| Default["Default overlay, else base"]
  Given -->|yes| Other{"Running with another?"}
  Other -->|no| UseGiven["Use the given overlay"]
  Other -->|yes, run| UseGiven
  Other -->|yes, exec| Refuse["exec refuses"]
  class Running ok
  class Refuse fail
```

After `hack up --env qa`, `hack exec` uses the running service's environment.
You can verify one nonsecret setting without printing the environment. For
example, if the `api` service has `APP_MODE=qa` in that overlay and includes
`/bin/sh`, run these commands in the same checkout.

```sh
hack env list --env qa --service api
hack env explain APP_MODE --env qa --service api --target compose
hack exec api -- /bin/sh -ec 'test "$APP_MODE" = qa'
```

The first command lists the configured names and scopes. The second shows the
source a service would use. `--target compose` excludes host overrides. The
last command checks what the running service actually sees. Single quotes
let the service shell expand `$APP_MODE`. After a file edit, the service can
still have its previous value.

If you pass an `--env` that differs from the running overlay, `exec` refuses and
names both:

```text
The running stack uses env qa, but this exec request asks for env base.
Omit --env to exec with the running env qa, or restart the stack with
`hack restart --env base` first.
```

With a Compose file on the Compose backend, `hack run` can use a different
overlay. Compose decides which dependencies to start in the same project.
Changing the overlay alone does not isolate those dependencies.

`hack logs`, `hack ps` and `hack open` do not read an overlay at all.

### Native project document on the Compose backend

If you use `.hack/hack.project.json` or `.hack/hack.config.json` with
`schema_version`, pass the running overlay and profiles explicitly to
`hack run`. Otherwise the defaults can select different inputs.

For example, if you started `api` with `--env qa --profile dev`, use
`hack run --env qa --profile dev api -- /bin/sh -ec 'test "$APP_MODE" = qa'`.
If you change a setting that the service uses, `hack exec` still sees the
running container's value. `hack run` can refuse to start because the inputs
differ from the saved run. Use `hack restart --env qa --profile dev` to
apply the change before retrying.

## Agents

An agent uses the same model. Ask it to read project instructions, select the
intended host and instance, and inspect state before running data-changing
commands such as migrations, which need their own project-specific checks.

## Native backend (beta)

For native-format projects, check `hack ps` for the same project and branch.
If startup is pending, `hack exec` and `hack run` refuse the command before
it starts. Wait for the project to reach Ready before trying again.

If your project has env files and Hack cannot find the startup selection
for this run, the command did not run. Retry in a moment if the
project just started. Otherwise, run `hack restart` and retry your command.

On the native backend, `hack exec <service> -- /bin/sh` opens an interactive
session when stdin and stdout are terminals. Otherwise, or with
`HACK_NO_INTERACTIVE=1`, it runs the command once with closed stdin. Name the
shell yourself; Hack never adds one. Native `exec` refuses `--env`. With a native project
document, `exec` and `run` use the overlay and profiles recorded for the
running service. Omit `--env`. A native Compose-file `run` accepts only
the overlay used at startup.

For a native project document, each new command gets the current values
and secrets selected for that service. Changing a value leaves the
running process unchanged. After `exec`, Hack warns if the values differ
from those at startup. Run `hack restart` to update the service.

A one-off `run` has closed stdin and no terminal. It refuses a service
with source or data mounts or env files. If the service now needs managed
values but started without an env launcher, or the launcher is incompatible,
run `hack down` and then `hack up` before retrying. See
[Native authored commands](../../reference/native-authored-commands.md).
