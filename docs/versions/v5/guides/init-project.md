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

## Check the result

```sh
hack up --detach
hack open
hack doctor
```

`hack doctor` reports missing prerequisites, routing problems and configuration
drift. Review each repair before `hack doctor --fix`.

## Native backend

The native backend is the default engine on Apple Silicon Macs when Hack is
installed with its bundled native runtime (Compose stays the default on Linux
and Intel macOS, and unsupported projects fall back to Compose before startup
when Docker is reachable). Running on native needs a prepared native runtime
(`hack native setup`). Read [Try native on Apple Silicon](../native/start.md)
first. `hack config validate`,
`config plan` and `config import --dry-run` preview native configuration without
starting anything; see [Native config import](../../reference/native-config-import.md).
The preview shows where each project setting (`dev_host`, `internal`, `tools` and so on)
goes in the native file. A setting that native projects do not apply yet is listed as
`native_application_pending` and blocks the conversion rather than being dropped.
On the Compose backend, native projects run the same `min_cli_version`, `tools`
and `requires` check before `up` as legacy projects, so those convert.
Installing v5 does not convert a Compose project or move its data.
