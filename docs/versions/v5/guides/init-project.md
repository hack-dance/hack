# Project setup

Complete [Install](../install.md) and [Getting started](../getting-started.md).
This page covers an existing repository: an app that already has Compose files,
one that needs custom domains, or one you want an agent to configure.

## Initialize

```sh
cd your-project
hack init
```

`hack init` discovers app packages, asks about services and domains, and writes
`.hack/`: the Compose file Hack manages, `hack.config.json`,
the default env YAML and a `.gitignore` for machine-local state. Review the files
and commit them. To hand setup to an agent instead, run
`hack init --with claude` or `hack init --with codex`.

It does not automatically adopt an existing Compose file. Use `hack init --manual`
for a scaffold, then copy the needed service definitions into
`.hack/docker-compose.yml`. Review relative build and mount paths, env delivery
and Hack routing labels before starting; keep the old file until the app works.

For an existing project, `hack agent onboard` prints an onboarding prompt that
describes the services, env and routing a Hack setup should cover. See
[Explicit agent setup](agent-first-setup.md).

## Native-format project file

```sh
hack init --auto --native
```

`--native` is opt-in and experimental. It writes one project file,
`.hack/hack.config.json` with `"schema_version": 1`, and no Compose file:
services, routes and project settings all live in that file. It also writes the
`.hack/README.md`, env YAML and `.gitignore`, and registers the project. Without
the flag `hack init` writes the Compose format as before. The flag works with
the interactive prompts and with `--auto`, `--manual`, `--name`, `--dev-host`
and `--oauth`.

Init checks the file with the config compiler before it writes anything, and
refuses without writing when:

- a Compose file in the repository root sets `ports`, `env_file` or build
  `args`. The native format cannot express these, so init names the file,
  service and field instead of writing a partial file. Run `hack init` without
  `--native`, or remove those fields or move the file aside and rerun;
- `.hack/` or another Hack project file already exists. `--native` starts a new
  project; it does not convert or overwrite one. See
  [Native config import](../../reference/native-config-import.md) for the
  read-only conversion preview;
- `--with` is also given. The onboarding prompt covers the Compose format only;
- the compiler rejects a value, for example a dev host that is not a valid
  hostname.

Then run:

```sh
hack config validate
hack up --detach
hack open
```

A native-format project starts with `hack up --detach`. Its routes go through
the global proxy, which `hack global install` sets up; start it before `hack up`.
When discovery found nothing to run, init writes a placeholder service and says
so: set its image and command before `hack up`. When no service serves HTTP,
the file has no `routes` and no `open` preference, and the steps end with
`hack ps` in place of `hack open`.
[Native configuration with Compose](../../reference/native-compose-commands.md)
lists the commands this format supports. `hack status` and `hack projects` list
the project with the services its file declares and its state: on the Compose
backend from the containers `hack up` started for it (the same ones `hack ps`
shows), on the native backend from the native runtime. A native-format
`.hack/hack.config.json` project started with `hack up` but not made by
`hack init` is registered the first time `hack projects` or `hack status` sees
it running. Branch instances of a native-format project are not counted in
that state; run `hack ps` in the checkout for them.

## Check the result

```sh
hack up --detach
hack open
hack doctor
```

`hack doctor` reports missing prerequisites, routing problems and configuration
drift. Review each repair before `hack doctor --fix`.

## Native backend

The native backend is an opt-in preview for Apple Silicon Macs. It needs more
than `hack init`: a prepared native runtime, an explicitly adapted project and a
private native home. Read [Try native on Apple Silicon](../native/start.md)
first. `hack config validate`,
`config plan` and `config import --dry-run` preview native configuration without
starting anything; see [Native config import](../../reference/native-config-import.md).
With the native engine selected, `hack config validate` also says when a valid
native-format project will not start there yet. A native-format project with one
HTTP route on the project hostname starts on the native engine and answers at
`https://<project>.<domain>` through native HTTPS; `hack up` reports it ready once
that address answers, and `hack down` stops it answering. With `oauth.enabled`
the route also answers at the OAuth alias host the configuration derives (for
example `https://<project>.hack.gy`), and `hack up` waits for both hosts.
`hack up --branch <name>` starts a branch instance beside it on its own hosts,
`https://<name>.<project>.<domain>`. Native HTTPS must be configured, and the
project must have no host processes, host bindings, authored alias
(`routes.aliases`, `routes.oauth_alias`) or `open` preference; in a linked
worktree, name the branch instance with `--branch`. Lifecycle hooks work with a route:
`up.before` runs before anything is published, `up.after` runs once the address
answers, and the down hooks run as in any other stop. A project that sets `open`,
has routes of any other shape, or has a route on a machine where native HTTPS is
not configured, gets one line, and `native_start` in `--json`, naming the setting
and the `E_NATIVE_PROJECT_UNSUPPORTED` refusal that `hack up` gives. The check
still exits 0. `hack up` also refuses a route beside host processes or host
bindings, and says so.
When `hack up` refuses for one of these reasons it names the reason too. With
`--json`, `error.detail.unsupported` is the same list as `native_start.unsupported`
and `error.detail.reasons` has one sentence for each cause; read those, not the
message text. Both are absent when `hack up` cannot name the cause.
With the Compose backend selected, `hack config validate` says the same for a
service or job whose readiness check is `http` or `tcp`: the Compose backend runs
only `exec` checks, a command inside the container. It gets one line, and
`compose_start` in `--json`, naming the service and `readiness.kind`; `hack up`
refuses the project with the same names. `hack init` writes no readiness check.
`hack ps` shows the address of a running routed project in the row of its routed
service. `hack open` opens that address, and `hack open --json` prints it, whether
or not the project is running. With `oauth.enabled` that address is the OAuth
alias host; `hack open --prefer dev` gives the project host.
"Answers" means the service returned a status below 500 to one request made
through the route. When it does not within 30 seconds, `hack up` stops the
project and names the route, the service's port and what the last request
showed ([Troubleshooting](../troubleshooting.md)).
The preview shows where each project setting (`dev_host`, `internal`, `tools` and so on)
goes in the native file. A setting that native projects do not apply yet is listed as
`native_application_pending` and blocks the conversion rather than being dropped.
On the Compose backend, native projects run the same `min_cli_version`, `tools`
and `requires` check before `up` as legacy projects, so those convert.
Installing v5 does not convert a Compose project or move its data.
