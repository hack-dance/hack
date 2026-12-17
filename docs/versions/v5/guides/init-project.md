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
one native-format project file, `.hack/hack.config.json` with
`"schema_version": 1`, and no Compose file: services, routes and project
settings all live in that file. It also writes `.hack/README.md`, the default
env YAML and a `.gitignore` for machine-local state, and registers the project.
Review the files and commit them.

`--native` remains accepted as a compatibility alias for this default. It works
with the interactive prompts and with `--auto`, `--manual`, `--name`,
`--dev-host` and `--oauth`.

Init checks the file with the config compiler before it writes anything, and
refuses without writing when:

- a Compose file in the repository root sets `ports`, `env_file` or build
  `args`. The native format cannot express these, so init names the file,
  service and field instead of writing a partial file. Run
  `hack init --compose` for the legacy Compose layout, or remove those fields
  or move the file aside and rerun;
- `.hack/` or another Hack project file already exists. `hack init` starts a new
  project; it does not convert or overwrite one. See
  [Native config import](../../reference/native-config-import.md) for the
  read-only conversion preview;
- `--with` is given without `--compose`. The onboarding prompt covers the
  Compose format only;
- the compiler rejects a value, for example a dev host that is not a valid
  hostname.

Then run:

```sh
hack config validate
hack up --detach
hack open
```

A native-format project starts with `hack up` (foreground; Ctrl-C stops the
project) or `hack up --detach`. Its routes go through the global proxy, which
`hack global install` sets up; start it before `hack up`. When discovery found
nothing to run, init writes a placeholder service and says so: set its image
and command in `.hack/hack.config.json` before `hack up`. When no service
serves HTTP, the file has no `routes` and no `open` preference, and the steps
end with `hack ps` in place of `hack open`.
[Native configuration with Compose](../../reference/native-compose-commands.md)
lists the commands this format supports. `hack status` and `hack projects` list
the project with the services its file declares and its state: on the Compose
backend from the containers `hack up` started for it (the same ones `hack ps`
shows), on the native backend from the native runtime. A native-format
`.hack/hack.config.json` project started with `hack up` but not made by
`hack init` is registered the first time `hack projects` or `hack status` sees
it running. Branch instances of a native-format project are not counted in
that state; run `hack ps` in the checkout for them.

## Legacy Compose layout (`--compose`)

```sh
hack init --compose
```

`--compose` writes the legacy Compose-format layout: `.hack/docker-compose.yml`
beside a settings-only `.hack/hack.config.json` (without `schema_version`),
plus the default env YAML and `.gitignore`. Existing Compose-format projects
keep working without changes.

`hack init --compose` does not automatically adopt an existing Compose file.
Use `hack init --compose --manual` for a scaffold, then copy the needed service
definitions into `.hack/docker-compose.yml`. Review relative build and mount
paths, env delivery and Hack routing labels before starting; keep the old file
until the app works.

To check an existing pair, run `hack config import --dry-run` from its root.
It previews field mappings and leaves both files in place. Even a generated
starter can have settings the new format cannot apply. Keep the originals
when the preview flags network isolation, health checks, internal DNS or
logging. The [checkout conversion guide](https://github.com/hack-dance/hack/blob/next/docs/reference/native-config-import.md#preview-a-generated-compose-project)
describes the current development build. Older releases may refuse more
fields. To check whether existing containers and volumes can be kept, run
`HACK_RUNTIME_BACKEND=compose hack config adopt --dry-run` separately.
Adoption can keep an existing route that import cannot recreate. In the JSON
preview, `complete: true` means every field was accepted and the existing
resources passed the checks. Use adoption to decide whether to convert.
If you use `dev_host` and named volumes together, Hack needs a matching
Compose route to keep both. Keep the files and volumes if the route cannot
be retained.

If you see `unsafe_adoption_directory_mode`,
check who can write to the checkout, Git and `.hack` folders. Only you
may have write access. Private adoption folders require mode 700. The
preview leaves the project unchanged.

To hand a new Compose-format setup to an agent instead, run
`hack init --compose --with claude` or `hack init --compose --with codex`. For
an existing Compose project, `hack agent onboard` prints an onboarding prompt
that describes the services, env and routing a Hack setup should cover. See
[Explicit agent setup](agent-first-setup.md).

To undo a conversion, use the Compose backend in the same checkout and
branch. If the converted file and overrides are unchanged, run `hack down`
and then `hack config adopt --rollback`.

If you edited the converted file or changed or removed an override,
`hack down` can refuse. In Docker, stop only this project's original
containers and leave them in place. Then run `hack config adopt --rollback`.
Hack saves your edited file in the adoption archive and leaves the overrides
alone.

## Check the result

```sh
hack config validate
hack up --detach
hack open
hack doctor
```

`hack doctor` reports missing prerequisites, routing problems and configuration
drift. Review each repair before `hack doctor --fix`.

## Native backend

Standard v5 builds with [automatic selection](../install.md#check-the-selected-engine)
choose native for new native-format projects on eligible Apple Silicon Macs.
Existing Compose data keeps a project on Compose unless you choose another
engine. Check `hack config get runtime.engine --json` in the project first.
For native, read [Try native on Apple Silicon](../native/start.md) and run
`hack native setup` to prepare the runtime and private home.

`hack config validate`,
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
