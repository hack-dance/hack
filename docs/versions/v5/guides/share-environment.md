# Share environment and secrets

This page shows how to keep a project's settings and secrets in the repository
so teammates, worktrees and other machines get the same values: list them, add
an overlay such as `qa`, set a value and use it.

[Environment and secrets](../../env.md) has the full model; read it before
choosing a backend. Commit shareable configuration; keep decryption keys and
local overrides separate.

```sh
hack env list
```

Inspect masked values and provenance rather than printing credentials. Scope
values to the intended service/overlay. A linked worktree can inherit the primary
checkout's key; a separate host needs its own approved runtime delivery mechanism.

The same commands work in a native-format project (a `.hack/hack.config.json`
with `schema_version`, or `.hack/hack.project.json`): the same layers under
`.hack/`, scopes and keys. `--service` names come from the native file's
`services` and `jobs`. The first `hack env set` there writes
`.hack/hack.env.default.yaml`, never the legacy `.hack/.env`, which the native
engine does not read. `hack env migrate` and `hack env materialize` are for
Compose-format projects only.

New to the words? An **overlay** is a named environment such as `qa`. A
**scope** says who receives a value. See
[Overlay and scope](run-commands.md#overlay-and-scope).

## Everyday commands

```mermaid
---
title: Add an overlay and use it
---
flowchart LR
  Add["env overlay add qa"] --> Set["env set --env qa"]
  Set --> Check["env list --env qa"]
  Check --> Use["up --env qa"]
  Set -.-> Apply["env apply (if running)"]
```

### List the overlays

```sh
hack env overlay list
```

This prints every overlay the project has: names and file paths only, never
values. It includes overlays that exist only in your machine-local file, and the
project's default overlay even before that overlay has a file.

### Create an overlay

```sh
hack env overlay add qa
```

This creates an empty `.hack/hack.env.qa.yaml`, which you commit. It refuses a
name that already exists. It also makes sure git ignores the machine-local file
`.hack/hack.env.qa.local.yaml`.

### Set and read values

```sh
hack env set API_BASE_URL https://api.example.com --env qa
hack env set PORT 4000 --env qa --service api
hack env set SERVICE_TOKEN --env qa --service api --secret
hack env list --env qa
hack env get PORT --env qa --service api
```

- Without `--service`, the value goes to the `global` scope.
- `--secret` stores the value encrypted. Leave the value out and, in a terminal,
  Hack asks for it with a hidden prompt. Or pipe it with `--value-stdin`. Do not type a secret as
  an argument; it would stay in your shell history.
- `hack env list` shows names, scopes and source files. It hides values by
  default. To reveal secrets, use `--show-values` in a terminal.
- `hack env explain api.PORT --env qa` shows which file and scope supplied
  `PORT`. Add `--target compose` to check the value a service would receive.
  The default target is the host. An external secret shows its reference
  without fetching its value.
- `hack env get <key>` prints one value without adding a newline. An empty
  value succeeds and writes zero bytes. A missing key exits with an error.
  Treat the output as plaintext.

A running service keeps its old values. `hack env apply --service api`
recreates `api` with the overlay the project runs with. To use values you just
set in `qa`, name it: `hack env apply --service api --env qa`. That records `qa`
as the project's overlay, so run `hack restart --env qa` to move every service.

Run `hack status` to see which running copies need an environment refresh.
Use the command it prints for that copy. If you started it with a prerelease,
keep the launcher and `HACK_RUNTIME_BACKEND` in the suggested command.
The `hack` on your path may be a different version. For a linked worktree with
`worktree.auto_branch=false`, the command targets the worktree's base instance.
From another checkout it includes `--path` and omits `--branch`. In
`hack status --json`, look for `env_freshness` on the matching `branch_copies`
entry. The Git branch name there is a label.

### Read plaintext values in one call

```sh
hack env list --json --plaintext-values --env qa
```

With `--json`, `--plaintext-values` adds `value` to each entry stored as
plaintext. Entries stored as secrets never get a `value`, and no key is needed.
Use this instead of one `hack env get` per name.

### See which key is in use

`hack env list --json` reports two fields about the project key, and never the
key itself:

| Field | Values |
| --- | --- |
| `key_state` | `ok`, `missing`, `unreadable`, or `not_checked` (legacy projects that do not use this key). |
| `key_source` | Where the key came from: a key file (this checkout, shared by worktrees, the primary checkout, or `--key-file`), an environment variable by name, or none. It is `null` when a key file was refused. |

If `key_state` is `missing`, copy the original key from a checkout that has it.
A new key cannot decrypt existing values. Hack does not create a new key while
an env file in the checkout already holds encrypted values.

Commands that hand values to a process need the key: `up`, `restart`, `run`,
`exec`, `env exec`, `host exec` and `env get`. `down` and `logs` use the key when
they find one; without it they leave encrypted values undecrypted and still stop
the project or print its logs. They still need it when an encrypted global value
could select the Docker engine or the Compose project: a Docker connection
variable such as `DOCKER_HOST` or `CONTAINER_HOST`, any `COMPOSE_*` variable, or a
value the project's Compose files may use. Hack errs on the side of asking: a
name that appears anywhere in the Compose file or its `.env`, in Compose's own
list of the model's variables (`extends` files and every profile included), or a
Compose file with `include:` all keep the key required. `down` also needs it when the project
has `down` lifecycle hooks, which run with the project's env.

### Key format and who can read the secrets

The first `--secret` value in a project creates its key, `.hack.secret.key`.
`hack doctor --json` reports the key's format in the detail of its `env key`
check. Plain `hack doctor` lists only checks that need attention, so it does
not show the format of a healthy key.

- **A project started with this version** gets a key that begins with
  `hack-env-key-v2:`. Its secrets are stored as `v2:...`, and an env file that
  holds one has `version: 2` and an `id` line. Keep both lines. Each secret
  opens only in the file, scope and variable it was written for, so copy the
  whole file, not single values.
- **Everyone who shares that project needs this version of Hack.** Hack v4
  cannot read a `version: 2` env file. Have teammates upgrade before they pull.
- **An existing project is unchanged.** It keeps its key and its `v1:...`
  secrets, and v4 can still read them.

### Use another key for one run

```sh
hack env list --key-file /path/to/project.key
# PROJECT_KEY is a variable your secret manager already set
hack env get SERVICE_TOKEN --env qa --service api --key-env PROJECT_KEY
```

`--key-file <path>` and `--key-env <NAME>` work on `env list`, `env get`,
`env set` and `env add`. Pass a path or a variable **name**, never the key. For
that run Hack uses only that key: it does not fall back to other key locations
and does not create a key file. Hack refuses to encrypt with a key that differs
from the one this checkout would otherwise find, so a project never has secrets
under two keys.

See [Environment and secrets](../../env.md) for the full reference.

For encrypted-file storage, possession of the project key grants decryption of
values encrypted with it. Keep an approved backup separate from the repository.
Git access and secret access are different grants. Removing someone's repository
access does not erase keys or values already copied to their machine. Follow the
implemented backend's rotation/revocation procedure; do not assume a universal
`hack` revocation or secret-manager synchronization command exists.

## External secret managers

Use the provider's approved authentication flow and the backend contract in the
matching reference. An illustrative integration reads a single required value
through the provider CLI and sends it directly into a supported hidden/standard-
input path; do not put it in shell arguments, chat, logs or cached files. Exact
write commands and provider support differ by version, so no generic sync command
is implied here. Verify masked metadata, then the app's actual service access.

An env layer can hold a reference to a secret in an outside store instead of
the secret. In the layer file the value is written as
`{ ref: <provider>:<reference> }`, for example
`{ ref: op://example-vault/example-item/token }`. A reference needs no project
key, and Hack reports it as a secret.

Store one and read it back:

```bash
hack env set --ref API_TOKEN=op://example-vault/example-item/token
hack env get API_TOKEN
```

- `hack env set --ref` checks the form and writes the reference as given. It
  contacts no provider.
- `hack env get KEY` resolves that one variable and prints the value. For an
  `op://` reference it runs the 1Password command line tool you installed and
  signed in to, as `op read --no-newline -- <reference>`. Hack never asks for
  or stores a 1Password credential. It uses the file named by `HACK_OP_PATH`,
  or the first `op` in the absolute entries of your `PATH`, and never one that
  lies inside the project or its repository. On failure it names the variable
  and a fixed reason; 1Password's own message is never shown.

- `hack env exec -- <command>` (and `hack env shell`, `hack host exec`,
  `hack host shell`) resolves the references of the one target it runs for
  and hands the values to that command only. All of them are resolved before
  the command starts; if one cannot be supplied, the command is not started.
  A reference another service holds does not stop it. A reference may not
  supply a variable named `DOCKER_*`, `COMPOSE_*`, `BUILDKIT_*`, `BUILDX_*` or
  `HACK_*`.

- On the Compose engine, `hack up`, `hack restart` and `hack run` resolve the
  references of every service in the project, each one once, before they
  write or start anything, and give the values to the containers. If one
  cannot be supplied, nothing is started.
  - Your own Compose files cannot substitute a reference-backed variable
    (`${API_TOKEN}` in `docker-compose.yml`). The service gets it in its
    environment only, and these commands refuse when the Compose files use
    one.
  - Lifecycle commands do not receive references yet. The command says which
    variables it set to an empty string for them.
  - If the env files or Compose files change while a provider is answering,
    the command stops; run it again.
  - If you change the reference, `hack exec` warns that the service has\n    older settings. Rotating the value at the same location gives no\n    warning. Run `hack restart` to pick up the new value in either case.
- `hack exec`, `hack ps`, `hack logs` and `hack down` start no provider, so
  stopping a project never needs a sign-in.

Not resolved yet:

- The native engine, `hack env materialize` and unattended (login) start stop
  with `E_ENV_SOURCE_UNAVAILABLE` and hand no value to any process. The
  message names the variable and its provider, not the reference.
- To run now, set the value on your machine with
  `hack env set --local KEY <value>`.
  The local value wins and the shared reference stays in the file.
- `hack env list`, `hack env explain KEY` and `hack doctor` never resolve a
  reference. Only `hack env explain KEY` prints the reference itself.
