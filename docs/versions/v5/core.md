# Core concepts

Hack keeps the parts needed to run a project together: services, environment,
secrets, local URLs, startup helpers and logs. The setup lives in `.hack/` in the
repository, so teammates and agents use the same definition.

## Project, instance and branch instance

- A **project** is a repository with a `.hack/` folder. It has a name, which Hack
  uses for its instances, logs and helpers. By default its address starts with
  that name too.
- An **instance** is one running copy of a project: its containers, its
  addresses, its logs.
- A **branch instance** is a second instance of the same project, named after a
  branch. Start one with `hack up --branch review`.

In `hack projects --json`, each registered row has a `project_id` and a
`status`. A removed checkout has `status: "missing"` in both full and
`--summary` output. Use that field to flag a missing checkout in desktop
clients. An existing repository with a missing project directory can also
report `missing`. Prune keeps that repository registered. `runtime_status`
describes the runtime separately. Preview missing roots with `hack projects prune --dry-run`, then run `hack projects prune`
to review and confirm removal. A live checkout can lack a Compose file.

Use `hack projects --json --observe` to check saved projects and sessions
without contacting the runtime. Add `--summary` for counts. An `unknown`
service state means this listing did not check whether the service is running.
`hack autostart list` shows which projects are set to start at login and
which are paused. Use `hack activity --project <name>` for recent starts,
stops and restarts, newest first.

A **service** is one part of a project, such as a web app, API or database. Each
instance runs its own copy of every service.

You can start a project without running `hack init` first. Once the services
are ready, Native `hack up` tries to register a handwritten native-format
project in the selected Hack home. Direct VM also does this for a project
defined by a Compose file. Run
`hack projects --observe --summary --json` from outside the checkout to check
the saved entry. `hack down` keeps the project ID. Registration does not enable
login startup or replace an existing project. If the name is taken or the
registry is unavailable, use `--path` to select the checkout.

In a Compose checkout, run `hack project target --json` to check which
instance and environment overlay a command would use. Add `--service web`
to check whether the project defines a service named `web`. The result
describes the configuration without checking whether a container is running.
`hack project task list` shows the project's reviewed recipes and any
refusals. Use `hack project task inspect <id>` to read one recipe. Neither
command runs it.

New projects get `https://<project>.hack.local` with per-service subdomains such as
`api.<project>.hack.local`. Existing `.hack` names, `.hack.gy` OAuth aliases and
custom domains keep working. Use `hack open` to find an instance's URL rather than
guessing a port or hostname.

With native HTTPS, a routed service can also use
`https://<service>.<project>.localhost:18443`. A branch adds its name before the
project, as in `https://web.preview.shop.localhost:18443`. Use the configured
HTTPS port if it differs. Open `https://localhost:18443/` to see the active
local routes on that listener.

When the resolver has no answer for a managed dev name, `hack open` can use the
running service's published localhost address. Explicit hostnames, `--prefer dev`
and OAuth aliases keep their selected origin. Cookies scoped to a managed
dev domain do not follow you to localhost. Use the registered callback
address for sign-in.
The fallback uses the existing native HTTPS certificate authority.

## Backends

A **backend** runs the containers. Published stable Hack (`v4.3.1`) uses the
Compose backend, and existing Compose users can keep Compose and their existing
data. The examples in these docs use Compose with shared local routing unless a
page names the native preview.

The separate `v5.0.0-next.41` candidate (`"$HOME/.hack-next/bin/hack-next"`)
bundles **Hack VMM** (`hack-vmm` with `libkrun`). On Apple Silicon, the
manager and bundle support [project selection](install.md). They prefer
native for eligible new projects and preserve existing Compose data.
Compose shares `~/.hack` with stable. Stop stable `hackd` before using
the candidate on Compose. Linux uses Compose only. Stable v4.3.1 cannot
set `runtime.engine`.

The project format and the engine are separate choices. Standard v5 builds
with [automatic selection](install.md#check-the-selected-engine) can use
native for a new native-format project on an eligible Apple Silicon Mac.
Existing Compose data keeps an unpinned project on Compose. To check the
selection, run `hack config get runtime.engine --json` in the project. See
[Try native on Apple Silicon](native/start.md) and
[the native backend overview](native/overview.md). A Compose example does not
imply native support for the same flag.

For automation, use `hack config get runtime.engine --json` to read the saved
value (`configured`) and the effective `engine` and `engine_source`. Use
`hack config set runtime.engine <compose|native> --json` to update the setting.
Add `--global` for the machine default. `hack status --json` and
`hack projects --json` also report the detected Compose provider when available.

## Start, inspect and stop

```sh
hack up --detach
hack open
hack ps
hack logs --pretty
```

`hack up` starts the declared services and the project lifecycle. `hack ps` shows
service state, including stopped one-shot containers with their exit codes. `hack
logs` reads service output. When finished:

```sh
hack down
```

If startup fails, read the error and run `hack doctor`. Review what a repair
touches before applying it with `hack doctor --fix`.

For a shell in a running service, use `hack exec web -- sh`. In the native
preview, a foreground terminal attaches directly. For a finite command,
use `hack --no-interactive exec web -- id`. If the connection breaks,
check the service before retrying. `hack exec-sessions` lists any retained
sessions and `hack exec-sessions --reconcile` checks which can be cleared.

## Keep configuration with the project

[Environment and secrets](../env.md) explains committed configuration and
per-value encryption. Keep the decryption key out of git. [Lifecycle](../lifecycle.md)
declares startup hooks and host helpers such as tunnels, so they start with the
project instead of in a spare terminal tab.

## Work on more than one branch

With a Compose file, `hack up` in a linked worktree uses the checked-out
branch by default. A detached worktree needs `--branch <name>` unless you
set `worktree.auto_branch=false` to select the base instance.

For a native-format project on the native backend, use `hack up --branch <name>`
even in a linked worktree. Without `--branch`, Hack selects the base instance
and refuses a route that resolves to the worktree branch.

The worktree inherits the primary checkout's secret key.
See [Run a branch or worktree beside main](guides/parallel-work.md)
and [Worktrees and watchers](../guides/development-runtime-safety.md).

## Use Hack from an agent or script

Agents use the same CLI. `--json` returns structured results with stable error codes
and `--no-interactive` prevents a command from waiting for input. On the Compose
backend, `hack up|down|restart --json --progress` streams ndjson progress lines
before the final envelope. No plugin, server or account is required.
[Agent handoff](agent-handoff.md) and [Agent integrations](integrations.md) cover
the optional extras.

## Interactive workspaces

A [session](../sessions.md) is a named tmux session that Hack starts in a project's
repository, with the project's env loaded. Use `hack session start <project>` for a
terminal that survives a closed window or a lost SSH connection, and that a person
or a coding agent can come back to by name. It is not a sandbox. Sessions require
tmux. Use the full name from `hack session list` with `attach`, `capture` or
`stop`. If tmux times out, check the list before repeating a command. The
original request may have succeeded. Coming from zellij in v4? See the
[upgrade guide](upgrade.md#1-prepare-while-still-on-v4).

## Resources and cleanup

Use `hack resources list --json` or the desktop **Resources** pane to inspect
observed containers, volumes and disk use. Inspect a resource to see its project
and branch, open available Compose logs, or go to **Doctor** for cleanup guidance.
A detached row has no known checkout or runtime mapping for its Compose project.
Native runs are listed from the selected native home; runs Hack cannot fully
identify are reported as partial.

To remove a resource, review first, then confirm with the token the review prints:

```sh
hack resources remove volume:<name> --dry-run --json
hack resources remove volume:<name> --confirm <token>
```

Interactive removal prompts before deleting. Hack removes only resources it can
prove are unused: a named Compose volume needs zero container references, no
registry or run mapping for its Compose project, and verified absence of every
checkout that launched it. A stopped container of an active project stays
protected, and native persistent data stays protected. Hack only
knows checkout paths it has recorded.
