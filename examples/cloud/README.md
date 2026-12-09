# Cloud environment setup files

Copyable setup files for running a Hack project in a cloud agent sandbox or on
another Linux machine. Each folder matches one page of the v5 guide
[Run a project on another machine or in a cloud agent sandbox](../../docs/versions/v5/guides/cloud-environments.md),
which says where the files go, what was run and where.

| Folder | Environment | Copy into your repository |
| --- | --- | --- |
| `linux-docker/` | Any Linux machine with Docker (also boat.dev) | `hack-up.sh`, run from the project directory |
| `dev-containers/` | Dev containers and Codespaces | `.devcontainer/` |
| `cursor/` | Cursor cloud agents | `.cursor/` |
| `claude-code/` | Claude Code on the web | `.claude/` (merge `settings.json` into yours) |
| `codex/` | OpenAI Codex cloud | `hack-setup.sh` as the Install script, `agents-md-section.md` as a section of `AGENTS.md` |
| `daytona/` | Daytona | `Dockerfile` for the snapshot, `hack-start.sh` after each start |

Until Hack 5.0 is stable, every script installs the v5 prerelease
`5.0.0-next.34` as `hack-next` under `~/.hack-next`. Each script ends with a
one-line health check.
