# Prerequisite detection matrix

Before some commands run, Hack checks local prerequisites and guides you to the
fix. The checks and the command groups below come from `src/cli/prerequisites.ts`.

## Checks

| Check | Domain | Meaning | Guidance |
| --- | --- | --- | --- |
| `docker_cli` | Docker | The Docker CLI is installed and on PATH | Install Docker Desktop or OrbStack |
| `docker_daemon` | Docker | The Docker engine is reachable (`docker info`) | Start the backend, or run `hack global install` |
| `global_bootstrap` | Global | `hack global install` has generated the `~/.hack` stack files | Run `hack global install` |
| `global_services` | Global | Routing, logging and Caddy-managed services are reachable | Run `hack global up` (or `hack global install` when bootstrap is missing) |
| `mux_backend` | Sessions | `sessions.mux` resolves to an installed tmux | Install tmux, or set `sessions.mux` to a valid value |
| `tmux_binary` | Sessions | tmux is on PATH for session commands | Install tmux; then `hack setup tmux` can add the picker binding |

## Command groups

| Commands | Checks |
| --- | --- |
| `hack global install` | `docker_cli`, `docker_daemon`, `mux_backend` |
| `hack global up`, `status`, `logs`, `logs-reset` | `global_bootstrap`, `docker_cli`, `docker_daemon` |
| `hack global down` | `docker_cli`, `docker_daemon` |
| `hack global ca`, `hack global trust` | `global_bootstrap`, `docker_cli`, `docker_daemon`, `global_services` |
| `hack up`, `down`, `restart`, `ps`, `run`, `tui`, `projects prune` | `docker_cli`, `docker_daemon` |
| `hack up`, `hack restart` | `mux_backend` |
| `hack status`, `hack projects` | `docker_cli`, `docker_daemon` |
| `hack open` | `global_services` |
| `hack logs` | `docker_cli`, `docker_daemon`, `global_services` |
| `hack logs --loki`, `hack logs --query` | `global_services` |
| `hack logs --compose` | `docker_cli`, `docker_daemon` |
| `hack session` and its subcommands | `tmux_binary` |

`hack doctor` also reports project-runtime hygiene. For missing registry entries
or orphaned runtime containers it points to `hack projects prune`. When a
materialized `.hack/.env` is stale or its state file is missing, it points to
`hack env materialize`.
