# hack CLI reference

<!-- GENERATED FILE — do not edit. Regenerate with: bun run docs:cli-reference -->

hack — Local development without the port-collision tax

Run `hack help <command>` for the same content in the terminal. Global options: `--no-interactive` (or `HACK_NO_INTERACTIVE=1`); new JSON contracts use schema-tagged envelopes; published legacy and streaming formats are listed in [Machine-readable output](./machine-readable-output.md).

## Project

## `hack autostart`

Manage always-on projects on this machine

### Usage

```bash
hack autostart <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack autostart add [project]` | Start this registered project at login on this machine |
| `hack autostart remove [project]` | Remove this project's machine autostart marker |
| `hack autostart list` | List this machine's always-on projects |
| `hack autostart pause [project]` | Pause one marked project, or all marked projects |
| `hack autostart resume [project]` | Resume one marked project, or all marked projects |
| `hack autostart run` | Intentionally run one non-interactive autostart pass |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack autostart add [project]`

Start this registered project at login on this machine

### Usage

```bash
hack autostart add [project] [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `project` |  |

### Options

| Option | Description |
| --- | --- |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack autostart remove [project]`

Remove this project's machine autostart marker

### Usage

```bash
hack autostart remove [project] [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `project` |  |

### Options

| Option | Description |
| --- | --- |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack autostart list`

List this machine's always-on projects

### Usage

```bash
hack autostart list [options]
```

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack autostart pause [project]`

Pause one marked project, or all marked projects

### Usage

```bash
hack autostart pause [project] [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `project` |  |

### Options

| Option | Description |
| --- | --- |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack autostart resume [project]`

Resume one marked project, or all marked projects

### Usage

```bash
hack autostart resume [project] [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `project` |  |

### Options

| Option | Description |
| --- | --- |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack autostart run`

Intentionally run one non-interactive autostart pass

### Usage

```bash
hack autostart run [options]
```

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--engine-wait-ms <ms>` | Engine readiness wait bound (1-3600000 ms; default 600000) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack project`

Inspect or manage project metadata

### Usage

```bash
hack project <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack project owner` | Inspect project ownership |
| `hack project target` | Inspect the exact project, checkout, instance and service a command would target (read-only, provisional) |
| `hack project task` | Discover reviewed task recipes without running them (read-only, provisional) |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack project owner`

Inspect project ownership

### Usage

```bash
hack project owner <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack project owner show` | Show the local ownership metadata for the current project |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack project target`

Inspect the exact project, checkout, instance and service a command would target (read-only, provisional)

### Usage

```bash
hack project target [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--service <service>` | Also resolve one Compose service of the target |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--expect-generation <id>` | Refuse unless the project's config generation still equals this id |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack project task`

Discover reviewed task recipes without running them (read-only, provisional)

### Usage

```bash
hack project task <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack project task list` | List reviewed task recipes and refusals for the target (read-only, provisional; runs nothing) |
| `hack project task inspect <task>` | Show one reviewed task recipe: argv, service, env scope, effects and pins (read-only, provisional; runs nothing) |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack init`

Initialize a repo (generate native-format .hack/hack.config.json)

### Usage

```bash
hack init [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--manual` | Skip discovery and define services manually (or generate a minimal scaffold in --auto) |
| `--auto` | Run non-interactive init with sensible defaults |
| `--name <slug>` | Project slug (default: repo name) |
| `--dev-host <host>` | DEV_HOST override (new projects use global default_domain, or hack.local) |
| `--oauth` | Enable OAuth-safe alias host |
| `--oauth-tld <tld>` | OAuth alias TLD override (default: gy) |
| `--no-discovery` | Skip discovery and generate a minimal scaffold |
| `--compose` | Legacy: write the Compose-format layout (.hack/docker-compose.yml plus settings-only .hack/hack.config.json) |
| `--native` | Compatibility alias (default): write the native-format project file (.hack/hack.config.json with schema_version) |
| `--with <claude|codex>` | With --compose: after init, hand the onboarding prompt to an agent CLI (prints the prompt when the CLI is missing or the run is non-interactive) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack dev`

Run the project's side-by-side development build

### Usage

```bash
hack dev [options]
```

Runs the command array in .hack/dev.json from its repository root. The runner owns isolation, reload and cleanup. Ctrl-C stops the foreground runner.

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack up [services...]`

Start the project or selected services

### Usage

```bash
hack up [services...] [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `services` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--use <remote=target>` | Select a remote target for this Compose start |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--detach, -d` | Run in background (docker compose up -d) |
| `--profile <name[,name...]>` | Enable one or more compose profiles (comma-separated) |
| `--target <auto|local|remote>` | Execution target routing (auto routes to remote when project execution mode requires it) |
| `--expect-compose-project <name>` | Require this exact local Compose project |
| `--json` | Output JSON (machine-readable) |
| `--progress` | With --json: stream ndjson progress lines before the result envelope (Compose backend) |
| `--refresh-images` | Native backend: refresh the project's mutable image tags from the registry. |
| `--offline` | Native backend: use recorded image resolutions and local archives without contacting a registry. |
| `--wait` | Native: return once every service is ready and every route answers (default: once every container has started). Compose: passed to docker compose up --wait (needs -d) |
| `--host-ca-bundle <auto|off|path>` | Compose backend: mount the host's CA bundle into every service and point the CA variables at it for this start (auto: SSL_CERT_FILE, else NODE_EXTRA_CA_CERTS); overrides containers.host_ca_bundle |
| `--timings` | Native backend: print the startup timeline to stderr |
| `--timings-file <file>` | Native backend: write startup timing records to a new JSONL file |
| `--always` | Mark this project for machine-local autostart and start it |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack down`

Stop project services (docker compose down)

### Usage

```bash
hack down [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--profile <name[,name...]>` | Enable one or more compose profiles (comma-separated) |
| `--target <auto|local|remote>` | Execution target routing (auto routes to remote when project execution mode requires it) |
| `--expect-compose-project <name>` | Require this exact local Compose project |
| `--service <name>` | Stop only this local Compose service, keeping its containers and project resources |
| `--timeout <seconds>` | Compose backend: container stop timeout in seconds (0-600) passed to docker compose down --timeout |
| `--prune-caches` | After down, remove confirmed Compose-owned disposable cache volumes |
| `--remove-data` | Native backend, or a native-format project on Compose: delete owned data volumes after confirmed stop (can cancel a service append, asks first) |
| `--yes` | Confirm --prune-caches or --remove-data without prompting |
| `--json` | Output JSON (machine-readable) |
| `--progress` | With --json: stream ndjson progress lines before the result envelope (Compose backend) |
| `--recover` | Explicitly reconcile an interrupted native stop, or stop the services of a native run whose foreground owner exited, while retaining data |
| `--timings` | Native backend: print the command timeline to stderr |
| `--timings-file <file>` | Native backend: write command timing records to a new JSONL file |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack restart [services...]`

Restart the project or selected services

### Usage

```bash
hack restart [services...] [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `services` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--profile <name[,name...]>` | Enable one or more compose profiles (comma-separated) |
| `--target <auto|local|remote>` | Execution target routing (auto routes to remote when project execution mode requires it) |
| `--expect-compose-project <name>` | Require this exact local Compose project |
| `--json` | Output JSON (machine-readable) |
| `--progress` | With --json: stream ndjson progress lines before the result envelope (Compose backend) |
| `--wait` | Native only: return once every service is ready and every route answers (default: once every container has started) |
| `--recover-frontend` | Recover an interrupted native frontend after proving its owner and effects are gone |
| `--expect-finalization-attempt <32-hex>` | Require this exact interrupted native frontend attempt |
| `--expect-frontend-pid <pid>` | Previously observed frontend PID (required only for legacy v1 state) |
| `--timings` | Native backend: print the command timeline to stderr |
| `--timings-file <file>` | Native backend: write command timing records to a new JSONL file |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack ps`

Show project services

### Usage

```bash
hack ps [options]
```

### Options

| Option | Description |
| --- | --- |
| `--copies` | Show all checkouts and branch instances of the project |
| `--wide` | Include container, exit code, port and native image pin details |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--profile <name[,name...]>` | Enable one or more compose profiles (comma-separated) |
| `--json` | Output JSON (machine-readable) |
| `--timings` | Native backend: print the command timeline to stderr |
| `--timings-file <file>` | Native backend: write command timing records to a new JSONL file |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack use [selection]`

List remote selections or save a target for the next Compose start

### Usage

```bash
hack use [selection] [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `selection` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack pull`

Refresh and download project images without starting services

### Usage

```bash
hack pull [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--profile <name[,name...]>` | Enable one or more compose profiles (comma-separated) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack tui`

Open the project TUI (services + logs)

### Usage

```bash
hack tui [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack run <service> [cmd...]`

Run a one-off command in a service container (docker compose run --rm)

### Usage

```bash
hack run [options] <service> [cmd...]
```

Everything from `<cmd>` on is passed to the command unchanged, including flags such as `--version` or `--help`. Put Hack options before it; a leading `--` is optional.

### Arguments

| Arg | Description |
| --- | --- |
| `service` |  |
| `cmd` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--workdir <path>` | Working directory inside the container (docker compose run -w) |
| `--profile <name[,name...]>` | Enable one or more compose profiles (comma-separated) |
| `--detach` | Start in the background and print a command id at once; read it with `hack commands read <id>` |
| `--json` | With --detach: print the start result as a JSON envelope |
| `--request-key <key>` | With --detach: retrying the same key with the same inputs returns the existing command instead of running it again |
| `--timeout-ms <ms>` | With --detach: stop the command after this long (default 1800000, maximum 21600000) |
| `--stall-after-ms <ms>` | With --detach: report an advisory stall after this long without output (default 120000, 0 turns it off) |
| `--capture <full|metadata>` | With --detach: store output (full, the default) or only events and the outcome (metadata) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack exec <service> [cmd...]`

Run a command in an already-running service container (docker compose exec)

### Usage

```bash
hack exec [options] <service> [cmd...]
```

Everything from `<cmd>` on is passed to the command unchanged, including flags such as `--version` or `--help`. Put Hack options before it; a leading `--` is optional.

### Arguments

| Arg | Description |
| --- | --- |
| `service` |  |
| `cmd` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--workdir <path>` | Working directory inside the container (docker compose run -w) |
| `--profile <name[,name...]>` | Enable one or more compose profiles (comma-separated) |
| `--detach` | Start in the background and print a command id at once; read it with `hack commands read <id>` |
| `--json` | With --detach: print the start result as a JSON envelope |
| `--request-key <key>` | With --detach: retrying the same key with the same inputs returns the existing command instead of running it again |
| `--timeout-ms <ms>` | With --detach: stop the command after this long (default 1800000, maximum 21600000) |
| `--stall-after-ms <ms>` | With --detach: report an advisory stall after this long without output (default 120000, 0 turns it off) |
| `--capture <full|metadata>` | With --detach: store output (full, the default) or only events and the outcome (metadata) |
| `--expect-compose-project <name>` | Require this exact local Compose project |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack files`

Browse files in a running Compose service

### Usage

```bash
hack files <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack files ls <service> <container-path>` | List a running service's files and their mount sources |
| `hack files cat <service> <container-path>` | Read a file from a running service |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack files ls <service> <container-path>`

List a running service's files and their mount sources

### Usage

```bash
hack files ls <service> <container-path> [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `service` |  |
| `container-path` |  |

### Options

| Option | Description |
| --- | --- |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--expect-compose-project <name>` | Require this exact local Compose project |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack files cat <service> <container-path>`

Read a file from a running service

### Usage

```bash
hack files cat <service> <container-path> [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `service` |  |
| `container-path` |  |

### Options

| Option | Description |
| --- | --- |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--expect-compose-project <name>` | Require this exact local Compose project |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack service`

Manage catalog services in a Compose project

### Usage

```bash
hack service <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack service add <catalog-id>` | Add a catalog service to the project's Compose file |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack service add <catalog-id>`

Add a catalog service to the project's Compose file

### Usage

```bash
hack service add <catalog-id> [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `catalog-id` | redis, postgres, mysql, mongodb, minio, or mailpit |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--json` | Output JSON (machine-readable) |
| `--name <service>` | Use a custom Compose service name |
| `--dry-run` | Show the diff without saving |
| `--expect-revision <revision>` | Save only if the dry-run revision still matches |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack commands`

Read, inspect or cancel background commands started with `hack exec\|run --detach`

### Usage

```bash
hack commands <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack commands read <commandId>` | Read a background command's events and output from a cursor |
| `hack commands show <commandId>` | Show a background command's state, limits and outcome |
| `hack commands cancel <commandId>` | Cancel a background command |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack commands read <commandId>`

Read a background command's events and output from a cursor

### Usage

```bash
hack commands read <commandId> [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `commandId` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--after <cursor>` | Read events after this cursor (default: from the start) |
| `--follow, -f` | Keep reading until the command ends |
| `--wait-ms <ms>` | Wait up to this long for new events (0-30000; default 0, or no limit with --follow) |
| `--max-bytes <n>` | Output text per read (16384-262144; default 32768) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack commands show <commandId>`

Show a background command's state, limits and outcome

### Usage

```bash
hack commands show <commandId> [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `commandId` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack commands cancel <commandId>`

Cancel a background command

### Usage

```bash
hack commands cancel <commandId> [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `commandId` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack logs [service]`

Tail logs (compose by default; Loki for queries/history via --loki/--query)

### Usage

```bash
hack logs [service] [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `service` |  |

### Options

| Option | Description |
| --- | --- |
| `--timestamps` | Include Engine timestamps in native followed logs |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--expect-compose-project <name>` | Require this exact local Compose project |
| `--follow, -f` | Follow logs. Default in a terminal; without a TTY or with --no-interactive, logs print and exit unless --follow is given |
| `--no-follow` | Print logs and exit (do not follow) |
| `--tail <n>` | Tail last N log lines (default: 200) |
| `--pretty` | Pretty-print logs (best-effort JSON parsing + formatting) |
| `--json` | Output JSON (machine-readable) |
| `--profile <name[,name...]>` | Enable one or more compose profiles (comma-separated) |
| `--compose` | Read logs directly from docker compose (bypass Loki) |
| `--loki` | Force Loki backend (do not fall back to docker compose logs) |
| `--services <csv>` | Only these services, comma-separated (e.g. api,www); merged with the service argument |
| `--max-line-bytes <n>` | With --json, keep at most n UTF-8 bytes of each line and mark it truncated |
| `--query <logql>` | Raw LogQL selector/query (overrides auto selector built from project + services) |
| `--since <time>` | Start time for Loki or native followed logs (RFC3339 or duration like 15m) |
| `--until <time>` | End time for Loki logs (RFC3339 or duration like 15m) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack open [target]`

Open a project URL (OAuth alias by default when enabled; otherwise dev host)

### Usage

```bash
hack open [target] [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `target` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--prefer <auto|alias|dev>` | Browser host preference (auto uses the OAuth alias when enabled) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack activity`

Show recent up, down and restart actions (newest first)

### Usage

```bash
hack activity [options]
```

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--project <name>` | Only entries for this project name (canonical-name aliases accepted) |
| `--limit <n>` | Most entries to show, newest first (default 50, at most 10000) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack branch`

Manage branch aliases for a project

### Usage

```bash
hack branch <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack branch add <name>` | Register a branch alias for this project |
| `hack branch list` | List registered branch aliases for this project |
| `hack branch remove <name>` | Remove a branch alias for this project |
| `hack branch open <name>` | Open the branch host in a browser |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack branch add <name>`

Register a branch alias for this project

### Usage

```bash
hack branch add <name> [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `name` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--note <text>` | Optional note for the branch entry |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack branch list`

List registered branch aliases for this project

### Usage

```bash
hack branch list [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack branch remove <name>`

Remove a branch alias for this project

### Usage

```bash
hack branch remove <name> [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `name` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack branch open <name>`

Open the branch host in a browser

### Usage

```bash
hack branch open <name> [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `name` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--prefer <auto|alias|dev>` | Browser host preference (auto uses the OAuth alias when enabled) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack config`

Read/write legacy config or validate native project configuration

### Usage

```bash
hack config <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack config get <key>` | Read a config value |
| `hack config set <key> <value>` | Update a config value |
| `hack config show` | Show Compose project config, layers, routes and env provenance |
| `hack config validate` | Validate project configuration without starting workloads |
| `hack config apply` | Apply a validated Compose project config patch from stdin |
| `hack config plan` | Inspect native environment binding completeness without decrypting or starting workloads |
| `hack config import` | Preview a bounded legacy config and Compose conversion without writes |
| `hack config adopt` | Explicitly adopt a stopped, verified existing Compose instance |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack config get <key>`

Read a config value

### Usage

```bash
hack config get <key> [options]
```

Use runtime.engine --json to read the configured and active engine. Native is an Apple Silicon preview.

### Arguments

| Arg | Description |
| --- | --- |
| `key` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--global` | Read/write global ~/.hack/hack.config.json |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack config set <key> <value>`

Update a config value

### Usage

```bash
hack config set <key> <value> [options]
```

Set runtime.engine to compose or native (Apple Silicon preview). Stop running projects on the old engine first. Volumes and images stay with their original engine.

### Arguments

| Arg | Description |
| --- | --- |
| `key` |  |
| `value` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--global` | Read/write global ~/.hack/hack.config.json |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack config show`

Show Compose project config, layers, routes and env provenance

### Usage

```bash
hack config show [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack config validate`

Validate project configuration without starting workloads

### Usage

```bash
hack config validate [options]
```

With --stdin and --json, checks a Compose config patch read from stdin. Otherwise checks the on-disk configuration and never reads stdin, using the matching bundled Rust compiler for native projects. Without --file, discovers a Compose or native project. Native validation resolves permitted worktree-local overlay and routing settings. --file validates only the explicit document. With the native engine selected, a selected workload image may be a name:tag, a registry host, a name@sha256: digest or a sha256: image ID (the first three are resolved when the project starts); any other form is refused by service and reference with native_image_reference, and an image with a pull_policy with native_image_pull_policy (error.images in --json), and a native-format project whose routes are not the one shape the native engine serves, that sets open, or whose route needs native HTTPS that is not configured on this machine, is reported as not starting on the native engine yet (native_start in --json). With the Compose backend selected, a native-format project with an http or tcp readiness check is reported as not starting there yet, naming the service (compose_start in --json). Neither mode decrypts env secrets, writes state, or starts workloads.

### Options

| Option | Description |
| --- | --- |
| `--file <path>` | Validate only this native project JSON file, without discovery or local overrides |
| `--profile <names>` | Comma-separated declared native profiles |
| `--domain <suffix>` | Select the generated native routing domain suffix |
| `--stdin` | Read a JSON Compose config patch from stdin and check it (requires --json; not with --file, --profile or --domain) |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack config apply`

Apply a validated Compose project config patch from stdin

### Usage

```bash
hack config apply [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack config plan`

Inspect native environment binding completeness without decrypting or starting workloads

### Usage

```bash
hack config plan [options]
```

Resolves the native project, permitted local env selection and routing preview, then inspects managed-env names, winning scopes and secret flags. Managed YAML is parsed by its existing owner; keys and values are never decrypted or returned. Required unresolved refs return a nonzero exit; --json lists each one per service or job in missing_env_references (names only). This experimental report does not establish runtime admission or enable native execution; use config validate for validation without managed-document reads.

### Options

| Option | Description |
| --- | --- |
| `--profile <names>` | Comma-separated declared native profiles |
| `--domain <suffix>` | Select the generated native routing domain suffix |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack config import`

Preview a bounded legacy config and Compose conversion without writes

### Usage

```bash
hack config import [options]
```

Requires --dry-run. Inspects the exact .hack/hack.config.json and docker-compose.yml pair, reports field mappings/refusals, and validates complete private candidates in memory. Does not export a draft, adopt resources, read keys or change project selection.

### Options

| Option | Description |
| --- | --- |
| `--dry-run` | Preview only; adoption and draft export are unavailable |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack config adopt`

Explicitly adopt a stopped, verified existing Compose instance

### Usage

```bash
hack config adopt [options]
```

Qualifies a strict static legacy subset with exact existing data volumes. --dry-run reports fields without writes. Adoption journals the stopped format switch and holds original files for rollback; retained-container commands never create replacement data. Requires an upgraded launcher and the Compose backend, also for --dry-run; on another backend, rerun with HACK_RUNTIME_BACKEND=compose. Verified linked Git checkouts retain explicit existing identities. Containers started by 'hack up' keep the generated overrides they record: Hack's internal override in its home and the runtime and env overrides in .hack/.internal, each bound as preparation found it. Any other override file, local inheritance and container recreation remain unsupported.

### Options

| Option | Description |
| --- | --- |
| `--stop` | Explicitly journal and stop the exact original containers before adopting; never removes data anchors |
| `--dry-run` | Read-only field, compiler and existing-resource preview |
| `--rollback` | Restore the exact held legacy inputs after the original containers are stopped |
| `--recover` | Explicitly repair interrupted adoption or rollback using the saved original binding |
| `--branch <value>` | Select the exact existing branch instance |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack data`

Back up and restore project volume data

### Usage

```bash
hack data <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack data export` | Back up the project's Compose named volumes to verified tar files |
| `hack data import <backupDir>` | Restore a hack data export backup into the project's Compose volumes |
| `hack data cleanup` | Remove leftover helper containers from a data command |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack data export`

Back up the project's Compose named volumes to verified tar files

### Usage

```bash
hack data export [options]
```

Copies each declared, non-external named volume that Docker labels as this project's into <backup>/<key>.tar, with a manifest of sizes and digests. The project must be stopped; Hack never stops it for you. External and foreign volumes are skipped and reported. Compose backend only. Restore with hack data import.

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--out <dir>` | Parent directory for the backup (default: $HACK_HOME/data-backups/<hack project>[--<branch>]) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack data import <backupDir>`

Restore a hack data export backup into the project's Compose volumes

### Usage

```bash
hack data import <backupDir> [options]
```

Verifies the backup (manifest, tar sizes and sha256), then restores each backed-up volume that is still declared here into its Docker volume and checks the restored tree against the recorded digest. Never overwrites data: a target that holds data or belongs to something else refuses. An absent target is created with Compose's labels. The project must be stopped. A rerun after an interruption replaces only this import's own partial copy. Compose backend only.

### Arguments

| Arg | Description |
| --- | --- |
| `backupDir` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--from-project <hack project>` | Restore a backup taken from another instance or project (a branch instance or a renamed project): the backup's Hack project name |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack data cleanup`

Remove leftover helper containers from a data command

### Usage

```bash
hack data cleanup [options]
```

Removes containers labeled io.hack.data-backup.nonce=<nonce>. A data command prints this command when Docker could not confirm a helper's creation or removal. Reads the run's cleanup record under $HACK_HOME/data-cleanup/ for its env selection and engine, and refuses (E_DATA_CLEANUP_RECORD, no engine call) unless the project's managed env still resolves to the same engine. Removes by ID with removal confirmed; never removes a volume.

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--nonce <nonce>` | The io.hack.data-backup.nonce label value a data command's refusal named |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack session`

Manage persistent project workspaces with tmux-first onboarding

### Usage

```bash
hack session <subcommand> [options]
```

Sessions keep a project workspace alive across terminal restarts, SSH reconnects, and long-running agent work. The guided default is tmux, including `hack setup tmux` for a popup picker. Interactive workspaces require tmux.

### Subcommands

| Command | Summary |
| --- | --- |
| `hack session list` | List active workspaces |
| `hack session start [project]` | Reuse the default project workspace or create an isolated one |
| `hack session stop <workspace>` | Stop a workspace |
| `hack session attach <workspace>` | Attach to an existing workspace |
| `hack session exec <workspace> <command>` | Send a command to a running workspace |
| `hack session panes <workspace>` | List panes in a tmux workspace |
| `hack session capture <workspace>` | Capture recent output from a tmux workspace |
| `hack session tail <workspace>` | Tail output from a tmux workspace |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack session list`

List active workspaces

### Usage

```bash
hack session list [options]
```

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack session start [project]`

Reuse the default project workspace or create an isolated one

### Usage

```bash
hack session start [project] [options]
```

Reuse the default project workspace when it already exists, or create an isolated long-running workspace with --new or --name. Use --detach when another tool should keep the workspace alive without attaching your terminal.

### Arguments

| Arg | Description |
| --- | --- |
| `project` | Project name or path |

### Options

| Option | Description |
| --- | --- |
| `--up` | Run hack up -d before creating or attaching |
| `--new` | Create an isolated workspace instead of reusing the default project workspace |
| `--name <value>` | Suffix for an isolated workspace name (for example: agent-1 -> project--agent-1) |
| `--detach, -d` | Create or reuse the workspace without attaching (for GUI/non-TTY use) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--service <global|service>` | Inject env for the selected scope (global or a service name) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack session stop <workspace>`

Stop a workspace

### Usage

```bash
hack session stop <workspace> [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `workspace` | Workspace name |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack session attach <workspace>`

Attach to an existing workspace

### Usage

```bash
hack session attach <workspace> [options]
```

Attach to a running workspace by name. Tmux switches clients instead of nesting tmux inside tmux.

### Arguments

| Arg | Description |
| --- | --- |
| `workspace` | Workspace name |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack session exec <workspace> <command>`

Send a command to a running workspace

### Usage

```bash
hack session exec [options] <workspace> <command>
```

`<command>` is one argument: quote a command that has its own arguments or flags, as in `"npm --version"`. Put Hack options before it; a leading `--` is optional.

Queue a command in the workspace without opening a new interactive attach flow. Tmux sends it to the active pane. This is useful for long-running agents, background checks, or remote follow-up work.

### Arguments

| Arg | Description |
| --- | --- |
| `workspace` | Workspace name |
| `command` | Command to execute in workspace |

### Options

| Option | Description |
| --- | --- |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--service <global|service>` | Inject env for the selected scope (global or a service name) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack session panes <workspace>`

List panes in a tmux workspace

### Usage

```bash
hack session panes <workspace> [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `workspace` | Workspace name |

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--pretty` | Pretty-print logs (best-effort JSON parsing + formatting) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack session capture <workspace>`

Capture recent output from a tmux workspace

### Usage

```bash
hack session capture <workspace> [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `workspace` | Workspace name |

### Options

| Option | Description |
| --- | --- |
| `--target <target>` | Tmux pane target (default: active pane) |
| `--lines <n>` | Number of lines to capture (default: 200) |
| `--json` | Output JSON (machine-readable) |
| `--pretty` | Pretty-print logs (best-effort JSON parsing + formatting) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack session tail <workspace>`

Tail output from a tmux workspace

### Usage

```bash
hack session tail <workspace> [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `workspace` | Workspace name |

### Options

| Option | Description |
| --- | --- |
| `--target <target>` | Tmux pane target (default: active pane) |
| `--lines <n>` | Number of lines to capture (default: 200) |
| `--interval-ms <ms>` | Polling interval in milliseconds (default: 500) |
| `--max-ms <ms>` | Stop tailing after N milliseconds (default: 5000) |
| `--json` | Output JSON (machine-readable) |
| `--pretty` | Pretty-print logs (best-effort JSON parsing + formatting) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack ssh [workspace]`

Show SSH connection info for remote access to this machine

### Usage

```bash
hack ssh [workspace] [options]
```

Show SSH connection info for this machine and optionally connect to a persistent workspace. Existing workspaces reuse their current mux backend, and newly created workspaces use the configured default backend.

### Arguments

| Arg | Description |
| --- | --- |
| `workspace` | Workspace to connect to |

### Options

| Option | Description |
| --- | --- |
| `--host, -H <value>` | SSH host (hostname or IP) |
| `--user, -u <value>` | SSH username |
| `--tailscale, -t` | Use Tailscale SSH |
| `--direct` | Use direct SSH (requires --host) |
| `--port, -p <value>` | SSH port for direct connection (default: 22) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## Global infrastructure

## `hack global`

Manage machine-wide infra (DNS/TLS, Caddy proxy, logs)

### Usage

```bash
hack global <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack global install` | Bootstrap ~/.hack and start Caddy and CoreDNS (Grafana/Loki/Alloy only when logging is on) |
| `hack global dns` | Manage scoped native custom-domain DNS |
| `hack global up` | Start global infra containers |
| `hack global down` | Stop global infra containers |
| `hack global status` | Show status for global infra (containers + networks) |
| `hack global logs [service]` | Tail global infra logs (caddy\|grafana\|loki\|alloy) |
| `hack global ca` | Export Caddy Local CA cert (print path or PEM) |
| `hack global cert <hosts...>` | Generate local TLS certs via mkcert (for non-Caddy services) |
| `hack global trust` | Trust Caddy Local CA (macOS keychain; Linux trust store and NSS) so https://*.hack is trusted |
| `hack global logs-reset` | Wipe Loki, Grafana and Alloy volumes (fresh logs, dashboards and Alloy read positions) |
| `hack global authorize` | Authorize passwordless DNS recovery commands on macOS |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack global install`

Bootstrap ~/.hack and start Caddy and CoreDNS (Grafana/Loki/Alloy only when logging is on)

### Usage

```bash
hack global install [options]
```

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--plan` | Print the steps (root and user) and exact root argv this command would run, without running anything (needs --json) |
| `--install-brew-deps` | Allow installation of missing macOS Homebrew dependencies |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack global dns`

Manage scoped native custom-domain DNS

### Usage

```bash
hack global dns <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack global dns preview` | Preview a scoped native custom-domain DNS claim or the hack.local relay repair without changing the host |
| `hack global dns activate` | Activate only the selected native custom-domain DNS suffix |
| `hack global dns deactivate` | Remove an owned native custom-domain DNS suffix, or undo the hack.local relay repair |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack global up`

Start global infra containers

### Usage

```bash
hack global up [options]
```

### Options

| Option | Description |
| --- | --- |
| `--logging` | Turn the logging stack (Loki, Alloy, Grafana) on, save logging.enabled=true and start it |
| `--no-logging` | Turn the logging stack off, save logging.enabled=false and stop it; its logs are kept |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack global down`

Stop global infra containers

### Usage

```bash
hack global down [options]
```

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack global status`

Show status for global infra (containers + networks)

### Usage

```bash
hack global status [options]
```

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--observe` | Read only: never start Docker, a container or hackd; unknown parts say unknown (needs --json) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack global logs [service]`

Tail global infra logs (caddy\|grafana\|loki\|alloy)

### Usage

```bash
hack global logs [service] [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `service` |  |

### Options

| Option | Description |
| --- | --- |
| `--follow, -f` | Follow logs (default for `hack logs`) |
| `--no-follow` | Print logs and exit (do not follow) |
| `--tail <n>` | Tail last N log lines (default: 200) |
| `--pretty` | Pretty-print logs (best-effort JSON parsing + formatting) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack global ca`

Export Caddy Local CA cert (print path or PEM)

### Usage

```bash
hack global ca [options]
```

### Options

| Option | Description |
| --- | --- |
| `--print` | Print the CA cert PEM to stdout (instead of printing its path) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack global cert <hosts...>`

Generate local TLS certs via mkcert (for non-Caddy services)

### Usage

```bash
hack global cert <hosts...> [options]
```

Uses mkcert to generate a cert/key pair under ~/.hack/certs (or --out).

### Arguments

| Arg | Description |
| --- | --- |
| `hosts` |  |

### Options

| Option | Description |
| --- | --- |
| `--install` | Run mkcert -install before generating certs |
| `--out <dir>` | Directory for generated cert/key (default: ~/.hack/certs) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack global trust`

Trust Caddy Local CA (macOS keychain; Linux trust store and NSS) so https://*.hack is trusted

### Usage

```bash
hack global trust [options]
```

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--plan` | Print the steps (root and user) and exact root argv this command would run, without running anything (needs --json) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack global logs-reset`

Wipe Loki, Grafana and Alloy volumes (fresh logs, dashboards and Alloy read positions)

### Usage

```bash
hack global logs-reset [options]
```

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack global authorize`

Authorize passwordless DNS recovery commands on macOS

### Usage

```bash
hack global authorize [options]
```

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack desktop`

Open or install Hack Desktop and its menu bar app

### Usage

```bash
hack desktop [options]
```

Opens the installed Hack Desktop app, starts the menu bar helper (`--menubar`),
or inspects the current desktop installation (`--json`).

If Hack Desktop is not installed, prints installation guidance and—when running
interactively—offers to download, verify (SHA-256 against SHA256SUMS-desktop),
and install the desktop release matching this CLI version after confirmation.

### Options

| Option | Description |
| --- | --- |
| `--menubar` | Start the Hack menu bar app (macOS only) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack status`

Show project status (shortcut for `hack projects --details`)

### Usage

```bash
hack status [options]
```

### Options

| Option | Description |
| --- | --- |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--branch <name>` | Target a specific branch instance (implies --details) |
| `--include-global` | Include global infra projects under ~/.hack (e.g. logging stack) |
| `--all` | Include unregistered docker compose projects (best-effort) |
| `--meta` | Include git/worktree/session/env metadata (implies --details) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack usage`

Show resource usage across running projects

### Usage

```bash
hack usage [options]
```

### Options

| Option | Description |
| --- | --- |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--by-service` | With --json, report one project's usage per service (use --path or --project) |
| `--details` | Show per-container usage and mount types |
| `--include-global` | Include global infra projects under ~/.hack (e.g. logging stack) |
| `--watch` | Refresh usage continuously |
| `--interval <value>` | Refresh interval (ms) for --watch |
| `--no-host` | Skip host process metrics |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack projects`

Show all projects (registry + running docker compose)

### Usage

```bash
hack projects <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack projects prune` | Remove stale registry entries and stop orphaned containers |

### Options

| Option | Description |
| --- | --- |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--branch <name>` | Target a specific branch instance (implies --details) |
| `--details` | Show per-project service tables |
| `--summary` | Return compact project counts with --json; load details with --project |
| `--timings` | Write numeric listing phase timings to stderr (requires --json) |
| `--no-daemon` | Read runtime directly instead of the daemon cache |
| `--observe` | Read projects without registry writes or engine contact; --runtime opts in to Docker queries (requires --json) |
| `--runtime` | With --observe, query Docker for live state; socket contact can start an on-demand engine |
| `--meta` | Include git/worktree/session/env metadata (implies --details) |
| `--include-global` | Include global infra projects under ~/.hack (e.g. logging stack) |
| `--all` | Include unregistered docker compose projects (best-effort) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack projects prune`

Remove stale registry entries and stop orphaned containers

### Usage

```bash
hack projects prune [options]
```

### Options

| Option | Description |
| --- | --- |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--include-global` | Include global infra projects under ~/.hack (e.g. logging stack) |
| `--dry-run` | Report prune candidates without changing registry entries or containers |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack resources`

Inspect and clean up Hack-managed resources

### Usage

```bash
hack resources <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack resources list` | List observed Hack resources and disk use |
| `hack resources remove <id>` | Preview or confirm removal of a verified unused resource |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack resources list`

List observed Hack resources and disk use

### Usage

```bash
hack resources list [options]
```

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack resources remove <id>`

Preview or confirm removal of a verified unused resource

### Usage

```bash
hack resources remove <id> [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `id` | A container:<id> or volume:<name> from resources list |

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--dry-run` | Show exactly what would be removed without changing anything |
| `--confirm <token>` | Confirm the exact removal reviewed with --dry-run |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack native`

Set up or recover the native runtime

### Usage

```bash
hack native <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack native setup` | Download and prepare the pinned native runtime for this home |
| `hack native prepare-share` | Prepare a project folder for the native pool's next boot |
| `hack native recover` | Recover this home's native runtime after an interrupted or failed start |
| `hack native temp-aliases` | List dangling native provider HOME aliases |
| `hack native disk-usage` | Show host disk usage for the selected native home |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack native setup`

Download and prepare the pinned native runtime for this home

### Usage

```bash
hack native setup [options]
```

Verifies and resumes pinned downloads without starting a VM: the VM provider, the engine, the guest networking packages, the image builder and Caddy for HTTPS routes on port 18443. Requires Apple Silicon macOS. Non-interactive downloads need --accept-downloads. A home that is already set up is left as it is; with --accept-downloads it gains missing pinned tools. --json passes the runtime result through unchanged.

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--accept-downloads` | Consent to the displayed pinned downloads |
| `--engine-archive <path>` | Offline pinned engine archive |
| `--network-tools-directory <path>` | Private directory containing all pinned networking packages |
| `--builder <path>` | Offline pinned image builder file (optional; with the offline input set) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack native prepare-share`

Prepare a project folder for the native pool's next boot

### Usage

```bash
hack native prepare-share [options]
```

Add this checkout's granted source share to an existing development pool without starting its services. Stops a running pool only if it is idle and the share is missing. Run once per additional folder before starting the projects together.

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack native recover`

Recover this home's native runtime after an interrupted or failed start

### Usage

```bash
hack native recover [options]
```

Runs the runtime's own recovery for this native home: it proves what a failed or interrupted start left behind and records the stopped state so you can start the project again. It never adopts or deletes data it cannot prove. --json passes the runtime result through unchanged.

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack native temp-aliases`

List dangling native provider HOME aliases

### Usage

```bash
hack native temp-aliases [options]
```

List old aliases whose native home is gone, or remove them with --fix.

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--fix` | Remove verified dangling aliases |
| `--include-unverified-volumes` | With --fix, include aliases whose volume may be unmounted |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack native disk-usage`

Show host disk usage for the selected native home

### Usage

```bash
hack native disk-usage [options]
```

Report allocated and logical file bytes without starting the pool. The scan can be incomplete. Guest usage and reclaimable bytes are unavailable in this view.

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## Diagnostics

## `hack exec-sessions`

List retained native interactive exec sessions in this native home

### Usage

```bash
hack exec-sessions [options]
```

### Options

| Option | Description |
| --- | --- |
| `--reconcile` | Retire only sessions with proven exit, container absence or a stopped boot |
| `--json` | Print value-free session evidence as JSON |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack log-pipe`

Read log lines from stdin and pretty-print them (best-effort JSON parsing)

### Usage

```bash
hack log-pipe [options]
```

### Options

| Option | Description |
| --- | --- |
| `--format <auto|docker-compose|plain>` | How to parse incoming lines from stdin (default: auto) |
| `--stream <stdout|stderr>` | Treat stdin as stdout or stderr (stderr forces ERROR level + writes to stderr) (default: stdout) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack doctor`

Validate local setup for the selected runtime, routing, trust and project

### Usage

```bash
hack doctor [options]
```

### Options

| Option | Description |
| --- | --- |
| `--install-checks` | Inspect CLI selection, desktop compatibility, hackd and global stack ownership without starting services |
| `--disk` | Audit host file usage for the selected native home without starting the pool |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--fix` | Attempt safe auto-remediations (network + CoreDNS + CA) |
| `--include-unverified-volumes` | With --fix, include native aliases whose volume may be unmounted |
| `--machine` | Observe machine checks only, without discovering a project or repairing state |
| `--only <id>` | With --fix, preview one install-* finding, 'hack gitignore' (needs --yes) or 'polling watchers' (preview; --yes applies). --yes can clear stale daemon files or reconcile an older owned hackd. |
| `--yes` | Consent to the one repair selected with --fix --only |
| `--migrate-env-config` | Migrate legacy hack.env.json/.env state to the new env config files |
| `--accept-tracked-env-changes` | With --migrate-env-config and no prompt, allow deleting or editing git-tracked files (hack.env.json, the Compose file) |
| `--domain-migration preview|apply|rollback` | Preview, apply, or roll back only this project's hack.local migration |
| `--json` | Output JSON (machine-readable) |
| `--browser-url https://app.hack` | HTTPS origin manually tested in the browser (no path or credentials) |
| `--browser-result unknown|works|fails|permission-denied` | Your manual browser observation for --browser-url (default: unknown) |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--native-preflight` | List everything that would stop this Compose project from starting on the native backend, with a fix for each; read-only, with --path, --profile and --json |
| `--profile <name[,name...]>` | Compose profiles to review with --native-preflight (comma-separated) |
| `--native-cleanup inspect` | Inspect one mapped native graph's pending cleanup without recovery or stop replay |
| `--native-run-mapping inspect|repair|release` | Inspect a native run mapping, explicitly repair it after filesystem device renumbering, or release one another native home left after a clean stop |
| `--expect-selection <64-hex>` | Require the exact run-mapping recovery inspection selection |
| `--accept-legacy-device-rebind` | Explicitly accept legacy migration without proof of original filesystem volume continuity |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack crash-capture`

Capture OrbStack/system/docker diagnostics into .tmp for post-failure triage

### Usage

```bash
hack crash-capture [options]
```

Collects structured snapshots after a runtime failure: hack status/logs, docker state, OrbStack process details, and filtered macOS unified logs.

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--since <duration>` | Look-back window for system logs (for example: 30m, 2h) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack daemon`

Manage the local hack daemon (hackd)

### Usage

```bash
hack daemon <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack daemon start` | Start hackd (local daemon); reinstalls and restarts a stale login service |
| `hack daemon stop` | Stop hackd |
| `hack daemon restart` | Restart hackd |
| `hack daemon status` | Show hackd status |
| `hack daemon metrics` | Show hackd metrics |
| `hack daemon logs` | Show hackd logs |
| `hack daemon clear` | Clear stale hackd pid/socket files |
| `hack daemon install` | Install hackd as a login service (launchd on macOS, systemd user unit on Linux) |
| `hack daemon uninstall` | Uninstall the hackd login service (launchd or systemd) |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack daemon start`

Start hackd (local daemon); reinstalls and restarts a stale login service

### Usage

```bash
hack daemon start [options]
```

### Options

| Option | Description |
| --- | --- |
| `--foreground` | Run hackd in the foreground (debug) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack daemon stop`

Stop hackd

### Usage

```bash
hack daemon stop [options]
```

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack daemon restart`

Restart hackd

### Usage

```bash
hack daemon restart [options]
```

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack daemon status`

Show hackd status

### Usage

```bash
hack daemon status [options]
```

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack daemon metrics`

Show hackd metrics

### Usage

```bash
hack daemon metrics [options]
```

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack daemon logs`

Show hackd logs

### Usage

```bash
hack daemon logs [options]
```

### Options

| Option | Description |
| --- | --- |
| `--tail <n>` | Tail last N log lines (default: 200) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack daemon clear`

Clear stale hackd pid/socket files

### Usage

```bash
hack daemon clear [options]
```

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack daemon install`

Install hackd as a login service (launchd on macOS, systemd user unit on Linux)

### Usage

```bash
hack daemon install [options]
```

### Options

| Option | Description |
| --- | --- |
| `--run-at-load` | Start hackd automatically on login (macOS launchd) |
| `--no-run-at-load` | Do not start hackd automatically on login (macOS launchd) |
| `--gui-only` | Only run in GUI sessions (macOS launchd; default) |
| `--no-gui-only` | Run in all session types, including SSH (macOS launchd) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack daemon uninstall`

Uninstall the hackd login service (launchd or systemd)

### Usage

```bash
hack daemon uninstall [options]
```

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack update`

Update hack to the latest release

### Usage

```bash
hack update [options]
```

Downloads and installs the latest stable hack release from GitHub.

Refusals (installation left unchanged):
- Refuses Homebrew installs (`brew upgrade hack-dance/tap/hack` or `brew reinstall hack-dance/tap/hack`), symlinks, local-dev wrappers, candidate launchers (`hack-next` / `hack-v5`), and non-writable binaries or directories.
- Refuses downgrades via `--tag` (use `hack-install.sh` with `HACK_INSTALL_TAG`), missing platform assets, missing out-of-archive SHA-256 digests, checksum/version/companion handshake mismatches, and non-regular installation targets.
- Use a real assets directory containing only directories and regular files. Move symlinks and special files outside it. Its parent must be writable for backups.

Backups & retention:
- Backups are written to private 0700 `.hack-update-backup-*` directories beside the assets directory (default `~/.hack/`, or `dirname(HACK_ASSETS_DIR)`), each with a 0600 `manifest.json`.
- Keeps the 2 newest completed backups and all completed backups younger than 7 days; older completed backups beyond the newest 2, and incomplete backups (`staging`, `assets-published`, or already-recovered `assets-displaced`) older than 24 hours while the live assets directory exists, are reclaimed best-effort on subsequent updates.
- Safety limits: never adopts or deletes legacy backups created before phase/identity tracking, `rollback-uncertain` backups, `assets-displaced` backups holding displaced assets, unrecognized/non-private/symlinked directories, or any backup holding `assets/` while the live assets directory is absent.

Notes:
- Updates the installed binary (`hack` or the slim launcher's `hack-real`), companion helpers (`hack-config-compiler`, `hack-lifecycle-supervisor`), and assets. Renamed copies cannot self-update.
- `--repair` reinstalls the current (or `--tag`) release from verified archive bytes to restore missing or mismatched helpers and asset modes (v5 standalone installs only).
- `--check --json --observe` only reports: current, latest, availability, install kind and the upgrade command for this install.

### Options

| Option | Description |
| --- | --- |
| `--check` | Check for updates (do not install) |
| `--yes` | Apply update without prompting |
| `--tag <tag>` | Update to a specific release tag (e.g. v1.4.0) |
| `--observe` | With --check --json, report updates for any install kind without installing or refusing (one release read) |
| `--repair` | Reinstall verified release binaries and assets to repair missing or mismatched helpers |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack upgrade`

Guided upgrade: check, apply, snapshot and roll back

### Usage

```bash
hack upgrade <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack upgrade check` | Check this machine and every registered project for the upgrade (read-only) |
| `hack upgrade apply` | Run the plan's apply steps for every checkout (snapshot and journal first) |
| `hack upgrade review` | Walk affected checkouts and explain decisions that cannot be applied safely |
| `hack upgrade snapshot` | Keep a private copy of the files the upgrade changes |
| `hack upgrade rollback` | Put back the files kept by an upgrade snapshot |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack upgrade check`

Check this machine and every registered project for the upgrade (read-only)

### Usage

```bash
hack upgrade check [options]
```

Reads the installed versions, the daemon's service, the projects registry (dead entries apart
from unreadable ones), Hack's global services, proxy ports and DNS, the global secret store, and
for each live project its env format and key, tracked files, ignore rules, agent integrations
and (Apple Silicon) native preflight. Prints a one-screen summary, the projects with findings
(worktrees folded under their project) and a plan with one step per kind of change, then the
next command. Changes nothing and prints no value. Exits 1 when something blocks the upgrade.

### Options

| Option | Description |
| --- | --- |
| `--verbose` | Also list every checkout's findings and the dead registry entries (--json always has everything) |
| `--all` | Same as --verbose |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack upgrade apply`

Run the plan's apply steps for every checkout (snapshot and journal first)

### Usage

```bash
hack upgrade apply [options]
```

Checks first, then runs the plan steps marked (apply) for every checkout they cover: refreshing
outdated .hack/.gitignore files, removing group/other access from verified weak keys without changing owner bits,
and removing stale standalone agent files the hack plugin replaces
(each removal covered by the same snapshot). Before changing anything it keeps an upgrade
snapshot and writes a journal beside it with the snapshot's coverage and gaps and each checkout's
outcome. Checkouts with a blocker or a check that could not run are skipped. Prints the rollback
command. --dry-run summarizes what would change; --verbose includes file paths. Exits 1 when anything selected was not done.
After interruption, --resume <manifest> reuses that run's selection and snapshot; unexpected edits refuse.
Other-volume checkouts are skipped before writing. Select one project with --snapshot-root on its volume
to keep recovery bytes in an explicit private directory outside every Git working tree.

### Options

| Option | Description |
| --- | --- |
| `--only <fix>` | Run selected plan steps: ignore-rules, agent-integrations or env-key-permissions (comma-separated) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--dry-run` | List what would change and change nothing |
| `--resume <manifest>` | Resume the apply journal beside this explicit snapshot manifest |
| `--snapshot-root <directory>` | Keep recovery bytes in this private directory outside Git, on the selected targets' filesystem |
| `--verbose` | Also list every checkout's findings and the dead registry entries (--json always has everything) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack upgrade review`

Walk affected checkouts and explain decisions that cannot be applied safely

### Usage

```bash
hack upgrade review [options]
```

Runs a fresh read-only check, then walks the selected env/key/tracked-file findings with their reasons and checkout-specific diagnostics. Executes no fixes or printed commands.

### Options

| Option | Description |
| --- | --- |
| `--only <finding>` | Review env-secrets, env-format, env-key or tracked-files (comma-separated) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack upgrade snapshot`

Keep a private copy of the files the upgrade changes

### Usage

```bash
hack upgrade snapshot [options]
```

Copies the global Hack config, the projects registry, the encrypted secret store and its key
(when used), and each live project's .hack config, env files, env layers, .hack/.gitignore and
env key files into a private directory under ~/.hack/upgrade/snapshots (0700, files 0600).
Prints the rollback command. The manifest records paths, sizes, modes and digests, never values.

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack upgrade rollback`

Put back the files kept by an upgrade snapshot

### Usage

```bash
hack upgrade rollback [options]
```

Restores each file in the manifest with its exact bytes and mode. A file that changed since the
snapshot (or since the step that recorded it) is left as it is unless --overwrite is passed;
whatever a restore replaces or removes is kept in the snapshot directory, never deleted.
Without --rollback-manifest, lists the snapshots and changes nothing.

### Options

| Option | Description |
| --- | --- |
| `--rollback-manifest <manifest>` | The snapshot manifest to restore (from hack upgrade snapshot) |
| `--overwrite` | Also restore files that changed since the snapshot (the current copies are kept in the snapshot) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack version`

Print version

### Usage

```bash
hack version [options]
```

### Options

| Option | Description |
| --- | --- |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack help [path...]`

Show help for a command (e.g. hack help global logs)

### Usage

```bash
hack help [path...] [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `path` |  |

### Options

| Option | Description |
| --- | --- |
| `--all` | Include experimental (unsupported) commands in help output |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## Agents

## `hack mcp`

Manage MCP server integrations for coding agents

### Usage

```bash
hack mcp <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack mcp serve` | Run the MCP server over stdio |
| `hack mcp install` | Install MCP config for supported clients |
| `hack mcp print` | Print MCP config snippets |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack mcp serve`

Run the MCP server over stdio

### Usage

```bash
hack mcp serve [options]
```

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack mcp install`

Install MCP config for supported clients

### Usage

```bash
hack mcp install [options]
```

### Options

| Option | Description |
| --- | --- |
| `--bundle <directory>` | Select a verified candidate MCP bundle (requires --cli) |
| `--cli <executable>` | Pin the Hack executable used by candidate MCP tools |
| `--runtime-directory <directory>` | Select a private candidate MCP socket directory |
| `--scope <user|project>` | Write MCP config to user or project scope (default: user) |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--all` | Target all supported clients |
| `--cursor` | Target Cursor MCP config |
| `--claude` | Target Claude CLI MCP config |
| `--codex` | Target Codex MCP config |
| `--docs` | Retired: instruction injection is unavailable |
| `--agents-md` | Retired: instruction injection is unavailable |
| `--claude-md` | Retired: instruction injection is unavailable |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack mcp print`

Print MCP config snippets

### Usage

```bash
hack mcp print [options]
```

### Options

| Option | Description |
| --- | --- |
| `--bundle <directory>` | Select a verified candidate MCP bundle (requires --cli) |
| `--cli <executable>` | Pin the Hack executable used by candidate MCP tools |
| `--runtime-directory <directory>` | Select a private candidate MCP socket directory |
| `--scope <user|project>` | Write MCP config to user or project scope (default: user) |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--all` | Target all supported clients |
| `--cursor` | Target Cursor MCP config |
| `--claude` | Target Claude CLI MCP config |
| `--codex` | Target Codex MCP config |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack setup`

Explicit opt-in skills and MCP; legacy automation is retired

### Usage

```bash
hack setup <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack setup tmux` | Install the recommended tmux binding for hack workspaces |
| `hack setup cursor` | Retired: automatic Cursor rules are unavailable |
| `hack setup claude` | Retired: automatic Claude hooks are unavailable |
| `hack setup codex` | Install Codex skill for hack CLI usage |
| `hack setup agents` | Retired: instruction injection is unavailable |
| `hack setup sync` | Retired: automatic integration sync is unavailable |
| `hack setup migrate` | Migrate standalone skills to the hack plugin; preserve Cursor rules |
| `hack setup mcp` | Install MCP configs for hack CLI usage (no-shell only) |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack setup tmux`

Install the recommended tmux binding for hack workspaces

### Usage

```bash
hack setup tmux [options]
```

### Options

| Option | Description |
| --- | --- |
| `--check` | Check whether integration is installed |
| `--remove` | Remove integration files/config |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack setup cursor`

Retired: automatic Cursor rules are unavailable

### Usage

```bash
hack setup cursor [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--global` | Use global (user) scope instead of project scope |
| `--check` | Check whether integration is installed |
| `--remove` | Remove integration files/config |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack setup claude`

Retired: automatic Claude hooks are unavailable

### Usage

```bash
hack setup claude [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--global` | Use global (user) scope instead of project scope |
| `--check` | Check whether integration is installed |
| `--remove` | Remove integration files/config |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack setup codex`

Install Codex skill for hack CLI usage

### Usage

```bash
hack setup codex [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--global` | Use global (user) scope instead of project scope |
| `--check` | Check whether integration is installed |
| `--remove` | Remove integration files/config |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack setup agents`

Retired: instruction injection is unavailable

### Usage

```bash
hack setup agents [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--all` | Target all supported clients |
| `--agents-md` | Target AGENTS.md |
| `--claude-md` | Target CLAUDE.md |
| `--check` | Check whether integration is installed |
| `--remove` | Remove integration files/config |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack setup sync`

Retired: automatic integration sync is unavailable

### Usage

```bash
hack setup sync [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--global` | Use global (user) scope instead of project scope |
| `--all-scopes` | Target both project and global (user) scopes |
| `--install-missing` | Retired compatibility flag; sync always refuses |
| `--check` | Check whether integration is installed |
| `--remove` | Remove integration files/config |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack setup migrate`

Migrate standalone skills to the hack plugin; preserve Cursor rules

### Usage

```bash
hack setup migrate [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--global` | Migrate user-scope files under HOME instead of the project |
| `--all-scopes` | Migrate both project and user-scope files |
| `--claude` | Limit to Claude Code files (default: all clients) |
| `--codex` | Limit to Codex files (default: all clients) |
| `--cursor` | Limit to Cursor files (default: all clients) |
| `--skip-plugin-check <clients>` | Treat the plugin as verified for these comma-separated clients (claude, codex, cursor, or all) after checking it loads yourself |
| `--apply` | Remove the previewed Hack-owned standalone files after backing them up (default: read-only preview) |
| `--rollback-manifest <manifest>` | Restore the exact files recorded in a migration backup manifest |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack setup mcp`

Install MCP configs for hack CLI usage (no-shell only)

### Usage

```bash
hack setup mcp [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--global` | Use global (user) scope instead of project scope |
| `--all` | Target all supported clients |
| `--cursor` | Target Cursor integration |
| `--claude` | Target Claude integration |
| `--codex` | Target Codex integration |
| `--check` | Check whether integration is installed |
| `--remove` | Remove integration files/config |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack agent`

Agent utilities

### Usage

```bash
hack agent <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack agent prime` | Print retirement notice for legacy agent hooks |
| `hack agent patterns` | Print agent init patterns guide |
| `hack agent init` | Print agent init prompt |
| `hack agent onboard` | Print the project onboarding prompt (agent-assisted setup) |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack agent prime`

Print retirement notice for legacy agent hooks

### Usage

```bash
hack agent prime [options]
```

### Options

| Option | Description |
| --- | --- |
| `--check` | Deprecated compatibility flag; prints only the legacy-hook retirement notice |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack agent patterns`

Print agent init patterns guide

### Usage

```bash
hack agent patterns [options]
```

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack agent init`

Print agent init prompt

### Usage

```bash
hack agent init [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--client, -c <cursor|claude|codex|print>` | Open init prompt in an agent client (or print) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack agent onboard`

Print the project onboarding prompt (agent-assisted setup)

### Usage

```bash
hack agent onboard [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## Secrets & env

## `hack secrets`

Manage secrets in OS keychain (Bun.secrets)

### Usage

```bash
hack secrets <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack secrets set [name]` | Store a secret |
| `hack secrets get [name]` | Print a secret (exit 1 if missing) |
| `hack secrets delete [name]` | Delete a stored secret |
| `hack secrets retire-store` | Move an encrypted secret store whose key is gone aside (reversible) |

### Options

| Option | Description |
| --- | --- |
| `--service <service>` | Override Bun.secrets service name (default: hack-cli) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack secrets set [name]`

Store a secret

### Usage

```bash
hack secrets set [name] [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `name` |  |

### Options

| Option | Description |
| --- | --- |
| `--service <service>` | Override Bun.secrets service name (default: hack-cli) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack secrets get [name]`

Print a secret (exit 1 if missing)

### Usage

```bash
hack secrets get [name] [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `name` |  |

### Options

| Option | Description |
| --- | --- |
| `--service <service>` | Override Bun.secrets service name (default: hack-cli) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack secrets delete [name]`

Delete a stored secret

### Usage

```bash
hack secrets delete [name] [options]
```

Asks for confirmation before deleting. Without a TTY (or with HACK_NO_INTERACTIVE / --no-interactive)
the deletion is refused with E_INTERACTIVE_REQUIRED unless --yes is passed.

### Arguments

| Arg | Description |
| --- | --- |
| `name` |  |

### Options

| Option | Description |
| --- | --- |
| `--service <service>` | Override Bun.secrets service name (default: hack-cli) |
| `--yes` | Confirm the deletion without prompting (required without a TTY or with HACK_NO_INTERACTIVE) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack secrets retire-store`

Move an encrypted secret store whose key is gone aside (reversible)

### Usage

```bash
hack secrets retire-store [options]
```

For an encrypted_file (or cloud shim) store that hack doctor reports with a missing or wrong key.
Moves the store into a new directory <store>.retired-<UTC time>/ beside it: nothing is deleted, read or printed,
and the key file is left alone. It prints how to put the store back. The store is the one this project
selects (--path or the current directory), or the global one outside a project. Refused for a store that
opens with the key in use, that another registered project's key still opens, or that is unreadable for
another reason. HACK_SECRETS_FILE_KEY set in another shell cannot be inspected, so retiring needs --allow-unchecked:
pass it once you have confirmed no shell for a project that selects the store sets it (it also covers registered
projects that could not be checked). Without a TTY (or with
HACK_NO_INTERACTIVE / --no-interactive) it is refused with E_INTERACTIVE_REQUIRED unless --yes is passed.

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--yes` | Confirm moving the store aside without prompting (required without a TTY or with HACK_NO_INTERACTIVE) |
| `--allow-unchecked` | Accept what cannot be checked: a HACK_SECRETS_FILE_KEY set in another shell for a project that selects the store, and registered projects that could not be checked. Retiring needs it; a key known to open the store still refuses |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## Integrations

## `hack env`

Set project env vars and local secrets

### Usage

```bash
hack env <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack env migrate` | Preview, resume or undo project env migration; cleanup is a separate later step |
| `hack env list` | List env names, scopes, layers and set state |
| `hack env protect [keys...]` | List plaintext keys, or encrypt chosen keys in their existing layers |
| `hack env fix-perms` | Tighten permissions on project env files to 0600 |
| `hack env get <key>` | Print one resolved env value without an added newline |
| `hack env explain <key>` | Explain a resolved env value without revealing it |
| `hack env apply` | Recreate services with their resolved env |
| `hack env add [key] [value]` | Add or update an env value |
| `hack env set [key] [value]` | Alias for env add |
| `hack env hydrate` | Import many values into the machine-local env layer at once |
| `hack env materialize` | Write a compatibility .env file from the selected overlay |
| `hack env exec [command...]` | Run a host command with project env injected |
| `hack env shell` | Open a host shell with project env injected |
| `hack env unset [key]` | Remove an env value from the canonical config |
| `hack env overlay` | List or create env overlays |
| `hack env backend` | Manage env/secret storage backend strategy |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env migrate`

Preview, resume or undo project env migration; cleanup is a separate later step

### Usage

```bash
hack env migrate [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--json` | Output JSON (machine-readable) |
| `--apply` | Apply the previewed migration with a snapshot and resumable journal |
| `--cleanup` | Preview later legacy cleanup; combine with --apply only after migration has completed |
| `--rollback-manifest <manifest>` | Restore the migration snapshot, refusing changes made afterward |
| `--accept-tracked-env-changes` | Consent to the displayed edits or removals of Git-tracked legacy env files |
| `--preserve-changes` | With rollback, restore originals and retain later edits privately in the snapshot |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env list`

List env names, scopes, layers and set state

### Usage

```bash
hack env list [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--json` | Output JSON (machine-readable) |
| `--show-values` | Reveal resolved values only in an interactive terminal |
| `--show-secrets` | Alias for --show-values (interactive terminal only) |
| `--plaintext-values` | With --json, include values of plaintext entries only; secret values are never included (safe for pipes) |
| `--service <global|service>` | Target scope (global or a discovered service name) |
| `--key-file <path>` | Use this project env key file for this run instead of key discovery (pass a path, never the key) |
| `--key-env <NAME>` | Use the key held by the environment variable NAME for this run instead of key discovery (pass the NAME, never the key) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env protect [keys...]`

List plaintext keys, or encrypt chosen keys in their existing layers

### Usage

```bash
hack env protect [keys...] [options]
```

With no keys, list names, scopes and layers only. With keys, encrypt each matching plaintext entry in this checkout without moving it. An unqualified key selects every scope; scope.KEY or --service selects one scope. Omit --env to cover all overlays. Files commit independently, so retry after a partial failure.

### Arguments

| Arg | Description |
| --- | --- |
| `keys` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--service <global|service>` | Target scope (global or a discovered service name) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env fix-perms`

Tighten permissions on project env files to 0600

### Usage

```bash
hack env fix-perms [options]
```

Set mode 0600 on group/other-readable machine-local env layers, plaintext .hack/.env* files, and generated env/override files in .hack/ owned by the current user. Changes file permissions only and leaves file contents, .gitignore, symlinks, and adoption-pinned overrides untouched.

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env get <key>`

Print one resolved env value without an added newline

### Usage

```bash
hack env get <key> [options]
```

Read one global or service value without starting a runtime. Empty values succeed; missing values fail. Omit --env to use the configured default, or use --env default for base layers. Plaintext is written only to stdout; errors go to stderr.

### Arguments

| Arg | Description |
| --- | --- |
| `key` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--service <global|service>` | Target scope (global or a discovered service name) |
| `--key-file <path>` | Use this project env key file for this run instead of key discovery (pass a path, never the key) |
| `--key-env <NAME>` | Use the key held by the environment variable NAME for this run instead of key discovery (pass the NAME, never the key) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env explain <key>`

Explain a resolved env value without revealing it

### Usage

```bash
hack env explain <key> [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `key` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--json` | Output JSON (machine-readable) |
| `--service <global|service>` | Target scope (global or a discovered service name) |
| `--target <host|compose>` | Env view for host commands (default: host rewrites container-oriented addresses for local host execution) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env apply`

Recreate services with their resolved env

### Usage

```bash
hack env apply [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--branch <name>` | Run against a branch-specific instance (compose name + hostnames) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--json` | Output JSON (machine-readable) |
| `--service <global|service>` | Target scope (global or a discovered service name) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env add [key] [value]`

Add or update an env value

### Usage

```bash
hack env add [key] [value] [options]
```

Non-secret values may be passed as arguments. For secrets, pipe the value with --value-stdin (for example `<secret-source> \| hack env add API_TOKEN --secret --value-stdin`) or omit the value in a terminal to use the hidden prompt, so the value never appears in argv, shell history, or process listings.

### Arguments

| Arg | Description |
| --- | --- |
| `key` |  |
| `value` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--secret` | Store value as an encrypted secure entry |
| `--allow-secret-argv` | Accept a secret value passed as an argument without the shell-history warning |
| `--value-stdin` | Read the value from piped stdin (max 64 KiB, one trailing newline stripped) so it never appears in argv or shell history |
| `--local` | Write to the worktree-local env override file instead of the shared repo env file |
| `--service <global|service>` | Target scope (global or a discovered service name) |
| `--key-file <path>` | Use this project env key file for this run instead of key discovery (pass a path, never the key) |
| `--key-env <NAME>` | Use the key held by the environment variable NAME for this run instead of key discovery (pass the NAME, never the key) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env set [key] [value]`

Alias for env add

### Usage

```bash
hack env set [key] [value] [options]
```

Same value rules as `hack env add`: pipe secrets with --value-stdin or use the hidden prompt instead of passing them as arguments. With --ref, `hack env set --ref KEY=<reference>` stores a reference to a secret in an outside secret store instead of a value.

### Arguments

| Arg | Description |
| --- | --- |
| `key` |  |
| `value` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--secret` | Store value as an encrypted secure entry |
| `--ref` | Store the value as a reference to a secret in an outside secret store, such as op://vault/item/field, instead of as a value. Checks the form only; contacts no provider |
| `--allow-secret-argv` | Accept a secret value passed as an argument without the shell-history warning |
| `--value-stdin` | Read the value from piped stdin (max 64 KiB, one trailing newline stripped) so it never appears in argv or shell history |
| `--local` | Write to the worktree-local env override file instead of the shared repo env file |
| `--service <global|service>` | Target scope (global or a discovered service name) |
| `--key-file <path>` | Use this project env key file for this run instead of key discovery (pass a path, never the key) |
| `--key-env <NAME>` | Use the key held by the environment variable NAME for this run instead of key discovery (pass the NAME, never the key) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env hydrate`

Import many values into the machine-local env layer at once

### Usage

```bash
hack env hydrate [options]
```

Reads KEY=value entries from piped stdin or --file (never from arguments) and writes them, in one atomic commit, to the worktree-local env file (`hack.env.local.yaml`, or `hack.env.<overlay>.local.yaml` with --env). Tracked env files are never written. Repeating an import with the same values changes nothing; other local entries are kept. Values are never printed.

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--json` | Output JSON (machine-readable) |
| `--secret` | Store value as an encrypted secure entry |
| `--service <global|service>` | Target scope (global or a discovered service name) |
| `--file <path>` | Read entries from this file (or a pipe such as <(producer)) instead of stdin |
| `--format <env|json>` | Input format: KEY=value lines (env, default) or one JSON object of string values (json) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env materialize`

Write a compatibility .env file from the selected overlay

### Usage

```bash
hack env materialize [options]
```

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--service <global|service>` | Target scope (global or a discovered service name) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env exec [command...]`

Run a host command with project env injected

### Usage

```bash
hack env exec [options] [command...]
```

Everything from `<command>` on is passed to the command unchanged, including flags such as `--version` or `--help`. Put Hack options before it; a leading `--` is optional.

Inject the selected Hack env overlay directly into a one-off host command without materializing .hack/.env. To inspect a value, prefer `printenv KEY` or `sh -lc 'printf "%s\n" "$KEY"'`; `echo $KEY` expands in your current shell before Hack injects env.

### Arguments

| Arg | Description |
| --- | --- |
| `command` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--service <global|service>` | Target scope (global or a discovered service name) |
| `--target <host|compose>` | Env view for host commands (default: host rewrites container-oriented addresses for local host execution) |
| `--shell <command>` | Run a shell command string via /bin/sh -lc after env injection so `$VAR` expansion happens inside the child shell |
| `--timeout <seconds>` | Bound a non-TTY host command; terminate its process group and return 124 on expiry |
| `--lifetime <command|persistent>` | Declare intended lifetime for diagnostics (default: command; does not detach) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env shell`

Open a host shell with project env injected

### Usage

```bash
hack env shell [options]
```

Start an interactive host shell with the selected Hack env overlay injected into the process environment.

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--service <global|service>` | Target scope (global or a discovered service name) |
| `--target <host|compose>` | Env view for host commands (default: host rewrites container-oriented addresses for local host execution) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env unset [key]`

Remove an env value from the canonical config

### Usage

```bash
hack env unset [key] [options]
```

### Arguments

| Arg | Description |
| --- | --- |
| `key` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--local` | Write to the worktree-local env override file instead of the shared repo env file |
| `--service <global|service>` | Target scope (global or a discovered service name) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env overlay`

List or create env overlays

### Usage

```bash
hack env overlay <subcommand> [options]
```

An overlay is a named layer, .hack/hack.env.<name>.yaml, selected with --env <name>. Its machine-local layer, .hack/hack.env.<name>.local.yaml, stays ignored by git.

### Subcommands

| Command | Summary |
| --- | --- |
| `hack env overlay list` | List every env overlay of the project (names and paths only) |
| `hack env overlay add <name>` | Create an empty env overlay file |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack env backend`

Manage env/secret storage backend strategy

### Usage

```bash
hack env backend <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack env backend status` | Show configured env/secret backend strategy |
| `hack env backend use <backend>` | Select env/secret backend strategy |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## `hack host`

Run host-side commands with project env injected

### Usage

```bash
hack host <subcommand> [options]
```

Use hack host when a command should run on your host machine, not inside the compose network, but still needs Hack-resolved env and host-local rewrites.

### Subcommands

| Command | Summary |
| --- | --- |
| `hack host ps` | Inspect host command lifetimes, CPU and lifecycle ownership (read-only) |
| `hack host exec [command...]` | Run a host command with project env injected |
| `hack host shell` | Open a host shell with project env injected |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack host ps`

Inspect host command lifetimes, CPU and lifecycle ownership (read-only)

### Usage

```bash
hack host ps [options]
```

### Options

| Option | Description |
| --- | --- |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--json` | Output JSON (machine-readable) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack host exec [command...]`

Run a host command with project env injected

### Usage

```bash
hack host exec [options] [command...]
```

Everything from `<command>` on is passed to the command unchanged, including flags such as `--version` or `--help`. Put Hack options before it; a leading `--` is optional.

Run a one-off command on the host with the selected Hack env overlay injected. Use --scope when you want service-scoped values without running inside that service container. To inspect a value, prefer `printenv KEY` or `sh -lc 'printf "%s\n" "$KEY"'`; `echo $KEY` expands in your current shell before Hack injects env.

### Arguments

| Arg | Description |
| --- | --- |
| `command` |  |

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--scope <global|service>` | Resolve values for one env scope while still running the command on the host |
| `--service <global|service>` | Same as --scope: the name `hack env` commands use |
| `--target <host|compose>` | Env view for host commands (default: host rewrites container-oriented addresses for local host execution) |
| `--shell <command>` | Run a shell command string via /bin/sh -lc after env injection so `$VAR` expansion happens inside the child shell |
| `--timeout <seconds>` | Bound a non-TTY host command; terminate its process group and return 124 on expiry |
| `--lifetime <command|persistent>` | Declare intended lifetime for diagnostics (default: command; does not detach) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack host shell`

Open a host shell with project env injected

### Usage

```bash
hack host shell [options]
```

Start an interactive host shell with the selected Hack env overlay injected. Use --scope when you want service-scoped values without running inside that service container.

### Options

| Option | Description |
| --- | --- |
| `--path, -p <dir>` | Run a project command against a repo path (overrides cwd search) |
| `--project <name>` | Target a registered project by name (from ~/.hack/projects.json) |
| `--env <name|base|default>` | Select an env overlay by name, or use 'base' or 'default' for base layers only; omitted selection follows the command's documented behavior |
| `--scope <global|service>` | Resolve values for one env scope while still running the command on the host |
| `--service <global|service>` | Same as --scope: the name `hack env` commands use |
| `--target <host|compose>` | Env view for host commands (default: host rewrites container-oriented addresses for local host execution) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## Extensions

## `hack x [args...]`

Run extension commands

### Usage

```bash
hack x [options] [args...]
```

Everything from `<args>` on is passed to the command unchanged, including flags such as `--version` or `--help`. Put Hack options before it; a leading `--` is optional.

Usage:
  hack x list
  hack x <namespace> help
  hack x <namespace> <command> [args...]

Extension commands accept their own flags and arguments.
Use `hack x <namespace> help` to see available commands.

### Arguments

| Arg | Description |
| --- | --- |
| `args` |  |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## Fun

## `hack the`

Crash override

### Usage

```bash
hack the <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack the planet` | Crash override |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack the planet`

Crash override

### Usage

```bash
hack the planet [options]
```

### Options

| Option | Description |
| --- | --- |
| `--variant <cut|mash|cycle|random>` | Animation variant (default: cycle) |
| `--loop` | Loop until Ctrl+C (default: true) |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |


## Experimental (unsupported)

These commands are source-available but outside the supported Hack CLI contract. They are hidden from default `hack --help` (see them with `hack help --all`) and print a warning when invoked.

- `hack dispatch` — Unsupported: run branch-scoped jobs on remote nodes
- `hack gateway` — Unsupported: manage the remote control plane entrypoint
- `hack node` — Unsupported: manage remote execution nodes
- `hack remote` — Unsupported: guided remote access and gateway helpers

## Internal

## `hack internal`

Manage hack-managed internal overrides

### Usage

```bash
hack internal <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack internal extra-hosts` | Manage internal Compose extra_hosts |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |

## `hack internal extra-hosts`

Manage internal Compose extra_hosts

### Usage

```bash
hack internal extra-hosts <subcommand> [options]
```

### Subcommands

| Command | Summary |
| --- | --- |
| `hack internal extra-hosts set <hostname> <target>` | Set an internal extra_hosts entry |
| `hack internal extra-hosts unset <hostname>` | Remove an internal extra_hosts entry |
| `hack internal extra-hosts list` | List internal extra_hosts entries |

### Options

| Option | Description |
| --- | --- |
| `--no-interactive` | Never prompt: apply documented defaults or fail with E_INTERACTIVE_REQUIRED (also via HACK_NO_INTERACTIVE=1) |
| `--help, -h` | Show help |
| `--version, -v` | Show version |
