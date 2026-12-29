# Env & secrets

Hack uses repo-level env overlay files as the canonical project env model.

The short version:

- commit `.hack/hack.env.default.yaml`
- optionally commit `.hack/hack.env.<overlay>.yaml`
- use `.hack/hack.env.local.yaml` and `.hack/hack.env.<overlay>.local.yaml` for worktree-local overrides
- keep `.hack.secret.key` out of git, or provide `HACK_ENV_SECRET_KEY`
- let `hack up`, `hack run`, `hack restart`, `hack host exec`, `hack host shell`, and env-aware session flows inject values directly at runtime
- use `hack env materialize` only when you explicitly need a compatibility `.hack/.env`

## Current model

Canonical env state lives at the repo root:

- `.hack/hack.env.default.yaml`
- `.hack/hack.env.<overlay>.yaml`
- `.hack/hack.env.local.yaml`
- `.hack/hack.env.<overlay>.local.yaml`

Committed config and ignored local or generated files share the `.hack/`
directory; the encryption key stays outside the committed definition.

```mermaid
---
title: Project configuration files
---
treeView-beta
  .hack/
    .gitignore
    hack.config.json
    docker-compose.yml
    hack.env.default.yaml
    hack.env.qa.yaml
    hack.env.local.yaml
    .internal/
    .branch/
```

The default and named overlay files can be committed; local overlays and the
generated directories are ignored, as described in the ignore rules below.

Legacy compatibility note:

- if an older repo already tracks `.hack/hack.env.local.yaml` as the shared `--env local` overlay, Hack keeps reading that file as the shared overlay
- in that compatibility case, worktree-local default overrides are written to `.hack/hack.env.default.local.yaml` so `--local` mutations do not overwrite tracked shared config

Compatibility and local-only state still lives under `.hack/`:

- `.hack/.env`
- `.hack/.env.state.json`
- `.hack/.internal/...`

Encryption key material is local-only by default:

- `.hack.secret.key`
- or `HACK_ENV_SECRET_KEY`

`hack init` scaffolds `.hack/hack.env.default.yaml` by default.

## Ignore rules (committed `.hack/.gitignore`)

Hack owns a committed `.hack/.gitignore` that keeps machine-local generated
files out of git. Because the file is committed, fresh clones and linked git
worktrees inherit the rules with zero setup. It covers (patterns relative to
`.hack/`):

- `.internal/`
- `.branch/`
- `.env`
- `.env.*` (legacy plaintext overlays such as `.env.qa`; `.env.example`,
  `.env.sample`, `.env.template` and `.env.dist` remain visible as shared templates)
- `.env.state.json`
- `hack.env.local.yaml`
- `hack.env.*.local.yaml`
- `.hack.env*.tmp` (staging files an interrupted env write can leave behind)
- `tickets/` (retained only to contain retired machine-local ticket caches during upgrades)

How it is maintained:

Tracked legacy overlays are shared project inputs. `hack doctor --fix` leaves
their index entries and tracked templates/backups alone. Preview with
`hack env migrate --json` and apply with `hack env migrate --apply` to preserve
overlay values before considering removal; committing an automatic index removal would delete teammates' copies.

- created by `hack init` for a new project, and refreshed when you write
  machine-local env overrides (`hack env set --local`, `hack env hydrate`)

- in an existing project without it (for example one an earlier Hack version
  initialized), `hack doctor` reports the "hack gitignore" check as a warning,
  and `hack doctor --fix` creates the file, or restores its managed block,
  as its own step. Commit the result so fresh clones and worktrees get the
  rules. `hack init` does not repair an existing project unless you confirm
  overwriting its scaffold files. Hack never writes
  through a symlinked `.hack/.gitignore` or `.hack/` (including a `.hack/`
  that links outside the repository); doctor reports that case and leaves it
  alone. Doctor asks git about the project root (the directory that holds
  `.hack/`), not about `.hack/` itself. So when the project root is not a git
  checkout, the check reports "Skipped (not a git checkout)" even if `.hack/`
  links into another repository; Hack still refuses to write through that
  link.
- a read-only `.hack/.gitignore` is never replaced, the same policy as for
  `info/exclude`. A file with no write permission bit (for example mode 0444)
  is read-only for every user, root included; otherwise Hack asks the
  operating system whether you may write it. Hack checks the mode bits first,
  so an access control list (ACL) that grants you write access to a 0444 file
  does not make it writable for Hack; add a write bit instead. When it lacks
  the managed block, `hack doctor` warns and names the fix (make it writable,
  then run
  `hack doctor --fix`), and `--fix` leaves it unchanged. `hack env set --local`,
  `add --local`, `unset --local` and `hack env hydrate` print the same warning
  on stderr (so `--json` output on stdout stays valid JSON) and leave the
  file unchanged; they write the local layer only when another rule (for
  example a root `.gitignore` entry) still ignores it, and otherwise refuse
  (see "Machine-local writes" below). Interactive `hack init` that overwrites an existing scaffold
  prints the same warning and leaves the file unchanged. A read-only file that
  already has the block is fine.
- runtime commands (`hack up`, `down`, `restart`, `run`, `exec`) never write
  into your working tree to set up ignores, so they leave `git status`
  unchanged. Before they write `.hack/.internal/` or `.hack/.branch/` files,
  they add the same patterns, anchored at the repository root, to a marked
  block in the repository's `info/exclude` (resolved with
  `git rev-parse --git-common-dir`, so one block covers every linked
  worktree). Env commands that write `.hack/.env` (`hack env set` without an
  env config, `hack env materialize`) do the same. That file is local to your
  clone and never committed. If an empty Git template left out `info/`,
  Hack creates it in the common Git directory when saving the exclusions.
  The update is best effort. Hack leaves an unwritable directory or file
  alone and skips repairs through symlinks.
  "Not writable" follows the `.hack/.gitignore` rule above: an `info/exclude`
  with no write permission bit is left alone even for root or when an ACL
  grants write.
- A legacy `hack env set` refuses to write a dotenv file that Git does
  not ignore. `hack env materialize` can still create `.hack/.env` and
  `.hack/.env.state.json` with mode `0600` when the local exclusion update
  fails. Without another ignore rule, Git offers both files for commit.
  In a checkout with read-only Git metadata,
  run `git check-ignore .hack/.env .hack/.env.state.json` from the project
  root before exporting values. If either path is missing from the output,
  repair the project's ignore rules first.
- never commit `.hack/.internal/`: it holds machine-local generated state that
  runtime commands rewrite. If it is tracked, `hack doctor --fix` untracks it.
- the entries live inside a marked, hack-managed block; anything you add
  outside the markers is preserved on every rewrite
- the root `.gitignore` still gets a `.hack.secret.key` entry when the secret
  key is first generated (the key lives at the repo root, not under `.hack/`).
  Hack writes that entry before the key, so if the entry cannot be written, no
  key is created. Before a `--secret` set or hydrate uses an existing
  checkout-local key that git does not ignore, Hack adds the entry; if it
  cannot, or a later rule re-includes the key, the command is refused and
  nothing is encrypted with that key. The refusal names the cause: either the
  entry could not be written, or the file already lists the key and a later
  rule (such as `!.hack.secret.key`) re-includes it, which you need to remove
- outside git there is nothing to commit, so an existing key does not need the
  entry and Hack does not recreate a deleted root `.gitignore` for it. Hack
  does not run when you later turn the directory into a repository with
  `git init`, so it cannot add the entry at that moment. If the entry is
  missing then, `hack doctor` reports `env-key-unignored` (see
  [Key strength and exposure](#secret-key-handling)), and the first `--secret` set or
  hydrate in the new repository adds the entry before it uses the key, or is
  refused
- older repos that added `.hack/.internal/` to the root `.gitignore` keep
  working; the entries are equivalent and nothing is removed

Existing projects gain the `.env.*` entry on the next operation that maintains
these rules, including the local `info/exclude` maintenance on runtime commands
and legacy env writes. `.env.state.json` remains ignored and is still reported
when tracked. `hack doctor` also reports tracked or unignored legacy overlays;
ignore rules do not remove files that Git already tracks. The legacy daemon
`POST /v1/env/set` and `POST /v1/env/unset` routes refuse projects with YAML env layers with
`yaml_env_mutation_unsupported`; use `hack env set` or `hack env add` for them.

Leak detection and repair:

- `hack doctor` runs a "generated files" check: it lists any of the paths
  above (including retired `.hack/tickets/` caches, plus `.hack.secret.key`) that are tracked in git, except a tracked
  `.hack/hack.env.local.yaml`, which is never flagged because older repos may
  intentionally track it as the shared `--env local` overlay (see the legacy
  compatibility note above)
- a tracked `.hack.secret.key` is reported as an error — it is a committed
  secret; rotate it after untracking
- `hack doctor --fix` untracks the offenders with `git rm --cached` (files
  stay on disk) and re-ensures `.hack/.gitignore`; commit the removal
- `--fix` and `--migrate-env-config` cannot be combined with `--json`; run the repair and JSON audit separately so a mutating request is never silently ignored.

## File format

Each env file is YAML with:

- `version: 1`
- `environment`
- `secretsprovider: project_key`
- `values`

`values` is split by scope:

- `global`: values applied everywhere
- `<service>`: values applied only for that compose service
- `host`: optional overrides applied to host execution (`hack host exec`, `hack host shell`, and lifecycle hooks/processes)

Example:

```yaml
version: 1
environment: default
secretsprovider: project_key
values:
  global:
    GLOBAL_FLAG: "true"
    API_BASE_URL: "https://api.example.com"
  api:
    PORT: "4000"
    SERVICE_TOKEN:
      secure: v1:...
```

Plaintext values are written as scalars. Secret values are written as `{ secure: ... }`.

### External secret references

A value can also be a reference to a secret that lives in an outside secret
store. The layer holds the pointer; the secret itself is never written to the
file:

```yaml
values:
  api:
    SERVICE_TOKEN:
      ref: op://example-vault/example-item/token
```

- The form is `{ ref: <provider>:<reference> }` and nothing else in the object.
  The provider is a lowercase name such as `op`. The reference is one printable
  line of at most 1,024 bytes. A value is a scalar, a `secure` value or a `ref`,
  never two of them. References work in `version: 1` and `version: 2` layers and
  need no project key.
- Hack treats a reference as a secret everywhere it reports on values.
- Store one with `hack env set --ref KEY=<reference>` (or
  `hack env set --ref KEY <reference>`), with `--service` and `--local` as for
  any value. It checks the form of the reference and writes it as given. It
  contacts no provider and needs no project key. `hack env unset KEY` removes
  it, and setting a value for the same name replaces it.
- `hack env get KEY` resolves a reference and prints the value, byte for byte.
  It resolves that one variable only, so another variable's reference that
  cannot be supplied does not stop it. See
  [1Password references](#1password-references) for how.
- `hack env exec`, `hack env shell`, `hack host exec` and `hack host shell`
  resolve the references of the one target they run for (`global`, or the
  service named with `--service`, for the host or for Compose) and hand the
  values to the command they start, in its environment and nowhere else.
  - Only that target's winning entries count. A reference another service
    holds is not resolved and does not stop the command.
  - In a project that holds a reference, these commands also open only their
    own target's encrypted values. An encrypted value of another service that
    cannot be opened (a wrong or missing key for it) no longer stops them. In
    a project with no reference they still check every value first, as before.
  - Every reference is resolved before the command starts. If one cannot be
    supplied, the command is not started at all.
  - The same reference under two names is read once. References are read one
    at a time, so approval prompts do not pile up.
  - A reference may not supply a variable whose name starts with `DOCKER_`,
    `COMPOSE_`, `BUILDKIT_`, `BUILDX_` or `HACK_`. Those are settings for the
    tools, not values for your program, and the command refuses before it
    contacts a provider. `hack env get` of such a variable still works.
- On the Compose engine, `hack up`, `hack restart` and `hack run` resolve the
  references of the project's services and deliver them to the containers.
  - They resolve every reference that any service in the Compose file
    receives, not only the services you name, because the generated env file
    covers the whole project. Each different reference is read once per
    command, one at a time.
  - This is the first thing these commands do with the env: before they write
    generated Compose files, update the git exclude file, run a lifecycle
    command or start anything. If a reference cannot be supplied, nothing is
    started and the project is left as it was. Steps that come before that
    point still happen: prerequisite checks, and for a `--branch` instance
    the record of when the branch was last used.
  - A resolved value reaches a container through a generated `HACK_ENV_*`
    variable in the environment of the `docker compose` process, the same way
    as every other managed value (see [Runtime behavior](#runtime-behavior)).
    It is never written to a file.
  - **Your own Compose files cannot use a reference-backed variable.** Hack
    never exports a resolved reference under its own name (the name is set
    to an empty string for Compose on every command), so `${API_TOKEN}`
    in `docker-compose.yml`, in a file it extends or in the `.env` beside it
    would silently become an empty string. `up`, `restart` and `run` refuse
    instead, before they contact a provider, when the Compose files use such
    a variable or when Hack cannot tell (the file `include`s other projects,
    `COMPOSE_FILE` or `COMPOSE_ENV_FILES` is set, or Compose cannot list the
    model's variables). The service still gets the variable in its
    environment; only substitution into the Compose file is unavailable. A
    Compose file that names a `HACK_ENV_*` variable is refused too.
  - **Lifecycle commands and other host processes do not receive references
    yet.** A reference in the `global` scope is set to an empty string in the
    environment of `lifecycle` hooks and processes (also for `hack down`
    hooks), and the command prints one line that names the variables. It is
    empty rather than absent so that a variable of the same name in your
    shell does not stand in for it. A reference may not supply a variable
    that a shared host helper reads (`upstreamEnv` or `env` of
    `lifecycle.sharedHelpers`); `up`, `restart` and `run` refuse that before
    they contact a provider.
  - The env files, the Compose file, the `.env` beside it and the project
    config are read before the first provider call and again after the last.
    If any of them changed while a provider was answering (an approval can
    take a while), the values are discarded and the command stops with
    "changed while this command was running". Run it again.
  - A reference in a scope that is not a service of the project's Compose
    file is resolved and checked like any other, because a Compose file can
    take services from other files.
  - A changed secret in the provider is not noticed. Containers get the new
    value on the next `hack restart`, or the next `hack up` that recreates
    them. The stale-env warning of `hack exec` compares the reference text,
    never the value, so it reports a changed reference and not a changed
    secret.
  - A reference may not supply a variable whose name starts with `DOCKER_`,
    `COMPOSE_`, `BUILDKIT_`, `BUILDX_` or `HACK_`, or a variable Hack passes
    on to Docker (proxy and TLS settings such as `HTTPS_PROXY`). Every
    Compose command of the project refuses while such a reference is in use
    by a service or in the `global` scope.
- `hack exec`, `hack ps`, `hack logs`, `hack down`, `hack pull` and the
  `hack data` commands start no provider. They leave references out, which
  changes nothing for them: a running container already has its value, and
  Hack never gives a reference to Compose to address the project with. So
  stopping a project never depends on a provider or a sign-in.
- **Not resolved yet:** the native engine, `hack env materialize`, unattended
  (login) start, and a project that uses remote prerequisites. These stop
  with `E_ENV_SOURCE_UNAVAILABLE` while a reference is the winning entry for
  a variable they would load, and hand no value to any process. The message
  names each variable and its provider, never the reference. To run now, give
  the variable a value on this machine with `hack env set --local KEY`; the
  machine-local value wins and the shared reference stays in the file.
- Commands that only read the env files never resolve a reference and start no
  provider program: `hack env list` (it shows `<external:provider>` with
  `--show-values`, and an `external` field with `--json`), `hack env explain`,
  the env checks in `hack doctor`, and project metadata. A reference can name a
  vault or an item, so only `hack env explain KEY` prints the reference itself.

#### 1Password references

A reference that starts with `op://` is read with the 1Password command line
tool, `op`, which you install and sign in to yourself. Hack never asks for,
reads or stores a 1Password credential. If 1Password asks you to approve the
read, that prompt is 1Password's own.

- Form: `op://<vault>/<item>/<field>` or
  `op://<vault>/<item>/<section>/<field>`, each part 1 to 255 bytes, optionally
  ending in `?attribute=` followed by one of `otp`, `type`, `value`, `title`,
  `id`, `purpose`, `section`. Anything else is refused before a program runs.
- What runs: `op read --no-newline -- <reference>`, with nothing on its
  standard input, in a directory that is not your project, with your own
  environment minus Hack's keys. Its output is the value, unchanged. Hack
  allows it 10 seconds and 64 KiB.
- Which `op`: the file named by `HACK_OP_PATH` when that is set (it must be an
  absolute path), otherwise the first `op` in the absolute entries of your
  `PATH`. Relative and empty `PATH` entries are skipped. An `op` that lies
  inside the project, or inside any checkout of its repository, is never run,
  directly or through a link: a repository must not be able to supply the
  program that reads your vault. "Any checkout" means every checkout found
  going up from the project folder (so a submodule or a nested repository does
  not hide the repository around it), and for each of those its main checkout
  and its linked worktrees. Hack reads that from the repositories' own files
  and does not run `git` for it. If a repository is there but its layout
  cannot be followed all the way, Hack runs no provider program and says so.
  One case that always ends that way: a linked worktree of a repository made
  with `git init --separate-git-dir`, because git records nowhere which folder
  the main checkout is.
  - If your home directory, or another folder above the project, is itself a
    git checkout, an `op` anywhere under it is refused too. Install `op`
    outside it, for example in a system directory.
  - A separate clone of the same repository somewhere else on disk is not
    covered.
  - This rule is about which program Hack will use as the secret provider.
    Hack still runs other tools, such as `git`, from your `PATH` as it always
    has. Do not put a repository's own directories on your `PATH`.
- When it fails, Hack says which variable and gives one of a few fixed
  reasons: the program was not found, it did not answer in time, or it did not
  return the value. 1Password's own message is never shown, logged or stored,
  because it can contain what you asked for. "Did not return the value" covers
  signed out, not allowed and no such item; run the same `op read` yourself to
  see which.
- Interrupting the command (Ctrl-C) ends `op` first.
- A value that changed in 1Password is read again on the next
  `hack env get`. Nothing is cached between commands and nothing is written
  to disk.

A layer that holds secrets written under a v2 project key has `version: 2` and an
`id`:

```yaml
version: 2
environment: default
secretsprovider: project_key
id: 3q2-7wAAAAAAAAAAAAAAAA
values:
  api:
    SERVICE_TOKEN:
      secure: v2:...
```

- Hack adds `version: 2` and a random `id` in the same write that stores the
  layer's first v2 secret. Keep both lines; each v2 secret in the file is bound to
  that `id`. A layer that has never held a v2 secret stays `version: 1`; one that
  has keeps `version: 2` and its `id` after its last secret is removed.
- A v2 secret opens only where it was written: the same layer file (by file name),
  scope and variable name. Copy it to another variable, scope or layer, in this
  project or another, and it does not open. Copying a whole layer file into a
  project that uses the same key and the same file name is not prevented. Renaming a layer file has the same effect; rename it back,
  or set the secrets again.
- Hack v4 does not read `version: 2` layers. Everyone who shares the project
  needs this version. See [Keys and formats](#keys-and-formats).

## Merge rules

Hack resolves env in this order:

1. load `.hack/hack.env.default.yaml`
2. if `--env=<name>` is selected, load `.hack/hack.env.<name>.yaml`
3. in a linked git worktree, load the primary checkout's `.hack/hack.env.local.yaml`
4. if `--env=<name>` is selected, load the primary checkout's `.hack/hack.env.<name>.local.yaml`
5. load this checkout's `.hack/hack.env.local.yaml`
6. if `--env=<name>` is selected, load this checkout's `.hack/hack.env.<name>.local.yaml`

Within **each file layer**, apply `values.global`, then the requested service
scope, then `host` for host execution when that name is not a Compose service.
Later files win across scopes: a local global value can replace a service value
from an earlier committed file. A service value wins over a global value only
within the same layer. A `null` entry removes an earlier binding; a later value
can introduce it again.

For each ordered file, Hack applies only the scopes for the execution target,
then continues to the next file before returning the effective values.

```mermaid
---
title: Resolve one environment target
---
flowchart TD
  Layer["Next file layer"] --> Global["Apply global values"]
  Global --> Scoped{"Service scope selected?"}
  Scoped -->|"yes"| Service["Apply service values"]
  Scoped -->|"no"| HostTarget{"Host scope applies?"}
  Service --> HostTarget
  HostTarget -->|"yes"| Host["Apply host values"]
  HostTarget -->|"no"| More{"More file layers?"}
  Host --> More
  More -->|"yes"| Layer
  More -->|"no"| Result["Effective values"]
```

The `host` step is skipped if a Compose service is named `host`; that name then
selects the service rather than a host-only scope. A branch instance does not add
an env layer: overlay selection is independent, while a linked worktree can
inherit the primary checkout's local files before its own local overrides.

Worktree-local overrides win over shared repo overlays.
Primary local overlays are read live, without copying or creating files. Checkout-local
overrides always win over primary local overlays; `hack env set --local` writes only to
the current checkout. Inheritance is disabled by `CI=1` or `CI=true`,
`HACK_EXECUTION_MODE=slim` or `codex`, `HACK_WORKTREE_INHERIT_LOCAL=0` (also
`false`, `off`, or `no`), or `"worktree": { "inherit_local": false }` in
`.hack/hack.config.json`. Symlinked primary project directories are ignored;
symlinked, non-regular, or unreadable primary local files are rejected, and an
unreadable `.hack/hack.config.json` in a linked worktree is an error rather than a
silent opt-in. Checkout paths containing newlines never inherit. A worktree
whose only env input is an inherited overlay still uses the YAML commands. If every
input of a materialized `.hack/.env` later disappears (including by opting out),
`hack doctor` reports the output as obsolete.

Host execution applies `host` values last. This includes `hack host exec`, `hack host shell`,
and lifecycle hooks/processes, which all run on the host rather than in Compose.

Projects can set a default overlay in `.hack/hack.config.json`:

```json
{
  "env": {
    "defaultOverlay": "qa"
  }
}
```

Use `--env=base` to bypass that default and read only `.hack/hack.env.default.yaml`
(plus local overrides). `default` and `none` are aliases for `base`, in any case, on every
command that accepts `--env`; an overlay file named after one of those spellings is never
selected by name. Any other value must already be a canonical overlay name: lowercase
letters and digits joined by single hyphens (`^[a-z0-9]+(-[a-z0-9]+)*$`, for example
`qa` or `qa-2`), at most 128 characters long; surrounding whitespace is ignored. Hack
never rewrites a requested name, so `QA`, `q_a`, `X=1` or a name longer than 128
characters is refused with a fixed `Invalid --env value.` message (`E_USAGE` under
`--json`) that does not repeat the argument, before any project file is read or any
child process starts. The limit keeps every file name Hack derives from the overlay
name, such as the layer's lock, within the usual 255-byte file name limit.
See the [command and delivery matrix](#command-and-delivery-matrix) for what each command
does with the selection.

## Metadata-only planning API

Repository integrations can call `resolveProjectEnvMetadata` from
`src/lib/project-env-config.ts` to inspect modern env bindings without obtaining a
key or decrypting values. Pass `projectRoot`, `projectDir`, and `serviceNames`;
optional `envName` selects an overlay, omission uses the project default, and
`null` bypasses that default.

The result contains selection and file paths, declared and unknown scope names,
and per-target key metadata (`scope` and `secret`) for Compose and host execution.
It contains no plaintext values, ciphertext, merged config, or raw layers. It
reads the same ordered files and uses the same scope projection as
`resolveProjectEnvConfig`: later layers override earlier ones, null removes an
earlier binding, and a later value can reintroduce it. Linked worktrees inherit
primary local layers before their own local overrides, subject to the existing
inheritance settings. If a service is named `host`, that scope remains a service
scope rather than an override applied to every host target.

A `null` result means no modern env configuration exists; it does not inspect or
resolve legacy `.env` or secret-store values. Callers retain responsibility for
their existing legacy fallback. Selected managed-env layer reads distinguish a
missing path from a failed read or a dangling symlink. Only regular files
(including readable symlinks to regular files inside the real project root) are read;
invalid or unreadable layers throw a value-free error without YAML excerpts or a nested cause. Project configuration
selection keeps its existing semantics. Metadata inspection never writes key
files or materializes `.env`.

Paths, variable names and scope names can still disclose private project details;
keep this metadata private. It is not portable plan serialization or an atomic
snapshot/admission check. It does not establish that encrypted values can be
decrypted or that runtime injection will succeed.

## Runtime behavior

Direct runtime injection is the default path.

Hack reads the canonical YAML files and injects the resolved env directly into:

- `hack up`
- `hack run`
- `hack restart`
- lifecycle host processes
- `hack host exec`
- `hack host shell`
- `hack session start --env ... --service ...`
- `hack session exec --env ... --service ...`

That means `.hack/.env` is not the runtime source of truth.

On the Compose backend, Hack still generates `.hack/.internal/compose.env.override.yml`
so each service gets its own environment. The file holds no values: each entry is a
`${HACK_ENV_<digest>_<KEY>}` reference, and Hack passes the resolved values to
`docker compose` through its process environment. Nothing Hack writes there contains a
decrypted value, whether `up` succeeds, fails or is interrupted. The file starts with a
``# Generated by hack — do not read; use `hack env explain`.`` header, is written
atomically with mode `0600` (tightening any looser existing mode on every rewrite), and
Hack refuses to write through a symlink at that path. Other generated Compose overrides
under `.hack/.internal/` and `.hack/.branch/` and `.hack/.env.state.json` are likewise
written atomically with mode `0600`. A value reaches the container literally, `$` included.

A targeted `hack up <service>`, `hack restart <service>` or `hack run` prepares
references for every service with managed variables. This lets Compose start a
dependency with its own values. A service removed from the Compose file loses
its entry the next time Hack writes the override. After the last managed entry
is removed, Hack keeps an empty override at the same path for existing containers
that refer to it. A new command omits that empty file.

`hack exec` reuses the override from the running copy and leaves it unchanged.
If it still names a service that the project has removed, `hack exec` omits
the file.

Only the `docker compose` invocations that read the override (`up`, `run`, `exec`,
`ps` and the dependency cache initialization) receive the `HACK_ENV_*` values. The other
`docker` commands Hack runs around Compose, such as `docker inspect`, `docker logs` and
`docker events` for dependency cache progress and reuse, get the same environment
without them.

Because the file holds only references, a `docker compose -f
.hack/.internal/compose.env.override.yml ...` command run outside Hack (a script, an IDE
integration or a test harness) gets a blank value for every managed variable, with only a
per-variable warning from Compose. Use `hack run` or `hack exec`, or supply the same
`HACK_ENV_*` variables to that command.

A value that a service gets from the global scope uses one `HACK_ENV_*` reference shared
by every such service. A key that a service scope sets keeps a reference of its own for
that service. The Compose client environment therefore grows with the distinct values,
not with services times keys: twenty services that share one 64 KiB global value add
about 64 KiB, not 1.25 MiB. The choice follows which scope sets each key, so the
override file still holds no value. One safety check does compare values: if a key that
the resolved scopes call global has a value for a service that differs from the global
value, that service keeps a reference of its own for the key, so the container still gets
its own value. In that case the file shows that the service's value differs from the
global value, but never the value itself or its length. With a normal env config the
scopes and values come from the same resolution and always agree, so this check never
changes the file. Compose also receives each global
value under its own name for `${KEY}` interpolation in your Compose file, so a global
value reaches the `docker compose` process twice.

The operating system limits the arguments and environment of a new process (`ARG_MAX`):
1 MiB in total on macOS, and on Linux a quarter of the stack size limit (2 MiB with the
default 8 MiB stack, at most 6 MiB), plus 128 KiB (`MAX_ARG_STRLEN`) for a single
`NAME=value` string. Hack measures the environment the `docker compose` process would
get (your shell environment plus the managed values) before it writes the override or
starts Compose. It keeps 64 KiB for the Compose arguments. When the environment does not
fit, `up`, `restart`, `run` and `exec` fail with `E_ENV_TOO_LARGE`. The message and the
`--json` detail name the limit (`ARG_MAX` or `MAX_ARG_STRLEN`) and give byte counts only,
never a name or a value. To fix it, make large values smaller or remove them (for
example, mount a large credential as a file and pass its path), set a value once in the
global scope instead of in each service scope, or unset large variables in the shell
that runs `hack`.

When you upgrade from v4, read the two subsections at the end of this section:
managed values that contain `$` reach containers differently, and an override
written by v4 can still hold values. The [upgrade guide](versions/v5/upgrade.md)
covers the rest of the move.

`hack env materialize` is manual by design. Use it only when you need a compatibility file for an external tool that expects `.env` on disk.

Hack writes `.hack/.env` and `.hack/.env.<overlay>` (from `materialize`, legacy
`hack env set`, and the daemon env route) with mode `0600` by atomic replace: a
private temporary file in `.hack/` is written, fsynced and renamed over the
target, so readers never see a partial file. `hack env materialize` also prepends
a ``# Generated by hack — do not read; use `hack env explain`.`` header to the
generated file, whereas legacy `hack env set`/`unset` and daemon env routes keep
the user's `.hack/.env` bytes without prepending a generated header. An existing
file with group or other access is tightened to `0600` even when its contents
are unchanged. These write and
update paths refuse, with a fixed message that names no file or value, an env file that
is a symlink (including a dangling one) or not a regular file, or one whose `.hack`
directory is a symlink. Replace the link with a regular file or directory to continue.
Reads of these files, including legacy resolution and `hack env list`, refuse the same
links before reading, so a link to a dotenv file outside the project is never parsed or
printed.

For host execution, `hack host exec`, `hack host shell`, and lifecycle hooks/processes use a host-local view.
That means Hack prefers host-usable values when it can:

- explicit `host` scope values override the normal `global` + `<service>` merge
- common container-only hostnames such as `host.docker.internal` and compose service hosts are rewritten to `127.0.0.1`

Use `--target compose` if you explicitly want the container-oriented compose view instead.

### Upgrading: managed values that contain `$`

v4 wrote each value into the override literally, so Compose interpolated
a `$` inside a managed value: `$VAR` and `${VAR}` became the host or Compose value of
`VAR` (blank when unset), and `$$` became `$`. Now Compose substitutes each reference
once and does not interpolate the value, so the container receives the value exactly as
stored, `$` included. If a managed value contains `$`:

- the container sees a different value after the upgrade, and the next `hack up`
  recreates that service's containers because their configuration changed;
- a value that relied on interpolation (for example `${HOME}/data`) now reaches the
  container unexpanded; store the expanded value instead;
- a value that escaped `$` as `$$` now reaches the container as `$$`; store a single `$`.

Values without `$` reach containers unchanged, and their containers are not recreated.

### Overrides from earlier versions

An override written by v4 can still hold literal values. The next
`hack up`, `hack restart`, `hack run` or `hack exec` replaces it or, when it renders no
override, removes it. `hack down` removes it before its lifecycle hooks
or `docker compose down` run, so a failed hook or a failed Compose down
does not keep it. `hack doctor` reports such a file in its "compose env at rest" check
(counts only, never values), and `hack doctor --fix` removes it.

### Secrets at rest: the "secrets hygiene" check

`hack doctor` checks the files that hold env values or keys, for the project and for the
global Hack home, in its "secrets hygiene" section. It names files, never values:

- machine-local layers (`hack.env.local.yaml`, `hack.env.<overlay>.local.yaml`),
  `.hack/.env` files, generated env state (`.hack/.env.state.json`), generated Compose
  overrides under `.hack/.internal/` and `.hack/.branch/`, the project key
  (checkout-local and shared), and the encrypted store and its key, when other users can
  read them, when they are links, or when they belong to another user;
- those files when git tracks them (an error, except for the encrypted store: it holds
  only ciphertext, so a tracked store is a warning while its key stays out of git), or
  when git does not ignore them. Inside the project `--fix` adds the ignore entry; a
  store or key in another git work tree (a home directory kept in git, say) is
  checked there and reported for you to ignore by hand, and one in a checkout git
  cannot name is an error;
- staging copies an interrupted write left behind, and env values staged for a terminal
  session that never ran (older than 10 minutes);
- an encrypted store whose key file is missing: "store present, key missing, cannot be
  read".

`hack doctor --fix` removes group and other permission bits from eligible files it reports, adds missing ignore
entries, and removes Hack's own leftovers, and prints each change. It never deletes a
store, a key or a file you wrote, and never untracks a file.

Hack writes a file that holds a secret by staging the complete contents first. Those
staging copies live in a private directory next to the file, `.hack-staging/`, which
holds a `.gitignore` of `*`, so git never lists anything in it. `hack doctor --fix`
removes copies older than 10 minutes, and stale terminal-session payloads, but never a
file env resolution reads (a configured store or key, the project or shared key,
`hack.config.json` or a YAML layer, by its own path or where it resolves), and never
anything in a retired store (`<store>.retired-<stamp>/`). Before each
removal it reads the configuration again, so an edit made since the check counts, and
it removes nothing it cannot confirm; writes themselves remove nothing there. A machine-local layer that a write changes, or
leaves unchanged, is set to 0600 if other users could read it. Commands that read env
layers warn on stderr about a machine-local or plaintext `.hack/.env*` file other users
can read at most once per project per 24 hours (tracked in a `0600` per-project stamp
under `<HACK_HOME>/state/env-layer-mode-warnings/`; a newly loose file or loosened mode
warns immediately without repeating already-reported files). To tighten only those
project env and generated override files to `0600` without running full `hack doctor
--fix` repairs, run `hack env fix-perms` (supports `--json`; leaves file contents,
`.gitignore`, symlinks, and adoption-pinned overrides unchanged, and clears the warning
throttle).

A legacy adoption (`hack config adopt`) pins the override's exact bytes and file
identity for as long as the adoption exists, and adopted commands never rewrite it. So:

- `hack config adopt`, `hack config adopt --stop` and `hack config adopt --dry-run`
  refuse a literal override before they prepare anything. Run `hack up` once so Hack
  rewrites it with references, then adopt.
- A preparation that an earlier version made over a literal override is never
  published. If it has no interrupted stop or pending switch, doctor names
  `hack up` followed by `hack config adopt --stop`: there is no active adoption to roll
  back, and `hack up` starts the originals. For an interrupted stop, `hack config adopt --recover --stop` (which retries
  the stop, then publishes) and `hack config adopt --recover` (which completes a pending switch) refuse
  before any original file moves. The switch stays journaled as pending, and the error
  names `hack config adopt --recover --rollback` as the step that releases it. After that
  rollback, run `hack up` and adopt again.
- An active adoption made by an earlier version over a literal override keeps that file. Hack
  never removes it while a prepared, active or pending adoption exists, because removal
  would make the adoption refuse to load. `hack doctor` reports it with this next step.
  To drop the values, stop the adopted containers (`hack down`), run
  `hack config adopt --rollback`, run `hack up` so Hack rewrites the file with references,
  then adopt again with `hack config adopt --stop`.

A removal first moves the file aside, then checks what it moved. If a concurrent Hack
command had just replaced it with a value-free file, that file is put back rather than
deleted. Between the move and the put-back the path is briefly absent, so a Compose
command started by that concurrent Hack command at that moment can fail to find it; run
the command again. If Hack is killed between the move and the delete, the moved file
(`.hack/.internal/.compose.env.override.yml.<id>.remove`) can hold values. `hack doctor`
reports such files by count, and the next removal, `hack doctor --fix`, or `hack up`,
`hack restart`, `hack run` or `hack exec` deletes each one once it is more than a minute
old. A newer one may belong to a removal that is still running, so it is left alone.

Every step that touches the override first checks, without following a symlink, that
`.hack` and `.hack/.internal` are real directories and that the override is a regular
file; a step that moves or deletes something checks the directories again first. If
`.hack`, `.hack/.internal` or the override is a symlink or not a regular file or
directory, a Compose command that renders the override refuses with a fixed message,
and `hack doctor` reports a fixed refusal that names no value. Neither `hack doctor --fix`,
a removal nor the sweep of leftover `.remove` files lists, reads, moves or deletes
anything behind the link. Replace the link with a regular directory or file.

## Choosing the right execution surface

- `hack host exec` / `hack host shell`: run on your host machine with Hack-resolved env injected.
- `hack run <service> ...`: run a one-off command in the compose network with an ephemeral service container.
- `hack exec <service> ...`: run inside an already-running container when you specifically need that container's live filesystem or process context.

For host execution, `--scope` means "which env scope should Hack inject", not "where should this run."
For example, `hack host exec --scope api -- bun db:migrate` still runs on the host.

## Command and delivery matrix

Every command that accepts `--env` resolves it with the same rule: omitted selects
the configured default overlay (`env.defaultOverlay`); `base`, `default` or `none`
selects base layers only; any other value must be a canonical overlay name and selects
that overlay. The table lists every such command; `tests/env-command-matrix.test.ts`
fails when a command gains or loses `--env` without a matching row, or when a row's selectors
drift from the CLI. Commands not listed here refuse `--env` as an option that is not
valid for them (arguments after a standalone `--` belong to the child command).

The **Selectors** column lists the env-related flags each command accepts.
`--service` selects a Compose service scope, `--scope` selects the env scope injected
into a host command, and `--target` on env and host commands chooses the `host` or
`compose` env view. On `up`, `down` and `restart`, `--target` is execution routing
(`auto|local|remote`), not an env view.

| Command | Selectors | Resolution timing | Refresh path | Native and compose limits |
| --- | --- | --- | --- | --- |
| `hack up` | `--env`, `--target` | Once, when services are created; values go into Compose containers and lifecycle hooks/processes, and the selection is recorded for the running stack. | `hack restart` or `hack env apply --service <service>`; editing env files does not change running containers. | Authored native projects receive the same selection before dispatch. |
| `hack pull` | `--env` | Selects the environment used to interpolate image references before pulling. | Rerun `hack pull` to refresh images. | Applies to Compose and native projects. |
| `hack data export` | `--env` | Once, before any engine call; omitted reuses the selection recorded for the instance (base included); with no record, a project with overlays (env layers, or legacy `.hack/.env.<name>` files and secret-store-only overlays) refuses with `E_USAGE` naming them, and one without overlays uses base; the managed Compose env (engine selection such as `DOCKER_HOST`/`DOCKER_CONTEXT`, interpolation values) goes to Compose, the volume and container reads and the helper containers. Nothing is delivered to services. | Not needed; each export resolves again. | Compose backend only; the native runtime backend refuses the command. |
| `hack data import` | `--env` | Once, before any engine call; omitted reuses the selection recorded for the instance (base included); with no record, a project with overlays (env layers, or legacy `.hack/.env.<name>` files and secret-store-only overlays) refuses with `E_USAGE` naming them, and one without overlays uses base; the managed Compose env goes to Compose, the volume and container reads, `docker volume create` and the helper containers. Nothing is delivered to services. | Not needed; each import resolves again. | Compose backend only; the native runtime backend refuses the command. |
| `hack down` | `--env`, `--service`, `--target` | At teardown, for Compose interpolation and `COMPOSE_PROFILES`, and for lifecycle down hooks when stopping the whole copy. Omitted reuses the running stack's recorded selection, including base, or uses the configured default. Down also enables every profile the stack's last `up` activated. | None; nothing is delivered to containers. | With `--service`, only that service stops on the local Compose backend. The native runtime backend refuses `--env`. |
| `hack restart` | `--env`, `--target` | When services are recreated; omitted reuses the selection recorded for the running stack (base included), else the configured default, and an explicit `--env` (including `base`) wins. | This is the refresh path for the whole stack or the named services. | Authored native projects receive the same selection before dispatch. |
| `hack run` | `--env` | Per invocation, for the new one-off container; omitted reuses the selection recorded for the running stack, else the configured default, so the run can use the running dependencies. | Each run resolves again. | The native backend accepts only the running selection: an `--env` that differs, or an empty one, is refused; restart with the selection first. An authored `.hack/hack.project.json` project (experimental, a bounded subset) on the Compose backend does not yet reuse the recorded selection: omitted `--env` resolves the configured default, so pass the running overlay explicitly. |
| `hack exec` | `--env` | On Compose, exec uses the running container’s environment. Native image projects resolve fresh values for exec. See [when Hack warns about changes](#stale-env-warning-on-hack-exec). | Use `hack restart <service>` for a Compose-file service on Compose. Restart the whole project for the native runtime or an authored project. | Compose-file projects on Compose check an explicit `--env` against the running selection and refuse a mismatch. Omit `--env` for exec on the native runtime or in an authored project on Compose. Both reject it. |
| `hack env list` | `--env`, `--service` | Per invocation, read-only metadata; values require `--show-values` in a terminal. | Not needed. | Reads files; no runtime required. |
| `hack env get` | `--env`, `--service` | Per invocation; prints exactly one plaintext value to stdout. | Not needed. | Reads files; refuses native project inputs. |
| `hack env protect` | `--env`, `--service` | Per invocation; lists plaintext names or encrypts chosen keys in their original scopes and layers. Omitted `--env` covers all overlays. | Runtime values stay the same. | Requires YAML layers; mutates this checkout only. |
| `hack env explain` | `--env`, `--service`, `--target` | Per invocation; reports source, precedence and delivery without the value. | Not needed. | Reads files; no runtime required. |
| `hack env apply` | `--env`, `--service` | Runs `hack restart [service]` with the same `--branch` and `--env`. | After edits, `hack ps`, `hack status`, and `hack doctor` report stale env and print the refresh command. | Omit `--service` to refresh the whole instance. For a linked worktree with `worktree.auto_branch=false`, select its base with `--path` and omit `--branch`. |
| `hack env add` | `--env`, `--service` | Selects the file written (`hack.env.<name>.yaml`, or the base file for `base`/`default`/`none`; `--local` writes the local variant). | Running workloads keep old values until `hack env apply` or `hack restart`. | Mutates only env files. |
| `hack env set` | `--env`, `--service` | Alias for `hack env add`, except that it refuses a dangling layer link. | Same as `hack env add`. | Mutates only env files. |
| `hack env hydrate` | `--env`, `--service` | Selects the local file written, as for `hack env add --local`; imports every entry in one commit. | Same as `hack env add`. | Mutates only the machine-local env file; refuses a git-tracked one. |
| `hack env unset` | `--env`, `--service` | Selects the file the key is removed from, as for `hack env add`. | Same as `hack env add`. | Mutates only env files. |
| `hack env materialize` | `--env`, `--service` | Writes `.hack/.env` once, at invocation. | Rerun `hack env materialize`. | Compatibility output for external tools; runtime injection does not depend on it. |
| `hack env exec` | `--env`, `--service`, `--target` | Per invocation, into one host command (host view by default). | Each invocation resolves again. | Runs on the host, not in a container. |
| `hack env shell` | `--env`, `--service`, `--target` | When the shell starts. | Start a new shell. | Runs on the host, not in a container. |
| `hack host exec` | `--env`, `--scope`, `--service`, `--target` | Per invocation, into one host command (host view by default). | Each invocation resolves again. | Runs on the host, not in a container. |
| `hack host shell` | `--env`, `--scope`, `--service`, `--target` | When the shell starts. | Start a new shell. | Runs on the host, not in a container. |
| `hack config show` | `--env` | Reads the selected Compose checkout's layers and winning values. Secrets are shown as markers. | Rerun to read current files. | Compose projects. Requires `--json`. No runtime required. |
| `hack config validate` | `--env` | Checks a Compose patch on stdin against the selected layers without decrypting env secrets. Patch mode requires `--stdin` and `--json` and omits `--file`, `--profile` and `--domain`. | Not needed. | Native validation with `--env` resolves the selection without reading managed env documents. It requires an authored project and cannot be combined with `--file`. |
| `hack config apply` | `--env` | Checks and writes the Compose patch against the selected layers. | Env edits take effect the next time services start. | Compose projects. Requires `--json` and a patch on stdin. Does not restart services. |
| `hack config plan` | `--env` | Per invocation; metadata only (names, scopes, secret flags), never decrypted. | Not needed. | Authored native projects only. |
| `hack project target` | `--env`, `--service` | Per invocation, read-only; reports the overlay selection (explicit, project default or base) without reading env files or values. | Not needed. | Selection only: overlay existence is not checked; no runtime required. |
| `hack project task list` | `--env` | Per invocation, read-only; selects the overlay that each recipe's reviewed env scope is compared with, without reading env files or values. | Not needed. | Selection only; lists recipes and runs nothing, so no runtime is required. |
| `hack project task inspect` | `--env` | Per invocation, read-only; as for `hack project task list`, for one recipe. | Not needed. | Selection only; runs nothing, so no runtime is required. |
| `hack session start` | `--env`, `--service` | When the workspace is created; the name gains `.env-<name>` (`.env-base` for base spellings), and `--up` runs `hack up -d` with the same selection. | Start a new workspace or pass `--env` to `hack session exec`. | Injects into the workspace shell, not into containers. |
| `hack session exec` | `--env`, `--service` | Per command; omitted reuses the selection encoded in the workspace name. | Each command resolves again. | Injects into the workspace command, not into containers. |

### Check a running Compose environment with `hack ps`

Run `hack ps` for the same checkout and branch you started. Hack compares
each running service's current environment with the fingerprint from its
last start. It uses the saved overlay, even if the project default has
changed. A comment edit or a reverted change produces no warning when
all running services still match.

In `hack ps --json`, look for `env.stale` and `env.applyCommand`. When the
reason is `fingerprint_changed`, `staleServices` names the services that
differ. If just one of several running services changed, the command
targets that service. Replicas count as one service.

When Hack cannot compare every running service and finds no confirmed
difference, newer source files can still trigger a `sources_modified`
warning. Check `modifiedSources` before applying the environment to the
whole instance. The report omits variable names and values. If the listing
has no running services or no matching startup record, it omits `env`.

### Stale env warning on `hack exec`

For a project defined in `.hack/hack.project.json` and running on **Compose**,
`hack exec` uses the [saved generation](reference/native-compose-commands.md).
It skips the comparison below, so an edit can leave the running value out of
date without a warning. A one-off `hack run` refuses inputs that differ from
the saved generation. To apply the edit, restart the whole project with the
intended profile and overlay, for example `hack restart --profile dev --env qa`.

A project switched with [`hack config adopt`](reference/native-compose-adoption.md)
also skips the check. The command runs in the retained containers.

For Compose-file projects on Compose, `hack up` and `hack restart` record a keyed
digest of the environment delivered to each service they create. The digest
lives in `.hack/.internal/runtime-state.json` and holds no key name or value.
`hack exec` resolves the same environment again. If the digest differs, it prints
a warning to stderr that names the service and suggests `hack restart <service>`. The command
still runs with the env the container was created with, and stdout stays the target
command's output. The warning never prints a key or value.

The check is advisory. Identical env, state written before this check existed, and a
service whose last targeted restart failed produce no warning. `hack up <service>`,
`hack restart <service>` and `hack env apply --service <service>` refresh only the
named services' digests.

Projects on the native runtime backend run the same check. The foreground `hack up` or `hack restart` records
value-free digests of the env selection it delivered once the run is ready, in
`.hack/.internal/native-env-fingerprints/` (one file per instance, mode 0600). The
record is bound to that run and removed when the foreground ends. `hack exec` resolves
the same selection again: for a Compose-file (image) project, the env for the run's
recorded env name; for an authored project, the managed values for the recorded
`--env` and `--profile` selection. When they differ, it prints one fixed warning to
stderr that names the service and suggests `hack restart`, since native restart is
whole-project. For authored projects the digest includes each selected source
key once, even if multiple `env_ref` destinations use it. The command receives
the destination names.

When worktree inheritance is enabled, an authored project at the root of a
linked worktree can inherit local layers from the primary checkout. A project
in a subdirectory uses its own layers. For example, for a project in
`apps/web`, local files in the primary checkout's root and its `apps/web`
directory do not count. Without a matching startup selection, `hack exec`
and `hack run` can proceed only when there are no applicable layers. Adding
a layer before dispatch invalidates that decision.

When a nested project has no matching startup selection and its checkout
uses a separate Git directory, the Rust CLI checks that `core.worktree`
in `config` or an enabled `config.worktree` points back to the checkout. If
it cannot verify the return path, or the checkout is a linked worktree of
a submodule, it defers to the compatibility command before sending anything.
A change to either config file while the command is waiting can stop the
launch. Retry after the checkout is stable.

An image-project exec receives freshly resolved values itself, so its
warning says the running service still uses the env it started with. A restart drops
the record once the previous run stops, so a failed restart produces no warning. A
record from another run, a missing record, or any resolution failure produces no
warning. An authored-project check is bounded: after five seconds without a result
it is skipped and the command's output and exit code follow as usual. Ctrl-C during
the check ends the command with exit code 130 without waiting for it.

MCP tools accept no env selector. They run the CLI without `--env`, so each row's
omitted-`--env` behavior applies.

An overlay name is a label for a set of env files. It implies no production authority
and no network or instance isolation: a `prod` overlay still runs on the local stack,
and two overlays share the same instance unless you choose a separate branch instance.

## Common commands

Inspect resolved env:

```bash
hack env list
hack env list --env qa
hack env list --env qa --service api
hack env list --json
hack env list --json --plaintext-values
hack env list --show-values
hack env overlay list
hack env overlay add qa
hack env explain GITHUB_TOKEN --env runner --service installer --target compose
```

`hack env explain` never prints the value. It reports availability, secret classification,
how the winning entry is stored (`kind`: `plain`, `encrypted` or `external`),
selected/effective scope, source file and precedence, and whether the value is delivered to host
lifecycle code or Compose. For an [external secret reference](#external-secret-references) it also
prints the reference. Recreate just one service after an env change with:

```bash
hack env apply --service api --env qa
```

`env list` prints names, scopes, source layers and whether each value is set. It hides **all** values, including plaintext entries migrated from legacy dotenv files. JSON omits the `value` field and includes `has_value`. Modern listings do not decrypt values. Legacy backend inspection may require backend access to determine availability.

JSON also reports `key_state`, whether the project env key can be read, without the key or any value. It looks for the key in the same order as the runtime: the checkout's `.hack.secret.key`, the shared or primary-checkout copy, then `HACK_ENV_SECRET_KEY`.

| `key_state` | Meaning |
| --- | --- |
| `ok` | A key is present and readable. It is not checked against existing values; `hack doctor` reports a layer the key cannot decrypt. |
| `missing` | No key file and no `HACK_ENV_SECRET_KEY`. An empty or whitespace-only key file counts as absent, as it does for the runtime, so the next location is used. Names are still listed. Copy the original key from a checkout that has it; a new key cannot decrypt existing values. |
| `unreadable` | A key file exists but is refused (a symlink, not a regular file, unreadable, not UTF-8 or larger than 1 MiB). Names are still listed. Run `hack doctor`. |
| `not_checked` | The project uses the legacy `hack.env.json` contract, which does not use this key. |

`key_source` says which source answered, never the key:

| `key_source` | Meaning |
| --- | --- |
| `{"kind":"file","origin":…,"path":…,"relative_path":…}` | A key file. `origin` is `checkout` (this checkout's `.hack.secret.key`), `shared` (the git common dir, shared by linked worktrees), `primary_checkout` (inherited from the primary worktree) or `override` (`--key-file`). `relative_path` is relative to the checkout, or null when the file is outside it. `path` is null only for a `--key-file` path that names nothing. |
| `{"kind":"env","origin":…,"name":…}` | An environment variable, by NAME: `HACK_ENV_SECRET_KEY` (`origin: default`) or the variable given with `--key-env` (`origin: override`). |
| `{"kind":"none"}` | No key was found (`key_state: missing`). |
| `null` | A key file was refused and its location cannot be told (`key_state: unreadable`). |
| `{"kind":"secret_store","backend":…}` | Legacy `hack.env.json` contract; secrets live in the configured secret store. |

`--key-file <path>` or `--key-env <NAME>` on `env list`, `env get`, `env set` and `env add` uses that key for one run instead of the discovery order above. Pass a path or a variable NAME, never the key itself; a refused `--key-env` argument is not echoed. While an override is given, Hack does not fall back to other key locations and never creates or adopts a key file, so `env set --secret` encrypts with the chosen key. Encryption with an override follows the usual key rules: a git-tracked key file is refused, so is a key file inside a git checkout that git does not ignore (Hack does not edit ignore rules for an override), and so is a key that differs from the one this checkout would otherwise find, so a project never ends up with secrets under two keys. A `--key-file` path that names nothing is reported as `path: null` rather than echoed.

JSON also lists `overlays`: every committed `.hack/hack.env.<name>.yaml`, every overlay that exists only as its machine-local `.hack/hack.env.<name>.local.yaml`, and the configured default overlay even before it has a file. In a linked worktree that inherits local inputs, it also lists overlays that exist only as the primary checkout's `.hack/hack.env.<name>.local.yaml`, which `--env <name>` reads there. Each entry has `name`, `path`, `exists`, `local_path`, `local_exists`, `inherited_local_path` (null when nothing is inherited), `inherited_local_exists` and `default`; layers may be regular files or in-project symlinks. `hack env overlay list --json` returns the same list in a `hack.env-overlays.v1` envelope. `hack env overlay add <name>` creates an empty committed overlay file, refuses a name that exists, makes sure `.hack/.gitignore` ignores its machine-local layer, and with `--json` reports whether git ignores each path. `base`, `default`, `none` and `local` are reserved names.

`--plaintext-values` (with `--json` only) adds `value` to rows stored as plaintext, from the same read as the names. Rows stored as secrets never get a `value`, no key is needed, and the output is safe to pipe. Use it instead of one `env get` per plaintext name.

`--show-values` reveals resolved values only when both stdin and stdout are terminals and interaction is enabled. The older `--show-secrets` spelling is an alias. Redirecting or piping the output refuses the reveal, including with `--json`; ordinary `--json` is metadata only. Use `env get KEY` for an explicit single-value read in a script.

This prevents accidental exposure in logs and transcripts; it is **not an access
control against a local process**. A process can open a pseudo-terminal or call
`env get` for each key. Both commands run with the caller's filesystem and key
access. Treat explicit reads as plaintext sinks.

### Updating scripts and lifecycle hooks

- Replace non-interactive `env list --json --show-secrets` with explicit
  `hack env get KEY` reads for the keys the script needs. Keep the same `--env`
  and `--service` selection; do not log the resulting plaintext. For availability
  checks, use ordinary `env list --json` and `has_value` instead of `value`.
- Prefer the hidden terminal prompt or `--value-stdin` for secret writes. A
  secret value passed as an argument still works, with a warning that it is in
  your shell history.
- Legacy lifecycle hooks and processes receive **only global contract
  values**, rather than every service's values. Put only the values those hooks
  actually need in global scope. Service-scoped values remain with their service.
- Stop parsing the old tab column positions. Modern text rows are
  `KEY<TAB>SCOPE<TAB>set<TAB>LAYER`, with a fifth value column only on explicit
  reveal. Legacy rows keep their metadata columns, replace the seventh value
  column with `set`/`unset` by default, and add the source layer as column eight.
  Prefer JSON metadata or an explicit single-key read to positional parsing.
- Run `hack env protect` to list plaintext names, then choose keys to encrypt in
  place. This covers all overlays unless `--env` narrows it; it does not erase
  legacy compatibility copies or make ordinary config entries secret by itself.

`env set KEY value` without `--secret` can replace an encrypted entry with
plaintext. Use `--secret --value-stdin` when updating secrets.

Read one value explicitly:

```bash
hack env get SERVICE_TOKEN --service api
hack env get SERVICE_TOKEN --service api --env qa
hack env get API_BASE_URL --env default
```

`hack env get KEY_NAME` writes exactly the resolved UTF-8 value to stdout, with
**no added newline**, quotes, label, or JSON envelope. Empty values succeed with
zero output bytes. Multiline content and trailing newlines are preserved; shell
command substitution may itself remove trailing newlines. Missing or deleted
values exit nonzero with an error on stderr and empty stdout. Invalid arguments,
malformed env files, and unavailable or denied keys/backends also fail without
printing values, ciphertext, or raw backend errors. `--json` and `--show-secrets`
are not accepted by `get`; help is available separately with `--help`.

Omitting `--env` uses the configured default overlay. `--env default` (also
`--env base` or `--env none`) selects base layers, including local overrides.
An absent optional overlay keeps the existing base/local fallback behavior.
`--service api` selects global plus service values using the same layer ordering
as runtime injection; the default scope is `global`. Linked worktrees use the
same primary-local inheritance and checkout-local precedence as other env flows.
`get` returns that stored scope's value without host-address rewriting.

This explicit command needs no running containers and adds no confirmation.
Existing native keychain authorization still applies. Modern YAML secrets decrypt
only the requested winning entry, so an unrelated missing key or corrupt encrypted
value does not force disclosure or block a plaintext read. Legacy projects retain
their configured backend and declared-key lookup; only the requested overlay/base
key is fetched. The existing encrypted-file backend internally decrypts its sealed
bundle. Empty legacy values are returned as present by `get`; legacy runtime
injection keeps its existing empty-value fallback behavior.

`get` does not migrate or materialize env files, write plaintext artifacts, or add
secret values to diagnostics, MCP tools, or audit output. Treat its stdout as a
secret when the requested value is sensitive; avoid redirecting it into logs or
committed files. Use `hack env explain KEY_NAME` for inspection without disclosure.

Add or update values:

```bash
hack env add API_BASE_URL https://api.example.com
hack env add --env qa API_BASE_URL https://qa.example.com
hack env add API_BASE_URL https://api.example.com --local
```

`hack env set` is a compatibility alias for `hack env add`; prefer `add`.
The two differ on an in-project dangling layer link: `set` refuses it and `add` replaces it.

### Entering secret values

You can pass a secret value as an argument, as with any other value:

```bash
hack env add SERVICE_TOKEN tok_example --service api --secret
```

Hack stores it and prints a warning, because an argument lands in shell history and is
briefly visible to other local tools through process listings. These forms avoid both:

```bash
# Pipe the value from a secret manager or file; it never appears in argv.
<secret-source> | hack env add SERVICE_TOKEN --service api --secret --value-stdin
hack env add SERVICE_TOKEN --service api --secret --value-stdin < token.txt

# In an interactive terminal, omit the value to use the hidden prompt.
hack env add SERVICE_TOKEN --service api --secret
```

`--allow-secret-argv` accepts an argument value without the warning, for scripts that have chosen that trade-off. Agents should use `--value-stdin`, so the value never appears in a command line or transcript.

`--value-stdin` works on `hack env add` and `hack env set`, with or without `--secret`.
It reads all of stdin, up to 64 KiB, and strips exactly one trailing newline (`\n` or
`\r\n`), so `printf '%s\n' "$value"` and `printf '%s' "$value"` store the same value; any
further trailing newlines are kept. It refuses, with a fixed message that never repeats the
input and without writing anything:

- an interactive terminal on stdin (pipe the value, or drop `--value-stdin` for the hidden prompt)
- a value argument alongside the flag, including `KEY=value`
- a missing key argument
- empty input, input over 64 KiB, invalid UTF-8, or a NUL byte
- input that has not reached end of file within 30 seconds, for example a pipe whose writer
  never closes it, or an inherited stdin that nothing writes to. Close the pipe after writing
  the value, or redirect from a file. `HACK_ENV_VALUE_STDIN_TIMEOUT_MS` sets the deadline
  (1,000–600,000 ms).

Calls to the OS keychain (macOS Keychain, or the Secret Service over the D-Bus session bus on
Linux) are bounded too. With no desktop session, a locked keychain, or a session bus that never
answers, the call fails after 60 seconds with a fixed message instead of waiting. The outcome of a
timed-out write or delete is unknown, so check it once the keychain responds. For unattended
hosts, use the `encrypted_file` secrets backend with its key file in place or
`HACK_SECRETS_FILE_KEY` set; without either, that backend also reads its key from the keychain.
`HACK_KEYCHAIN_TIMEOUT_MS` sets this deadline (1,000–600,000 ms).

`--local` writes to the worktree-local override file (`.hack/hack.env.local.yaml` or
`.hack/hack.env.<overlay>.local.yaml`) instead of the shared repo env file — use it for
per-checkout values you don't want to commit. A machine-local layer that `hack env set --local`,
`hack env unset --local` or `hack env hydrate` creates is private (mode 0600) from creation,
whatever your umask, because it can hold plaintext values. An existing layer that other users
can read (made by an older version or by hand) is set to 0600 by the next of these writes,
even one that changes nothing; `hack doctor --fix` does it at once. Tracked layers keep the
umask default. These commands create no new directory for values: the layers live
in the existing `.hack` directory, whose mode they don't change.

With no env layers yet, `hack env set --local` writes legacy `.hack/.env` (or
`.hack/.env.<overlay>`), including when a `hack.env.json` contract exists.
Use `hack env add --local` to migrate first and then write the machine-local layer.
Contract migration writes `plain_env` values from legacy dotenv files to the gitignored
machine-local layer, never a tracked layer, and refuses a `plain_env` value that comes only
from your shell. It reports each moved key and destination path, without values. It refuses
a local destination already tracked by Git. Values declared as `keychain` migrate to tracked
layers as ciphertext.
Migration requires effective ignore protection before writing plaintext. It refuses
an outdated read-only `.hack/.gitignore` or a local destination that Git does not ignore.

Machine-local writes (`hack env set`, `add` and `unset` with `--local`, and `hack env
hydrate`) apply the same protection before every write, to every local layer
(`hack.env.local.yaml` and each `hack.env.<overlay>.local.yaml`). They refuse, with a
message that names the file and no value:

- a local layer that is a symbolic link, wherever it points (Git checks the link's
  name, while a write would replace the file it names, which may be tracked);
- a local layer that Git tracks, or one whose tracking Git cannot report inside a
  checkout;
- a local layer that no effective rule ignores, after Hack has tried once to restore
  the managed `.hack/.gitignore` block (a read-only file, or a later rule that
  re-includes the layer, leaves it unignored).

Outside a Git checkout nothing can commit the layer, so these checks pass. Hack decides
"outside a checkout" only on confirmed absence: it looks for a `.git` entry above both the
project path you gave and its resolved path, and treats an entry it cannot inspect, or a
path it cannot resolve, as inside. The same checks apply to a legacy `.hack/.env` (or
overlay) that `hack env set` or `unset` rewrites in a project without env layers, after
Hack adds its `info/exclude` entry. A machine-local write replaces the checked path
itself: it never resolves the destination through a symbolic link.

**What these protections cover.** Hack protects machine-local values and keys against
accidental collection by Git and against other users of the machine: it refuses or
reports a file Git tracks, cannot report on, or does not ignore; it keeps files private
to your user; and it binds each check to the file it actually opens or replaces. A
process already running as your user is out of scope: it can read the key and every
machine-local file directly, so Hack adds no machinery whose only purpose is to defeat
such a process racing its checks.
Without `hack.env.json`, `set --local` still writes `.hack/.env`; if a contract is
added later, migration keeps those values machine-local too.

Repeating `hack env add` or `hack env set` with the value already stored is a no-op: when
the existing secret decrypts to the same value under the current key, its ciphertext is
kept, so once Hack has written the file it stays byte-identical and Git shows no change.
A hand-edited file (comments, other formatting, or no `global: {}`) is normalized on the
first repeat and stays byte-identical after that. A different value, a plain entry
becoming secret, or an entry that does not decrypt under the current key gets new
ciphertext with a fresh IV. Each command writes one key; a script that sets several keys
is not atomic across them. To write many machine-local values in one commit, use
`hack env hydrate` (below).

Each env file write goes to a hidden `.<file>.<id>.tmp` file in the same directory and
replaces the file by rename, so an interrupted write leaves the previous file in place.
A write killed before the rename can leave that staging file behind. It holds the whole
new layer, so `.hack/.gitignore` ignores `.hack.env*.tmp`, and you can delete it. Hack
does not remove it on the next write, because another write may still be using it. The
rename has these effects:

- a symlinked YAML env layer is allowed only when its fully resolved path stays inside
  the project's real root. Relative links and link chains are resolved at each hop; a
  root behind a symlink works too. An allowed link keeps its link, the write lands at
  its target, and the staging file is created next to that target
- outside targets (including dangling outside links), sibling-prefix escapes and link
  loops are refused with a closed, value-free error before reading values from stdin
  or writing decrypted or hydrated output. This applies to the base, tracked overlays
  and local layers, including init scaffold writes; mutation discovery checks all named
  YAML layers, including case-variant names on case-insensitive filesystems.
  `hack doctor --fix` reports an error for a `.hack` linked outside the project
  and leaves the link and outside files in place
- `hack env set` and `hack env unset` refuse an in-project symlink whose target does not
  exist with `E_PATH_CONFLICT`, and strict planning and hydrate reads refuse it too. Replace
  or remove the link, then retry. `hack env add` replaces that link with a regular file
- the writer rechecks both the layer and its resolved destination before staging and
  commit. These path checks narrow concurrent-swap races; they are not an atomic
  filesystem fence against a directory changed after the last check
- a hard link is broken: the env file gets a new inode, and any other name for the old
  file keeps the previous contents
- the directory must be writable, even when the env file itself is writable; if it is
  not (for example a `.hack` directory at mode `0555`), Hack refuses with a one-line
  error that names the env file and says its directory is not writable

A rename does not need write access to the file it replaces, so Hack checks that access
itself before it stages anything. It refuses to replace an existing env file that it
cannot read, that is not a regular file, that is not writable, or whose owner and group
it cannot keep (for example a root-owned file left by an earlier `sudo hack`). `hack env
unset` refuses an env file it cannot read in the same way, rather than reporting that
there is nothing to remove. The error is one line under every `HACK_LOGGER` backend
(`HACK_DEBUG=1` adds the stack), names the file and the reason, never a value, and the
file is left as it was. Fix the file's permissions or ownership and run the command
again. A rewrite keeps the file's permission bits, owner and group.

This includes a file you own whose group you are not a member of. Without root, the new
file cannot be given that group, so Hack refuses rather than let the file fall back to
your default group: keeping group-readable permission bits under a different group could let other
accounts read it (on macOS the default group is usually `staff`, which every local
account belongs to). Such a file usually comes from moving it (`mv`) out of a directory
with another group, for example `/tmp` on macOS, where new files take the directory's
group `wheel`, or from being removed from the file's group. Run `chgrp <your-group>
<file>` and run the command again.

The other files these commands write fail the same way. These are `.hack/.gitignore`
(`--local` and `hydrate`), `.hack.secret.key` (the first `--secret` value, including
the key lock Hack takes in the git directory first), the repository root `.gitignore`
entry for that key, and `.hack/.internal/` (the `hydrate` lock). If a write is denied,
the filesystem is read-only, the disk or quota is full, a parent path is not a
directory, or a directory is in the way of a file, Hack prints one line. That line
names the file or directory Hack was writing, gives the reason and says what to fix. It
never shows the raw system error, the hidden staging file name or the lock's staging
file. An env file on a read-only filesystem is reported as a read-only filesystem, not
as a file that is not writable.

Each of these lines starts with a stable code, and `--json` puts the same code and
message in the envelope:

- `E_PERMISSION`: permission denied, a read-only filesystem, or an owner or group Hack
  cannot keep. A `.hack` directory you cannot search (for example mode `0644`) and one
  you cannot write (for example mode `0555`) both give this code.
- `E_NO_SPACE`: the disk or the disk quota is full.
- `E_PATH_CONFLICT`: a path is the wrong kind of entry, such as a file where Hack needs
  a directory, a directory where Hack needs a file (including a `.hack/.gitignore` that
  is a directory or a symlink), or a `.hack/.internal` that `hack env hydrate` finds to
  be a symlink (dangling or not). A file name or path that is too long for the
  filesystem is reported with this code too; use a shorter `--env` overlay name or
  move the project to a shorter path.
- `E_CONFIG_INVALID`: `hack env hydrate` could not check its project inputs. A
  `.hack/.internal` that is a file gives this code with `Cannot inspect Hack project
  inputs. Check filesystem permissions and paths before retrying. Values omitted.`:
  Hack cannot tell whether the private state it keeps inside `.hack/.internal`
  exists, so it stops before hydrating instead of treating it as absent. Replace
  the file with a directory (or remove it), then retry.
- `E_LOCKED`: the project env key lock (`<git common dir>/.hack.secret.key.lock`, taken
  by the first `--secret` value) stayed held for the whole 10-second wait. Nothing was
  written. Another hack command may be creating the key; retry when it finishes. If no
  other hack command is running, the lock is stale (for example its process ID now
  belongs to an unrelated process, which Hack never treats as abandoned): remove the
  lock file the message names, then retry.

The first `--secret` value also works on a filesystem without hard links, such as ExFAT
or FAT on a USB drive. Hack normally publishes the key file and its locks with a hard
link, so they appear complete or not at all. Where that is not possible, it creates an
empty placeholder exclusively and renames the complete file over it, which keeps the
same rules: an existing file or symlink is never replaced or followed, and a reader
never sees a partial file. If Hack is killed between those two steps, an empty
`.hack.secret.key` or lock file is left behind. Hack refuses it rather than use or
replace it; remove it and run the command again. ExFAT and FAT do not store Unix
permissions, so on such a drive the key file is not limited to your user the way mode
`0600` limits it elsewhere. The private staging directory (`.hack-staging/`) is the same: Hack still refuses one
that is a link or belongs to another user, but accepts the drive's mount-wide mode.

If you omit `key`, `value`, or `--service`, `hack env add` prompts for them interactively.
Pass `--no-interactive` (or set `HACK_NO_INTERACTIVE=1`) for scripted/agent usage: the
command applies documented defaults or fails fast with `E_INTERACTIVE_REQUIRED` instead of
blocking on a prompt. In scripts, supply secret values with `--value-stdin` rather than as
arguments. `hack env unset` and `hack env set` accept `--local` and
`--no-interactive` too.

Remove a value:

```bash
hack env unset API_BASE_URL
hack env unset SERVICE_TOKEN --service api --env qa
hack env unset API_BASE_URL --local
```

## Encrypt existing plaintext entries

List plaintext key names and their scopes/layers without revealing values:

```bash
hack env protect
hack env protect --json
```

Encrypt chosen keys in place:

```bash
hack env protect API_TOKEN DATABASE_URL
hack env protect api.API_TOKEN --env qa
hack env protect API_TOKEN --service api
```

An unqualified key covers every matching scope and overlay in this checkout.
`--env default` selects base layers; omitting `--env` covers all overlays.
For a retained tracked `hack.env.local.yaml` overlay, `--env local` covers both
that file and its `hack.env.local.local.yaml` override. Base selection leaves
both overlay files untouched.
The value, scope and overlay remain the same; only its YAML representation changes
to an encrypted entry. Already encrypted entries and null removals are unchanged.
The command re-reads each layer under its write lock and refuses conflicting edits.
It refuses a missing or incorrect key when existing encrypted entries cannot be
decrypted, and refuses unknown keys before converting any entries.
Files commit independently: if a later file fails, retry to finish the remaining
entries. Inventory and conversion do not require typing or copying values.

Only this checkout's files are mutation targets. Run the command in the primary
checkout to encrypt inherited primary-local entries. Legacy `.env` compatibility
copies remain until migration cleanup or explicit removal; encrypting a YAML entry
does not erase those copies. `doctor --migrate-env-config` prints the remaining
plaintext key names and a `hack env protect` command after migration.

Migration cleanup keeps content and file-identity receipts from its source
inventory. After confirmation, it takes the source writer locks, checks those
receipts and rechecks current YAML delivery and Compose references before
removing anything. A legacy store and its key use their separate owner locks,
including the key lock shared by every store using that path.
Changed sources or delivery refuse cleanup with reconciliation
advice; migration writes already completed remain. Confirmed removals before a
failure are named. Implicit commands retain legacy files; cleanup needs the
separate explicit invocation and its snapshot and successful-project-run checks.
A completed migration is a no-op on retry. Keep the copies and keys if legacy
values changed afterward. Restore the snapshot with `--preserve-changes` to keep
later edits privately, or reconcile chosen values with `env set KEY --value-stdin`
(use `--local` for machine-local values, add `--secret` for secrets and preserve
scope/overlay). Check delivery before previewing cleanup again. Editors and older writers
that do not take Hack's locks can still race a filesystem operation.

### Concurrent writes to one env file

Hack env commands that change an env file never silently lose another command's change.
`hack env set`, `hack env add`, `hack env unset` and `hack env hydrate` each read the
file, change it and replace it while holding that file's write lock,
`.hack/.internal/<file name>.lock` (for example `.hack/.internal/hack.env.yaml.lock`).
The same applies to the legacy `.hack/.env` files. So when several commands change
different keys of the same file at once, every change is kept. A command
that finds the lock held waits up to 10 seconds, then stops with a one-line message that
names the file and its lock and says nothing was written; run it again. The lock is
released when the command ends. If a command is killed while it holds the lock, the next
command takes the lock over once it confirms that process has exited.

Hack never removes a lock it cannot prove is abandoned. That includes a lock file that
is not a complete Hack receipt, one owned by another user or writable by others, and one
that names a process ID now used by an unrelated live process. In those cases every
retry would wait and fail the same way, so the message also says what to do: if no
`hack env` command is running, remove the lock file it names and retry. If a command was
killed while it was taking over an abandoned lock, it leaves `<lock>.recovery` behind,
and the message says the recovery guard is busy and names both paths; when no `hack env`
command is running, remove both and retry. `hack env hydrate` reports the same message
when it cannot get the env file's lock.

`.hack/.internal/` is ignored by the managed `.hack/.gitignore`, so lock files never show
in `git status`. If `.hack/.internal` is a symlink, dangling or not, these commands
refuse with one `E_PATH_CONFLICT` line instead of creating the lock through it. If it is a
regular file, they refuse with one `E_CONFIG_INVALID` line (`Cannot inspect Hack project
inputs...`) and write nothing. If you cannot write the directory that
holds the env file (for example a read-only checkout), no lock is taken: no command can
replace the file there, so a command that changes nothing still succeeds and one that
would change the file is refused as before.

Programs that do not take this lock, such as an editor or Hack v4, are not kept out. For
`hack.env*.yaml` files, `hack env set`, `add`, `unset` and `hydrate` also check that the
file still has the contents they read just before replacing it. If it changed, the
command writes nothing and stops with a retryable conflict ("The file changed while it
was being replaced; nothing was written."), or, for `hydrate`, a `concurrent_write`
refusal. That check narrows the window in which such a program's write can be
overwritten, but cannot close it.

### Hydrate machine-local values in one step

`hack env hydrate` imports many values into the machine-local layer at once, for example
when a new checkout or machine pulls its secrets from a secret manager. Tracked defaults
stay in `hack.env.default.yaml`; hydration writes only the gitignored local layer
(`.hack/hack.env.local.yaml`, or `.hack/hack.env.<overlay>.local.yaml` with `--env`).

```bash
# Pipe KEY=value lines from a secret manager; values never appear in argv.
<secret-source> | hack env hydrate --secret

# Or read a file, or a pipe such as <(secret-source).
hack env hydrate --secret --file .secrets.env
hack env hydrate --secret --file secrets.json --format json --env qa --service api
```

The Rust CLI can import a pipe or a regular file into a canonical layer
in either format. It checks that the current key opens all existing
ciphertext, including entries about to change. Use `--secret` when an
imported name already has an encrypted value. If the key or layer changes
while input is arriving, verify both before starting another import.
The CLI never retries a consumed stream. An identical import preserves
the file's timestamp and permissions. Use `hack env fix-perms` to tighten
an existing layer's permissions.

Input comes only from piped stdin or `--file`, never from arguments, and is at most
1 MiB. The default `env` format is strict, one entry per line:

- blank lines and lines starting with `#` are skipped, and an `export ` prefix is allowed
- `KEY=value`, where the key matches `^[A-Z_][A-Z0-9_]*$`; an unquoted value is the
  rest of the line with surrounding spaces removed, and `#` inside it is part of the value
- `'...'` is literal; `"..."` accepts `\n`, `\r`, `\t`, `\"` and `\\`; a quoted value
  must close on the same line, followed only by spaces or a `# comment`
- empty values, repeated keys and `${VAR}` expansion are not supported

`--format json` takes one object whose values are non-empty strings. A key that
appears twice is refused, as in the `env` format; it is not resolved by keeping the
last value. One malformed entry refuses the whole input. The message gives only the line number, never the
line, and nothing is written.

`--secret` encrypts every imported value; without it the values are stored as plain
entries in the local layer. A plain import refuses to replace a key that the local
layer already stores as a secret, so repeat an import with the same flags it was first
run with. `--service` picks one scope for all entries (default
`global`). The output and `--json` result list the added, updated and unchanged keys,
never values.

Hydration is idempotent and all-or-nothing:

- An entry that already holds its value is left alone: a secret keeps its ciphertext
  and a plain number keeps its YAML type. When nothing changes, the file is not
  rewritten, so comments and formatting survive and Git shows no change.
- A changed value gets new ciphertext with a fresh IV.
- Local entries that are not in the input, other scopes, and removal markers for other
  keys are kept. A key in the input replaces that key's local entry, including a
  value you set by hand with `--local`.
- The whole new layer is written to a staging file and published by one rename, so an
  interrupted hydration leaves the previous layer, with every key at its old value.

Hydration refuses, without changing the layer, when:

- git tracks the target local layer
- the project is in a git checkout but git cannot say whether it tracks the local layer,
  for example after a `safe.directory` refusal, with a damaged index, or with git not
  installed (outside any git checkout, hydration proceeds)
- the local layer exists but is not a valid env file, for example invalid YAML, the
  wrong `version`, or a scope that is not a mapping; fix or remove it first
- a secret already in the local layer does not decrypt under the project env key, or no
  key is available (`.hack.secret.key` is used before `HACK_ENV_SECRET_KEY`, as when
  values are read)
- `--secret` is used, no `.hack.secret.key` exists, and `HACK_ENV_SECRET_KEY` is set
  (a new key file would replace that key for every layer)
- `--secret` is not used and an imported key is stored as a secret in the target scope;
  re-run with `--secret`, or remove the key with `hack env unset <key> --local` first
- another `hack env hydrate` for the same project is running, or an interrupted one left
  a stale lock (see below)
- the local layer changed between hydration's read and its rename, by a program that
  does not take the env file's write lock (for example an editor or Hack v4)
- hydration waited 10 seconds for the env file's write lock without getting it

Concurrent hydrations are serialized by `.hack/.internal/env-hydrate.lock`, which holds
the owner's process ID. A hydration that is killed (for example with SIGKILL) cannot
remove it; the next hydration then reports the stale lock and its path instead of taking
it over. Remove the file once no hydration is running. `hack env set --local` does not
take this lock, but hydration also holds the local file's write lock (see
[Concurrent writes to one env file](#concurrent-writes-to-one-env-file)), so a
concurrent `hack env set --local` waits for the hydration and both changes are kept.

Materialize a compatibility `.hack/.env`:

```bash
hack env materialize
hack env materialize --env qa
hack env materialize --env qa --service api
```

Run a host command with injected env:

```bash
hack host exec -- bun db:migrate
hack host exec --env qa --scope api -- bun db:migrate
hack host exec --env qa --scope api --target compose -- bun test
```

Cancelling `hack host exec` or `hack env exec` with SIGINT or SIGTERM forwards
the signal to the command. Commands run in an owned process group,
so cancellation also stops their descendants, escalating to SIGKILL after two
seconds if necessary. Hack returns 130 for SIGINT and 143 for SIGTERM. Interactive
commands use a supervisor in their own foreground group on the same terminal,
preserving stdin, separate output streams, and Ctrl-Z/foreground resume. Piped
stdin also retains the controlling terminal, so commands can open `/dev/tty`
for native authentication prompts.

Ctrl-Z gives the shell its original terminal settings. Run `fg` to resume
with the program's settings. When a job is cancelled, Hack restores the
shell's settings. A normal return preserves the program's changes and exit
status. Commands have no implicit time limit.

If the wrapper dies before confirming completion, the terminal group leader
tries to stop its own group. SIGKILL cannot be forwarded. A process that
started a separate session can outlive that group, so external supervisors
should manage the whole process tree when force-killing a wrapper.

When you want to inspect an injected value, avoid `hack host exec -- echo $VAR`. Your current
shell expands `$VAR` before Hack starts the child process, so the command often sees an empty
string.

Use one of these instead:

```bash
hack host exec -- printenv APPLE_TEAM_ID
hack host exec -- sh -lc 'printf "%s\n" "$APPLE_TEAM_ID"'
hack host exec --shell 'echo $APPLE_TEAM_ID'
```

Open a login shell at the project root with the selected environment.
Hack uses the caller's `SHELL` or falls back to `/bin/sh`. A project value
for `SHELL` changes the variable inside the session. The caller still
chooses the executable.

```bash
hack host shell
hack host shell --env qa --scope api
hack host shell --env qa --scope api --target compose
```

Example with an explicit host override:

```yaml
version: 1
environment: default
secretsprovider: project_key
values:
  global:
    DATABASE_URL:
      secure: v1:...
    REDISHOST: redis
  host:
    REDISHOST: "127.0.0.1"
```

## Sessions and env

Session flows can now carry env selection too.

Examples:

```bash
hack session start my-project --env qa --service api --detach
hack session exec my-project.env-qa.svc-api --env qa --service api "bun db:migrate"
```

When you pass `--env` or `--service`, Hack creates a stable scoped workspace name instead of reusing the plain default workspace. That prevents one shell from silently inheriting the wrong env selection.

## Secret key handling

Secret values in the YAML files are encrypted with the project key.
The [env and secrets threat model](security/env-secrets-threat-model.md) lists what
this protects against and the gaps that are still open.

### Keys and formats

A project is on one key, and the key's format decides the format of its secrets.

| Key text | Secrets | Layers with secrets |
| --- | --- | --- |
| `hack-env-key-v2:` followed by 43 base64url characters | `v2:` values, each bound to its layer file, scope and variable name | `version: 2` with an `id` |
| anything else (a legacy key) | `v1:` values, not bound to where they live | `version: 1` |

- The first key Hack creates for a project is a v2 key. `hack doctor` reports the
  format of the key in use.
- An existing project keeps its legacy key and its `v1:` values. Nothing converts
  them yet; a `hack env rotate` command that moves a project to a v2 key is
  planned.
- The two do not mix. A v2 key does not open `v1:` values and a legacy key does
  not open `v2:` values, so swapping one key for the other makes every secret
  fail with the same error as a wrong key.
- The v4 env migration still creates a legacy key, so a project it converts stays
  readable by the v4 CLIs of the people who share it.
- With a v2 key, each secret is encrypted under its own one-use key, derived with
  HKDF-SHA-512 from the project key and a fresh random salt. See the
  [env security decision](security/env-secrets.md).

Default behavior:

- generate `.hack.secret.key` the first time you add a secret
- add `.hack.secret.key` to `.gitignore`
- decrypt secrets from `.hack.secret.key` on the local machine
- linked git worktrees can reuse the primary checkout's `.hack.secret.key` when the worktree copy is missing

On another machine or in a fresh clone, the committed secrets are still encrypted
with the original key. Copy `.hack.secret.key` from a machine that has it, or set
`HACK_ENV_SECRET_KEY` to the same key. Do not run `hack env add --secret` there to
"generate" a key: a new key cannot decrypt the existing values. When a command needs
the key and finds none, its error says this instead of suggesting a new key.
`hack down` and `hack logs` use the key when they find one, and otherwise leave
encrypted values undecrypted, unless an encrypted global value could select the
Docker engine or Compose project (Docker connection variables, `COMPOSE_*`), or
the project's Compose files may use it (it appears in the Compose file or `.env`,
or in `docker compose config --variables`), or, for `down`, the project has
`down` lifecycle hooks.
`hack env add --secret` and `hack env set --secret` refuse, before writing anything,
when `HACK_ENV_SECRET_KEY` is set but no `.hack.secret.key` exists (a new key file
would be used instead of that key; pass `--key-env HACK_ENV_SECRET_KEY` to use the
environment's key for that run), and when a secret already in the layer does not
open under the key readers use (the layer would end up with mixed keys). Replacing
the one entry being set is allowed. `hack doctor`'s `secret integrity` check reports
a layer whose secrets do not all open under one key, naming the secrets that do not
open (never a value). To recover, read those values with the key that encrypted
them, remove each with `hack env unset` (which needs no key), then store it again
with `hack env set --secret`. A layer that exists but cannot be read or parsed, a
directory whose layers cannot be listed, or inherited layers that cannot be
resolved are reported as errors, never as success. In a linked worktree it also
checks the primary checkout's local layers that the worktree inherits. Legacy env
migration refuses the same way when `HACK_ENV_SECRET_KEY` is set but no
`.hack.secret.key` exists.

Linked worktree behavior:

- when a repo uses linked git worktrees, Hack prefers a shared key under the git common dir
- sibling worktrees can decrypt the same committed secrets without manually copying gitignored files
- if a checkout-local `.hack.secret.key` exists, it still wins for that checkout
- With a Compose file, `hack up` in a linked worktree uses the checked-out branch
  by default (`worktree.auto_branch`). For a native-format project on the native
  backend, pass `--branch <name>` to select a branch instance. Hack injects
  the selected instance's environment. Keep its key readable from each checkout.

Linked worktrees also read the primary checkout's eligible local YAML overrides
(`hack.env.local.yaml`, or its legacy-compatible local-default path, and the selected
`hack.env.<overlay>.local.yaml`). Resolution order is checkout tracked default and
overlay, primary local default and overlay, then checkout local default and overlay.
The resolved file list includes inherited paths. Primary tracked configuration,
legacy `.env`, runtime state and unrelated ignored files are not inherited.

Local values override inherited values. A YAML `null` entry explicitly removes a
value supplied by earlier layers; deleting the entry instead reveals the earlier
value again. `hack env unset KEY --local` in an inheriting linked worktree records
that removal without modifying the primary file. A later `set --local` replaces it.
Inheritance reads current files each time and never copies them into the worktree.
Invalid inherited files and redirected file paths fail explicitly.

Set `worktree.inherit_local: false` in the checkout's Hack config to disable local
file inheritance. CI (`CI=1` or `CI=true`) and slim/Codex execution mode disable it
automatically. This setting does not change the existing secret-key lookup order
below. Missing primary local files are optional; retained encrypted values still
require the selected checkout's valid decryption key.

Full read order for decrypting secrets (first match wins):

1. checkout-local `.hack.secret.key`
2. shared key under the git common dir
3. the primary checkout's key for a linked worktree or a nested project
4. `HACK_ENV_SECRET_KEY`

For example, a Compose project at `apps/site` checks the key in
`apps/site` first. If it needs a repository key, Hack checks the Git
common directory and then the root of the primary checkout. A nested
project reads only its own YAML layers.

For both Compose and native projects, `hack env` and `hack host` use the
selected checkout's Git index to interpret `apps/site/.hack/hack.env.local.yaml`.
If Git tracks it, the file is the named `local` overlay. Select it with
`--env local`. The default environment reads private overrides from
`hack.env.default.local.yaml` instead. If the file is untracked, it holds
private overrides for the default environment.

Native service compilation checks Git tracking only at a checkout root.
In a nested native project, include `environment: local` in a tracked
`hack.env.local.yaml` so the service compiler also treats it as a named
overlay.

When a Git hook runs `hack env list` or `hack env get`, Hack looks up the
key in the selected checkout. Git paths exported by the hook cannot
redirect the lookup to another repository. This also applies to a nested
Compose or native project. An explicit `--key-file` or `--key-env` still
takes precedence for reads, even if that source is unavailable.

When encrypting values, the CLI checks an explicit key against the one
a normal read would use. A conflicting key stops the edit before a write.
If a nested project needs to adopt the primary checkout's key, the
compatibility writer handles that step before encrypting the layer.
The encrypted-layer checks in `hack upgrade check` and `hack doctor` use the
selected checkout's key lookup, just like `hack env get`.

For `hack env exec`, `hack host exec` and their shell commands, a nested
native project reads its own environment layers and can use the repository
key. If another Git checkout takes over the project or the tracking status
of `hack.env.local.yaml` changes while a provider responds, Hack stops before
launching the child. It does not repeat the provider request.

Write-path guarantees in a linked worktree (first secret added from any checkout):

- an existing checkout-local key is reused as-is
- otherwise an existing shared key (git common dir) is reused
- otherwise the primary checkout's key is adopted by copying it to the shared location, so sibling checkouts converge on one key
- only then is a new key generated, and it is written to the shared location — never silently to the checkout
- concurrent first use from several checkouts converges on one key: when no key exists, creation runs under a cooperative lock at `<git common dir>/.hack.secret.key.lock`, and a key file is published only when complete, never empty or partial (Hack v4 writers do not take the lock; on a filesystem without hard links, such as ExFAT, an empty placeholder is visible for a moment before the complete key replaces it)
- if the shared location cannot be resolved (git unavailable) or written, Hack falls back to a checkout-local key and prints a loud divergence warning
- `hack doctor` flags divergent `.hack.secret.key` contents across checkouts with the exact paths

Key strength and exposure (`hack doctor` "env key" check):

`hack doctor` and `hack doctor --json` audit the checkout-local key, the shared key
under the git common dir and, in a linked worktree, the primary checkout's key. When
no key file exists, the check classifies `HACK_ENV_SECRET_KEY` instead. The check is
read-only. It never prints key bytes or absolute paths, and `--fix` does not act on it.
Each finding names a project-relative subject and the exact command to run from the
project root. `--json` adds an `envKey` object to the check with `status` and
`findings` (`code`, `status`, `subject`, `remedy`). The native runtime backend's
`hack doctor` runs the same check inside a project.

Nested public artifact directories are found with a bounded walk from the project
root: at most six levels deep, 4096 directories and 100,000 entries. It skips
`node_modules` and `.git`, does not follow symlinked directories, and reports a path
it cannot spell portably as `<unprintable-path>/.hack.secret.key`.

| Code | Status | Meaning |
| --- | --- | --- |
| `env-key-ok` | ok | key material is a regular, private, 256-bit-class file |
| `env-key-absent` | ok | no key file and no `HACK_ENV_SECRET_KEY` |
| `env-key-weak-permissions` | warn | group or others have access; suggests `chmod 600` |
| `env-key-wrong-owner` | warn | the file is not owned by the current user |
| `env-key-wrong-length` | warn | shorter than the 43-character base64url form of a 256-bit key, or empty |
| `env-key-low-entropy` | warn | long enough but repetitive (estimated under 128 bits) |
| `env-key-malformed-v2` | error | the text starts with `hack-env-key-v2:` but is not a complete v2 key; restore the key file |
| `env-key-unignored` | warn | the checkout-local key is not ignored by git, so `git status` offers it for commit (for example after `git init` in a directory whose root `.gitignore` entry was removed); suggests adding it to the root `.gitignore` |
| `env-key-symlink` | error | the key path is a symlink; Hack refuses symlinked keys |
| `env-key-not-regular` | error | the key path is a directory or another non-file entry |
| `env-key-unreadable` | error | unreadable, oversized or not UTF-8 |
| `env-key-tracked` | error | a file named `.hack.secret.key` is tracked by git at any depth |
| `env-key-public-path` | error | a key copy sits directly in `public/`, `static/`, `dist/`, `build/`, `out/`, `www/`, `_site/`, `.next/` or `.output/`, at the project root or in a nested package such as `apps/web/public/` |

The check also reports the key format: `v2`, `legacy`, or `legacy text` for any
other text. To see it for a healthy key, run `hack doctor --json` and read the
detail of the `env key` check. Plain `hack doctor` lists only the checks that
need attention, so it shows the format only next to a warning or an error.
The length and entropy codes apply to legacy keys only.
The format describes the text; it is not a measure of how random the key is.

For a legacy key, Hack derives the AES-256-GCM key by hashing the key text with
SHA-256, so key strength is the entropy of that text. Legacy generated keys are 32
random bytes in base64url. A v2 key is 32 random bytes behind the `hack-env-key-v2:`
prefix and is used only to derive one-use keys.
For a weak, tracked or published key, rotation is required. Preserve a private,
recoverable copy of the old key and encrypted inputs before changing either.
Recover each selected secret with the old key, then re-add it with the new key
using the hidden prompt or `--value-stdin`; never put secret values in arguments.
Individual atomic writes do not make this sequence a crash-safe rotation transaction.
See the [env security decision and rotation gates](security/env-secrets.md).

CI and managed container fallback:

- if `.hack.secret.key` is missing, Hack falls back to `HACK_ENV_SECRET_KEY`

That makes this model usable in CI and portable container images without committing the key file.

Choose a v5 preview image from Docker Hub. Until v5 ships, `:latest` still selects v4.

- `hackdance/hack:next` includes the CLI, Docker CLI and Compose v2. Supply a Docker Engine separately.
- `hackdance/hack:next-slim` provides env and host commands without Docker.
- If you have package access, add `ghcr.io/hack-dance/hack/features/hack:1` to an existing dev container. If the pull is denied, use the [dev container setup scripts](https://github.com/hack-dance/hack/tree/next/examples/cloud/dev-containers/.devcontainer).

Inject `HACK_ENV_SECRET_KEY` from the runtime or secret manager instead of copying
`.hack.secret.key` into the image.

## Legacy repos and migration

Older repos may still have:

- `.hack/hack.env.json`
- `.hack/.env`
- `.hack/.env.<overlay>`
- configured secret backends via `hack env backend`

**Before migration, preserve a private readable copy of the original project
key and env files outside the working tree.** Cleanup refuses to remove current
project/shared keys, config and YAML inputs, including filesystem aliases. It does not recover keys already removed. Keep the old encrypted
files until their original key is recovered; creating a replacement key is not
recovery.

Hack still detects and reads that legacy format. Preview the migration first:

```bash
hack env migrate --json
hack env migrate --apply --accept-tracked-env-changes
```

Preview is read-only and lists file actions and key names, never values. Apply
creates a private snapshot outside the working tree and records idempotent steps
in a journal. Re-run it after interruption; a finished migration is a no-op.
`doctor --migrate-env-config` still applies migration; its existing hygiene
repairs can run before the migration snapshot and are reported separately.
Use `hack env migrate` to preview, apply or roll back the migration itself.
Both backends use the
same file migration; Compose users need no native runtime, and neither preview
nor apply needs Docker or a daemon.

The migration writes tracked `hack.env.default.yaml` and overlay YAML layers,
private `hack.env.local.yaml` and overlay local layers for plain values, and a
private project key when required. Tracked layers receive secret-backed
ciphertext, never legacy plaintext. It can also repair Compose `env_file`
references and old config keys. A tracked edit always requires consent;
`--accept-tracked-env-changes` keeps its meaning and never bypasses safety checks.
Without a prompt, doctor refuses tracked edits before its fix steps write.

**Migration keeps all legacy files.** Cleanup is a separate later action:

```bash
hack up
hack env migrate --cleanup --json
hack env migrate --cleanup --apply --accept-tracked-env-changes
```

Cleanup requires a successful complete-project run on the current layers, an
intact snapshot, fresh delivery of every migrated value and the live-input guard.
Current env keys, config and YAML files are never cleanup targets, including
filesystem aliases. Use `--rollback-manifest <path>` to restore the snapshot;
later edits are refused. See the [versioned preview and recovery
contract](reference/env-migration.md) for the JSON shape, journal boundaries and
partial-cleanup recovery.
Rollback also restores original file modes, including modes Doctor may have
tightened since migration. Its result warns to run `hack doctor --fix --path
<project>` after recovery to review those permissions.

Commands that need env values, such as `hack env exec`, can also migrate a
project that has `hack.env.json` and no env layers. These implicit migrations
report moved key names, retain every legacy copy and keep Compose `env_file`
references. They never delete a tracked file or silently edit tracked config.
Use the explicit preview/apply command when a shared config repair needs consent.
After an implicit migration, explicit preview and Doctor can still offer the
deferred Compose repair. That later phase keeps existing layers and legacy
files, rechecks delivery and snapshot coverage, and requires consent for tracked
edits. It invalidates an earlier project run, so start the complete project
again before cleanup.
If retained legacy inputs have drifted, Doctor reports the deferred repair as
unavailable and skips it, keeping current layers and legacy files. Explicit
`env migrate --apply` still refuses that unverified repair.

A repo that has no `.hack/hack.env.json` is migrated as well. Its values live only in
`.hack/.env` and `.hack/.env.<overlay>`, which are gitignored and may hold passwords or
API keys, so the migration keeps them out of tracked files: each `.hack/.env` entry
becomes a plaintext global value in the gitignored machine-local layer
`hack.env.local.yaml`, and each overlay entry that differs from `.hack/.env` becomes a
global value in `hack.env.<overlay>.local.yaml`. These machine-local layers are created
as private (mode 0600) files and never replace an existing entry. The tracked `hack.env.default.yaml`, and
`hack.env.<overlay>.yaml` for each migrated overlay, are written with no values, so the
repo switches to env layers. Teammates do not receive these values through git; share
the ones they need with `hack env set` (plain settings) or `hack env set --secret`
(encrypted) after the migration.

A repo with no legacy env file gets only an empty `hack.env.default.yaml`.

Once this is committed, a teammate's own `.hack/.env` and overlays may stop reaching services,
because their checkout now uses env layers. Hack compares those files with what the layers
deliver. For any value the layers don't deliver, `hack up` warns and doctor reports it. For a
value in `.hack/.env`, `hack env materialize` also refuses, so the file isn't replaced; it doesn't
write overlay files, so an overlay value doesn't stop it. They preview with
`hack env migrate --json` and apply with `hack env migrate --apply` to move those values to their own local layers, adding to a
local layer that already exists and making it private (mode 0600). A value equal to what the
layers deliver isn't copied, so later team changes still reach them. A key the local layer sets
differently refuses (`E_PATH_CONFLICT`), and so does a local layer that can't be read as an env
layer (`E_CONFIG_INVALID`), which is left as it is. Adding to a layer drops its YAML comments. Messages name valid keys, count malformed entries and name unreadable files,
and never show a value. This comparison skips a `.hack/.env` with a valid materialization state.
A migration that runs for another reason, such as an overlay value, also checks that file's text,
as described below. With nothing else to migrate, doctor reports that the project already uses env
layers without checking the text, and a later `hack env materialize` replaces the file. Tell
teammates when you commit the migration.

Migrated values are global, so a service added later receives them too, and so do host lifecycle
hooks. A migrated value also takes precedence over the same variable exported in your shell,
including for Compose interpolation.

This migration refuses, with a one-line `E_*` error, writes nothing and keeps the legacy
files, when:

- a key does not match `^[A-Z_][A-Z0-9_]*$`, for example a lowercase name or a line
  that starts with `export ` (`E_CONFIG_INVALID`). The error counts the keys per file but
  does not show them, because a malformed line may hold a value. Rename or remove them;
- a legacy file is named `.hack/.env.default`, `.hack/.env.local` or
  `.hack/.env.<name>.local`, whose layer would be the default or a machine-local layer
  rather than an overlay (`E_CONFIG_INVALID`). Rename or remove it;
- a legacy `.hack/.env.<name>` file has a name that is not an overlay name (lowercase
  letters, digits and single dashes), such as `.env.staging.old` or `.env.Prod`
  (`E_CONFIG_INVALID`). The error names such files. Rename or remove them; a renamed
  overlay is then selected by its new name (`--env <new-name>`). Template and
  backup copies (`.env.example`, `.env.sample`, `.env.template`, `.env.dist`, `.env.bak`,
  `.env.backup`, `.env.old`, `.env.orig`) are not overlays: they are neither migrated
  nor offered for cleanup;
- Compose `env_file` uses one of those template or backup copies (`E_CONFIG_INVALID`), so
  its values would be lost. Rename the file to an overlay name or move it out of `.hack`,
  and update `env_file` to match;
- Compose `env_file` uses an overlay such as `.env.staging` that holds values of its own
  and is not `env.defaultOverlay` (`E_CONFIG_INVALID`). Compose loads that file on every
  launch, but after the migration a launch without `--env` would not select the overlay,
  so the service would lose those values. Set `env.defaultOverlay` to it, or remove the
  `env_file` entry and select the overlay with `--env`;
- an entry named like an env layer (`.hack/hack.env.*.yaml`) is a dangling symlink, a
  directory or another non-file (`E_PATH_CONFLICT`). With a symlinked layer inside the project,
  or with nothing to move, `hack doctor` reports that the repo already uses env layers and
  migrates nothing, and it never writes through the link. It can still remove `.hack/.env*`
  entries from `env_file` in the Compose file, and a service then stops receiving a value only
  that file set, so move such values first with `hack env set --local`. A `.hack` or a layer
  linked outside the project is refused with a closed error, and the link and outside files
  stay as they are;
- outside a git checkout, `hack.env.local.yaml` sets `environment: local`, so it serves as the
  `local` overlay and base values written there wouldn't reach the default env
  (`E_CONFIG_INVALID`). If it's meant to be your machine-local layer, set its `environment` to
  `default`, then retry;
- git tracks a machine-local layer it would write, or, in a git checkout, git cannot
  report whether it does (`E_PATH_CONFLICT`);
- in a git checkout, git does not ignore a machine-local layer it would write, for
  example because `.hack/.gitignore` is read-only and lacks Hack's managed block
  (`E_PATH_CONFLICT`). Make `.hack/.gitignore` writable, or ignore the path, and retry;
- a migrated value would replace a service or host value in an env layer, in the base or in
  an overlay, including an overlay a linked worktree inherits from its primary checkout
  (`E_CONFIG_INVALID`). A machine-local global value outranks a service or host value in an
  earlier layer, so that target would silently switch. The error names the keys, targets and
  envs, never values. Remove the key from the legacy file, or change that value in its layer;
- a key the legacy files set is also set in a Compose service's own `environment`
  (`E_CONFIG_INVALID`). Compose ranks `environment` above `env_file`, but migrated values
  become global layer values that Hack applies after `environment`, so the service would
  switch to the `.env` value. This includes an entry that only refers to its own key
  (`PORT: ${PORT}`), whose result can differ when an overlay or the shell sets the key. The error names the keys and services, never values.
  Remove the key from the legacy `.env` file or overlay that sets it, or from that service's `environment`, then retry;
- a service does not list a legacy file with values to migrate in `env_file` (`E_CONFIG_INVALID`).
  Migrated values are global and reach every service, including third-party images, so that
  service would receive values it never had. This includes a file no service lists, whose values
  today reach only Compose interpolation. Listing the file for each service is how you accept
  that. Otherwise, move those values out of the file and set them with
  `hack env set --service` after migrating, or keep them in your shell. Values Compose interpolates
  need the shell or a listed file, because service values do not reach interpolation. The error
  names files, services and keys, never values;
- Compose uses a top-level `include`, a service `extends`, a `!reset` or `!override` tag, a
  variable or a `~` in an `env_file` path, a file listed twice in one `env_file`, or a `format`
  on an `env_file` entry (`E_CONFIG_INVALID`), so the migration cannot tell which values services
  receive. Write those `env_file` entries directly in the Compose file, each file once, with a
  plain path and no `format`;
- a key the legacy files set is also set in another file a Compose service uses as
  `env_file` (`E_CONFIG_INVALID`), including as `export KEY=value`, `KEY: value`, a bare `KEY`
  or after a closing quote (`A='x' KEY=value`), for the same reason: that file stays in Compose, but the
  migrated value would override it. The check does not look at the order of the entries,
  or expand variables in an `env_file` path. Remove the key from one of the files, then retry;
- a legacy entry is one Compose reads differently from Hack (`E_CONFIG_INVALID`): an unquoted
  inline comment (`PORT=3000 # dev`), a `$` outside single quotes, a `\` in a quoted value (such
  as `\n` in a PEM key), text after a closing quote (`A='x' B=2`), or a line without `=` (`A: 1`,
  or a bare `A`). The value would change or be lost. The error counts entries per file and never
  shows them. Write each value on its own line, in single quotes, with real line breaks and no
  backslashes, or remove the line;
- a service lists legacy files in an order that gives a key a different value from the migrated
  layers (`E_CONFIG_INVALID`), such as `env_file: [.env.staging, .env]` with `.env.staging` as the
  default overlay. Compose lets the last file win, but the default overlay always wins over
  `.hack/.env` in env layers. List `.env` first, or make the files agree;
- the default overlay sets a key differently from `.hack/.env`, and Compose reads that key: its
  name appears anywhere in the Compose file or another `env_file` (`${KEY}`, a bare `build.args`
  entry, a secret's `environment:`), or it is a `COMPOSE_*` setting (`E_CONFIG_INVALID`). Compose
  takes it from `.hack/.env` today, but the overlay value would apply after the migration. Make
  the two files agree or stop using the key in Compose;
- a migrated `.hack/.env` value would replace what an overlay's layers deliver for a key its legacy
  overlay file doesn't set (`E_CONFIG_INVALID`), because a local base outranks tracked and inherited
  overlay layers. Remove the key from `.hack/.env`, or set the value you want in that legacy overlay
  file, creating it if needed; the Compose `env_file` checks above then apply to that file;
- env layers include a symlink while legacy values remain undelivered (`E_PATH_CONFLICT`).
  Replace linked layers with regular files containing the intended layer content, then retry
  `hack env migrate --apply`. The migration does not write through a linked layer;
- `.hack/.env` has a state file, env layers exist, and its text isn't what `hack env materialize`
  would write (`E_PATH_CONFLICT`). The file is out of date or was edited by hand, and Hack can't
  tell which. If it's generated, move any value of your own with `hack env set --local`, then run
  `hack env materialize`, which replaces it. If it's your own file, delete `.hack/.env.state.json`
  so it's read as a legacy file, but not for generated output, whose values would then migrate as
  your own. When the text does match, the migration doesn't read the file or offer it for cleanup;
- `.hack/.env` has a state entry that can't be read or parsed, such as a dangling link, and env
  layers exist (`E_PATH_CONFLICT`). If `.env` is your own file, delete `.hack/.env.state.json`. If
  it's generated output you don't need, delete both, then run `hack env materialize`;
- a legacy file sets a key that Docker, its build tools or the process read from their
  environment (`E_CONFIG_INVALID`): `DOCKER_*`, `BUILDKIT_*`, `BUILDX_*`, a proxy setting,
  `SOURCE_DATE_EPOCH`, `HOME` or `PATH`. After the migration it would reach the Docker client too.
  Remove it from the legacy file, and set it in your shell or for one service with
  `hack env set --service --local` after migrating;
- the Compose file is not a single YAML document this check can read, such as several `---`
  documents (`E_CONFIG_INVALID`). Merge it into one document;
- `.hack/.env` or a legacy overlay is a symlink to a file outside `.hack`
  (`E_PATH_CONFLICT`), so its values would be copied from elsewhere into this project's
  layers. Replace the link with a regular file in `.hack`, or remove it;
- the Compose file exists but cannot be read (`E_PERMISSION`), so the migration can't tell which
  values services receive. Make it a readable regular file, then retry;
- an env layer can't be read or resolved (`E_CONFIG_INVALID`), for example it doesn't parse or its
  project env key is missing, including a layer for an overlay you don't use, so the migration
  can't tell which values the layers already deliver. The error names the file or gives the
  `hack env list` command that shows the problem. Fix it, then retry;
- a legacy `.hack/.env` or overlay file exists but cannot be read, for example mode 000
  or a dangling symlink (`E_PERMISSION`), so its values would be lost. A symlinked overlay
  that resolves to a readable file inside `.hack` is migrated like a regular one; cleanup
  removes only the link, never its target.

A refused migration keeps the legacy source files. Earlier layer merges or ignore-rule
updates may remain, and removing newly created layers after a failure can itself fail.
Check the layers and ignore rules before retrying; migration compares the values again.

With `hack.env.json`, the migration refuses (`E_CONFIG_INVALID`) when a `plain_env` value comes only
from your shell, because it would otherwise be saved to a plaintext file you didn't ask for. This applies to commands
that migrate implicitly, such as `hack env exec`. Simply skipping the value isn't enough, because
env layers don't read the contract, so services would stop receiving it. The error names the key and
never the value, and gives the commands for the scope the contract declares:

1. Run one command without the variable, so the migration runs: `env -u KEY hack env exec -- true`.
   Add a `-u` for each key it names.
2. Set it for the declared scope: `hack env set KEY --service <name> --local --value-stdin`, or
   without `--service` for a key the contract doesn't scope. `--local` alone delivers it to every
   service, so keep `--service` for a scoped key.
3. If an overlay file also sets the key, the migration moves that value to the overlay's
   machine-local layer, which outranks the local base, so the overlay keeps it. To change it:
   `hack env set KEY --env <overlay> --local --value-stdin`, with `--service` as above.
   The error prints a command only for a name the CLI accepts. It names an overlay file `--env`
   can't select, such as `.env.My_Staging` or `.env.default`, or a service `--service` can't. Fix
   those before step 1, because env layers don't read the contract once the project migrates.
4. Keep it exported if Compose interpolation, or a host command run without that service's scope,
   reads a key you set with `--service`, because a service value doesn't reach them. A value set
   without `--service` does reach them, and overrides your shell.

The refusal comes before Hack provisions any secret-store key. If plaintext values are mirrored to a
secret backend whose key isn't available, Hack can't tell whether a key your shell sets is also in
the backend, so it refuses that key the same way. Make the backend's key available and retry. If the
backend has nothing stored yet and `HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK` isn't set, you can run
these steps instead, and the migration creates its key; set the key only if the backend doesn't hold
it. Any other backend failure, such as a corrupt store, stops the migration with that error.

With `hack.env.json`, the migration also refuses (`E_CONFIG_INVALID`), writing no env layer, an
overlay named `default`, `local` or `<name>.local`, in any case, that sets a value of its own, because
it would replace the base layer or write a machine-local file, and a contract service that isn't a
valid env scope when a value would be written for it, because no read could parse that layer. A
legacy `.env.default` or `.env.local` refuses even when it sets no value of its own, and so does a
different-case spelling of either, through the destination check. A
secret backend's key may already have been created by then. The migration also refuses, writing nothing
itself, a `hack.env.json` it can't open or read as a contract, and it doesn't quote the file. Earlier
`hack doctor` steps, such as creating `.hack/.gitignore`, can still have run.

With `hack.env.json`, the migration discovers only regular `.hack/.env.<overlay>` files, so a
symlinked overlay is not migrated. It refuses (`E_PATH_CONFLICT`) when `.hack/.env` or a
configured default overlay is a symlink, wherever it points, because another file's values,
such as a machine-local `.env.local`, would otherwise be copied into this project's env layers.

Without `hack.env.json`, nothing lists values kept in a secret backend, so none are
migrated: set them again with `hack env set --secret` after the migration. In that case `.hack/hack.config.json`, and
any secret backend it configures, is left unchanged. The migration changes project files
only, so it runs even when Docker is not reachable; the other `--migrate-env-config`
repairs still need Docker. As with any migration, `hack doctor` then offers to remove the
legacy `.hack/.env*` files that Compose no longer references (a non-interactive run
accepts for untracked files, and for git-tracked ones only with `--accept-tracked-env-changes`).
An untracked legacy store key joins its tracked store's confirmation batch, so
declining tracked cleanup keeps both files and the store remains readable.
Files Compose still names as `env_file` are offered only when the Compose repair
removed those references. Without `hack.env.json`, a legacy file that git tracks, or one
whose status git cannot report in a git checkout, is never offered, because the migrated
values now live only in this machine's local layers.

Doctor offers legacy dotenv files for cleanup only when every parsed entry was
delivered to an env layer. Files containing undeclared or undelivered entries stay
on disk; the cleanup report lists their key names and omits their values. This
also applies to untracked overlays such as `.env.bak` and `.env.example`.
Doctor also keeps `.hack/.env` when the contract scopes a key in it to services
(`services: [...]`) and the Compose file or another `env_file` it lists names that key,
for example in `${KEY}`. Compose reads `.hack/.env` for interpolation on its own, and
service values don't reach interpolation, so removing the file would drop that value.
To remove the file, set the key without `--service` or export it in your shell.
Migration refuses a legacy `.env.default` overlay before writing env layers,
because it would overwrite the base `hack.env.default.yaml` layer. Rename that
legacy overlay and update its project references before retrying.
It also refuses `.env.local`, whose tracked overlay path would collide with the
machine-local base layer. Rename that legacy overlay before migration.
All tracked and effective local destinations are checked for collisions before any
writes, including compatibility paths. For example, `.env.staging` together with
`.env.staging.local` is refused because both would write `hack.env.staging.local.yaml`.
Collision checks include case-only aliases for checkouts with case-insensitive filenames.
With `hack.env.json`, the migration refuses (`E_PERMISSION`) before it writes any env layer
when `.hack/.env`, a legacy overlay or the configured default overlay exists but can't be
read, for example mode 000, because reading it as empty would migrate it without its values.
A missing file still counts as empty. If a legacy dotenv file becomes unreadable after the
layers were written, cleanup still refuses and leaves legacy artifacts in place; check read
access and preserve the remaining entries before cleaning up manually.

With `hack.env.json`, the migration also refuses (`E_CONFIG_INVALID`), writing no env layer,
when Compose `env_file` loads a legacy overlay that isn't `env.defaultOverlay` and that sets a
contract key differently from `.hack/.env`, or when the `env_file` order gives a contract key a
different value from the layers, where the default overlay wins over `.hack/.env`. After the
migration Hack delivers the layers a launch without `--env` selects, and they outrank
`env_file`, so the service would switch values. `hack doctor --migrate-env-config` compares
every key in those files, not only the contract's, because its Compose repair then removes the
`env_file` entries. Set `env.defaultOverlay` to that overlay, list `.env` first, or make the
files agree, then retry. The error names files, services and keys, never values.

With `hack.env.json` and an `encrypted_file` (or `cloud` shim) secret backend, the migration
lists the store's entries read-only before it writes anything, without creating key material.
An overlay that exists only in the store, such as a value from
`hack env set KEY --secret --env staging` with no `.hack/.env.staging`, is migrated like an
overlay file. A stored overlay whose name can't be an env layer name refuses
(`E_CONFIG_INVALID`). The separate cleanup preview lists a configured store inside the project only
when the env layers now deliver every entry it holds for this project and it holds none for
another; otherwise the store is kept. A store it can't list (its key isn't available, it can't be read, or the backend is
the keychain) is kept too. A store key file inside the project is offered only when no store
that needs it stays behind. Project env keys (including the shared Git key), current
YAML layers and project config files are never legacy cleanup targets, even when
an old backend configuration names the same file. Cleanup refuses a request that
includes one, because migrated values may still depend on it. Migration keeps every
legacy file and its store pointer in
`hack.config.json` (`controlPlane.secrets.encryptedFile` and `backend: encrypted_file`) on
every route, including implicit ones such as `hack env add`, so entries it still holds stay
readable through the secret store without hand edits. After a successful full-project
`hack up`, preview cleanup with `hack env migrate --cleanup --json` and request it
with `--cleanup --apply`, adding `--accept-tracked-env-changes` for tracked edits.
The pointer is dropped only after that explicit cleanup removes the store. If a
later removal or receipt fails, cleanup still attempts pointer repair and reports
every confirmed removal. If the config cannot be updated, its error also warns
about the pointer. Restore the snapshot before retrying an incomplete cleanup.
If the store remains, its pointer stays
in place. A `cloud`
backend reads the same pointer, so it always keeps it, and its store and key file are never
offered for cleanup. The keychain backend can't list its entries, so with it an overlay
that has no legacy file and isn't the default overlay isn't found; its keychain items are left
as they are, so set those values again with `hack env set --secret --env <name>`.

`hack doctor` also warns when a repo still depends on the old format. Its `env mode`
check reports an error, not the legacy format, when a `.hack/hack.env.*.yaml` entry is a
dangling symlink or another non-file.
Its `secret integrity` check also fails when an env layer cannot be read or
parsed, or its encrypted entries cannot be opened with the available original
key. Correct the reported layer or recover that key before retrying runtime
commands. A hidden value in `env list` is not proof that it decrypts successfully;
metadata-only inspection does not replace this check.
For modern env repos, `hack doctor` also warns when materialized compatibility output in
`.hack/.env` or `.hack/.env.state.json` is stale and points to `hack env materialize`.

The legacy `.hack/.env` holds one value per key, with no per-service values. In a legacy
project, `hack env set` and `hack env unset` change only that global value, so they refuse
`--service <service>` with a usage error instead of ignoring it (an invalid scope is refused
the same way in both formats). `--service global`, or no `--service`, still works. Migrate to
env layers first. Preview with `hack env migrate --json`, then use
`hack env migrate --apply`, which also converts projects with only `.hack/.env`.
Then set or unset the service-scoped value.

Hack reads the legacy `.hack/.env` only for variables that the legacy contract
(`hack.env.json`) declares. In a project with no env layers, `hack env set KEY value` for a
variable the contract does not declare (or with no contract at all) still writes
`.hack/.env`, and then warns that Hack will not read it: `hack env get`, `hack env explain`,
`hack env exec` and the env Hack gives to services leave the value out. The same warning
follows `hack env set --secret` for an undeclared variable. Compose may still use the file
itself, when the Compose file substitutes `${KEY}` from it or a service lists it under
`env_file`. Hack manages and delivers values that live in env layers;
`hack env migrate --json` shows whether the project can be moved to them. That migration
refuses when it would change what a service receives, for example when a service does not
list `.env` in `env_file`.

In a terminal, `hack env unset KEY` asks before removing a legacy value. Check the
file and environment in the prompt. Answer **No** or press Ctrl-C to keep the entry.
Pressing Enter accepts removal. `--no-interactive` accepts the same default.

In a linked checkout, a legacy edit targets that checkout's `.hack/.env` or the
overlay selected by `--env`. A local YAML layer inherited from the primary checkout
selects the YAML commands instead. If a layer appears while the Rust writer waits
for input, it stops. Inspect the checkout before repeating the command.

With `HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1` and the keychain as the secret store, a
legacy `hack env unset KEY` still removes the key from `.hack/.env` and reports that the
secret store was not checked. When Hack reads that variable from the keychain in this
project (the contract declares it as a secret, or declares it at all while plaintext is
mirrored to the backend), the command exits 1, because the value may still be there.

Values migrated from `.hack/.env` live in the machine-local layer, and a later layer wins
over a more specific scope in an earlier one. So to override a migrated key for one service,
add `--local`: `hack env set KEY --service api --local`. Without it the new value goes to the
tracked default layer, where the migrated global value in `hack.env.local.yaml` still wins
and the command has no effect on the runtime value.

`hack env set` and `hack env unset` choose between the env layers and the legacy file by
looking for `.hack/hack.env.*.yaml` entries, `hack.env.default.yaml` included. A regular
file, or a symlink inside the project to one, counts as an env layer. An entry linked outside
the project is refused with a closed error. Any other entry with a layer name, such
as a dangling symlink or a directory, is refused with `E_PATH_CONFLICT`. Nothing is
written either way, and neither silently selects the legacy `.hack/.env`. Replace or remove the entry,
then retry. Reads refuse the same way: `hack env list`, `hack env explain` and runtime
env injection stop with `E_PATH_CONFLICT` on a selected layer entry that is not a regular
file (such as a dangling `hack.env.default.yaml`), and with a closed one-line error on one
that cannot be read, instead of falling back to the legacy file.

## Compatibility notes

The modern YAML env model is the canonical repo format today.

Some older surfaces are still compatibility-oriented:

- `hack env backend ...` remains relevant for legacy repos and older secret-store configurations.
  The `encrypted_file` store (also used by the `cloud` shim) is replaced atomically
  with mode `0600`, and set/delete hold an in-process queue plus a cooperative
  `<store>.lock` so concurrent writers, including separate processes, do not lose
  updates. A store path that is a symlink or not a regular file is refused for reads
  and writes, and a store that exists but cannot be read is never treated as empty,
  so a write never replaces it. The key file is read without following a link and is
  refused when other users can read or write it (use mode `0600`) or when git tracks
  it. Inside a git work tree whose git cannot answer (it fails, is missing, or takes
  more than 5 s), the key is refused too, rather than guessed untracked. Whether the
  key is in a work tree is decided from its real directory (symlinks resolved, as
  git does); outside any repository git is not run. A key file Hack wrote has always been `0600`, so this refuses only key files
  made or changed by hand, and the error gives the `chmod`. Explicit key
  provisioning (`--provision-key`) with `HACK_SECRETS_FILE_KEY` set never replaces
  a different existing key, or one it cannot read: a key path can serve more than
  one store (the default one is shared), and a key that does not open one store
  may be the only key for another. Changing a key is a rotation, which re-encrypts;
  move a key file aside yourself (keeping a copy) only once no store needs it.
  With no key file, it writes the key only when the configured store is absent or
  empty, or opens under that key; a store it cannot read, or a symlinked one, is
  refused, since a new key file could shadow the key that opens it. Every key
  writer (explicit provisioning, keychain persistence and the first-use key)
  holds the key file's own `<key>.lock`, and each write checks the file again just
  before it lands, so a concurrent writer's key is kept, never overwritten. The
  process-wide key cache holds only keychain material, so one store's key file never
  stands in for another store's key. `hack doctor` reports an unreadable or refused
  store, a missing or refused store key, and a key that does not open the store.
  A store whose key is missing or wrong is an error only in a project that reads
  it (its legacy env contract declares a store-backed value, or plaintext is kept
  in the backend), and a warning elsewhere. The finding names the registered
  projects that read the store, and offers two ways forward: restore the key, or
  run `hack secrets retire-store`. That command moves the store into a new
  directory `<store>.retired-<UTC time>/` beside it, deletes and prints nothing, and says
  how to move it back. It needs `--yes` without a terminal. It refuses a store that
  another registered project's key still opens, and, unless `--allow-unchecked` is
  passed, a store some registered projects could not be checked for. Because
  `HACK_SECRETS_FILE_KEY` overrides key files and may be set in another shell for a
  project that selects the store, the command cannot rule it out and also needs
  `--allow-unchecked` as confirmation that none does. Doctor then lists
  retired files as information. Explicit key
  provisioning also uses an atomic mode-`0600` replacement and refuses symlinked
  key paths or immediate parent directories. A key generated on first use is
  published only when no key file exists, so concurrent first users adopt the key
  published first instead of replacing it under a store already encrypted with
  it. This protects individual key writes;
  it does not make key replacement and store re-encryption a crash-safe rotation
  transaction. Keep the previous key until recovery has been verified. The v1 store
  envelope and legacy `v1:` values authenticate no associated data: they are not
  bound to a path, project or variable name beyond the scoped key inside the
  encrypted store plaintext. Project env values written under a v2 key are bound
  to their layer file, scope and variable name (see
  [Keys and formats](#keys-and-formats))
- the daemon env GET response identifies the format. For YAML projects it returns names, scopes, encryption flags and availability without decrypting or presenting legacy state. Legacy projects keep the dotenv-shaped metadata response. Legacy set/unset mutations refuse YAML projects until those endpoints use canonical YAML mutation helpers; use the CLI instead.
- legacy daemon unset reports HTTP 500 with `secret_delete_unconfirmed` and `secretDeleted: null` if backend deletion throws, including an unknown outcome. It preserves `dotenvChanged` for the completed dotenv update; this operation is not atomic across both stores. A failure does not confirm that a backend value is absent.

If you are writing new docs or new project setup flows, document the YAML overlay model first and treat `.hack/hack.env.json` as legacy migration context.

## Recommended project policy

- Commit `.hack/hack.env.default.yaml`
- Commit `.hack/hack.env.<overlay>.yaml` when the overlay is team-shared
- Never commit `.hack.secret.key`
- Prefer `hack env add` over hand-editing encrypted values
- Enter secrets with `--value-stdin` or the hidden prompt, never as command arguments
- Prefer direct runtime injection over materializing `.hack/.env`
- Use `hack host exec` or env-aware sessions for host-side scripts like migrations, generators, and admin tasks

## Related docs

- [Initialize a project](guides/init-project.md)
- [Sessions](sessions.md)
- [CLI reference](cli.md)
- [Env and secrets threat model](security/env-secrets-threat-model.md): assets, trust boundaries, current mitigations and open gaps
- [Env secret security decision and rotation gates](security/env-secrets.md)


### Host command lifetime and diagnostics

`hack host exec` and `hack env exec` record payload-free execution metadata under
`$HACK_HOME/host-commands` (normally `~/.hack/host-commands`). Records contain the
executable basename, project, process identities, owned process group, intended
lifetime, elapsed time, exit/cancellation/timeout outcome, and final child CPU/RSS
accounting. Arguments, shell strings, environment values and command output are
not recorded. Later executions expire records seven days after completion or
after Hack first confirmed the interruption. A diagnostic storage failure
warns on stderr and preserves command execution and exit status.

```sh
hack host exec --timeout 60 -- bun scripts/check.ts </dev/null
hack env exec --timeout 30 -- bun scripts/probe.ts </dev/null
hack host exec --lifetime persistent -- bun run dev
hack host ps --json
hack host ps --project my-project
```

`--timeout` is a positive number of seconds. It sends SIGTERM to the owned process
group, escalates after two seconds, and returns 124. It currently requires
non-TTY stdin; piping input or redirecting from `/dev/null` preserves a safe group
boundary without changing interactive terminal job control. There is no default
timeout. `--lifetime persistent` declares intent and does not detach or create a
mux session; it cannot be combined with a timeout. Persistent commands still
respond to explicit cancellation. Use lifecycle processes or `hack session` for
managed persistent workspaces.

For a command without a terminal, Hack starts a separate process group.
An interrupt or termination request goes to that group. A second request
forces the group to stop. If the leader exits during cancellation, Hack
also signals the remaining group members before collecting its exit status.
A slow diagnostics read cannot keep the command timeout active after exit.

`hack host ps` also inspects existing lifecycle sessions using their stored mux
ownership evidence. It never stops a process. When a process listing confirms
that both the wrapper and its child are gone, Hack updates a saved running
record to `interrupted` and freezes its elapsed time. If a process listing is
unavailable, the record stays unchanged. Missing measurements for a PID
leave its identity uncertain without discarding other rows. A PID must match its recorded start
time before Hack attributes live metrics to it. Lifecycle definition freshness
is not revalidated by this resource snapshot. Commands started before tracking was
available cannot be retroactively assigned ownership.

Live CPU time is the cumulative CPU of currently observed tree/group members;
short-lived descendants already gone are not included. Final CPU comes from the
OS-reaped child resource usage and is a separate accounting source. RSS sums may
count shared memory more than once. Missing observations are null, not zero.
SIGKILL cannot be intercepted: interrupted records may lack a completion result,
and group members without a surviving identity are explicitly unverified.

See [runtime performance diagnostics](performance.md) for project-listing timings,
container details, watcher measurements and read-only cleanup previews.

### Disabling native keychain access

`HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1` disables native keychain reads, writes,
and deletes, including `hack secrets`, project keychain stores, and macOS node
auth tokens. All three operations throw an explicit disabled error.
Encrypted-file stores still accept a configured key file or `HACK_SECRETS_FILE_KEY`,
and can generate a new key file when no encrypted store exists.

`bun test` loads `tests/preload.ts`, which sets this flag and replaces `Bun.secrets`
with an in-memory backend. Tests that exercise keychain behavior can temporarily
clear the flag; the preload still prevents native keychain access. Child CLI
processes inherit the flag, so tests must pass it through when supplying a custom
process environment. The in-memory backend is cleared after each test.

## Sign-in prerequisites for Compose projects

Declare sign-in requirements in `.hack/hack.config.json`. A remote target's
`requires` array names those requirements. Hack checks the default target's
requirements before starting the whole project with `hack up`. Use
`hack up --use db=TARGET` to choose a target for one start, or save a checkout
preference with `hack use db=TARGET` while the project is stopped. When a Git
hook invokes `hack use`, Hack checks the selected project's Compose instance
even if the hook exports `GIT_DIR`, `GIT_COMMON_DIR` or `GIT_WORK_TREE`.
A running instance keeps its current selection.

For projects with remotes, scoped `up`, `restart`, and `run` refuse until they can preserve
remote bindings. Use `hack down` followed by whole-project `hack up` to restart.
For Compose interpolation supplied only by a remote binding, use a default such
as `${DB_HOST:-}` so commands like `hack down` can read the Compose file without
the binding. If a later edit introduces a missing required variable, Compose
can refuse `hack down` until you fix the file or supply the variable.
Teardown hooks omit a remote binding when its declared address, port, or
binding templates differ from startup. For an `env_ref` hostname, the digest
covers the variable name. The hook resolves its current value.


Doctor runs preset checks and shows each declared login command. It reports
custom checks as `not checked` after looking up their executables.

A prerequisite can use the `aws-sso` preset with a `profile`, or the
`gcloud-adc` preset. For other providers, give `check` and `login` as argv
arrays. Hack runs these directly. A prerequisite's optional `tools` array
names entries in the same configuration's top-level `tools` block. Each
entry supplies `bins` and can provide an `install` hint for a missing binary.
Hack resolves executables through `PATH`. Doctor shows the path and source
for each prerequisite executable. Doctor shows the full custom check and login
commands, and marks executables found inside the project. Startup prints a
notice the first time it uses such an executable.

Checks run from the project root in their own process group. Hack discards
both output streams and limits each check to ten seconds. When a check exits,
times out or is interrupted, Hack spends up to five more seconds stopping
the group. This includes helpers that start during cancellation and stay in
the group. A helper that starts its own group or session can keep running.
If Hack cannot confirm that the group stopped, it warns you and cancels
the startup request. Check for a remaining helper before retrying.

Keep secrets out of command arguments. Hack can offer to run a login in an interactive
terminal after a failed check. With `--no-interactive`, use the displayed
command yourself and retry.

A config with `requires`, `remotes`, or `tools` needs `min_cli_version`. Set it to the
first Hack release that supports the declarations the project uses. Upgrade
all earlier Hack installations before adopting this configuration. Versions
released before `min_cli_version` enforcement can silently ignore these
declarations.


### Declared remote targets in Compose status

When a project declares remotes, `hack ps` adds a row for each configured
remote beside the Compose service rows. The running selection is shown as
`unknown` when it cannot be recovered. The `USE` column names the
target and `POINTS AT` shows its address and port. An environment-backed
hostname appears as the variable name, such as `$REMOTE_DB_HOST:5432`.

`hack ps --json` and detailed `hack projects --json` append a `remotes` array
to their existing output. Each entry includes the target name, address
descriptor, tunnel kind, state, and probe status. `declared` means the target
is configured. `not checked` means Hack has not attempted a connection.
Targets that need a tunnel say `tunnel not started by this version`.
