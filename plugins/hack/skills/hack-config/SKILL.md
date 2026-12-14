---
name: hack-config
description: >
  Check and read a Hack project's config files in either format (Compose format, or the native
  format with `schema_version`) and change settings with `hack config`. Trigger when asked to
  validate a project config; tell which config format a project uses; read or set a config
  setting; preview a conversion to the native format; or check which env names a native-format
  project still lacks.
---

# Hack project config

## Project file formats

- A project is in one of two formats. Native format (default for `hack init`): one `.hack/hack.config.json` declares services, routes and settings. Compose format (`hack init --compose`, legacy): `.hack/docker-compose.yml` declares the services and `.hack/hack.config.json` holds settings only.
- Tell them apart by the top-level `schema_version` key in `.hack/hack.config.json`: present means native format; absent means the legacy settings file, which keeps working. `.hack/hack.project.json` is the earlier name of the native-format file and is still read.
- The format is not the engine. Either engine (`runtime.engine`: `compose` or `native`) can be selected for either format, but not every project starts on both; `hack config validate` checks either format, and `hack doctor --native-preflight` says what stops a Compose-format project from starting on the native engine.
- A native-format file stands alone. Hack refuses project commands with `E_NATIVE_PROJECT_CONFLICT` when it sits beside an authored `docker-compose.yml`, a second native file, or a legacy config.
- Check which format a project uses before editing it. Do not convert a project between formats, or hand-write a `schema_version`, unless the request asks for it.

## Config commands

- `hack config validate` checks the project's configuration in either format without decrypting env secrets, writing state or starting anything; add `--json` for a machine-readable result, whose `kind` is `compose` for a Compose-format project. Run it after every config edit.
- `hack config validate --file <path>` validates one native-format document alone, without discovery or local overrides. `hack config validate --stdin --json` checks a Compose config patch read from stdin.
- `hack config get <key>` and `hack config set <key> <value>` read and write single settings of a Compose-format project; add `--global` for `~/.hack/hack.config.json`. In a native-format project they work for `runtime.engine` only: edit other fields in the file and run `hack config validate`. `hack config get runtime.engine --json` reports the configured and active engine.
- `hack config show --json` reports a Compose-format project's config, layers, routes and env provenance; `--branch <name>` and `--env <overlay>` select the instance and overlay.
- `hack config plan --json` reports, for a native-format project, which managed env names each service or job still lacks (`missing_env_references`, names only). It exits nonzero when a required reference is unresolved, never decrypts values, and does not establish that the project can start. A Compose-format project is refused with `E_NATIVE_PROJECT_UNSUPPORTED`.
- `hack config import --dry-run --json` previews converting a Compose-format project (`hack.config.json` plus `docker-compose.yml`) to the native format, with field mappings and refusals. It requires `--dry-run` and writes nothing.
- `hack config adopt --dry-run --json` previews switching a stopped, verified Compose instance to the native format with its existing data volumes. Without `--dry-run` it changes the project's files, so run it only on an explicit request; `--rollback` restores the held originals and `--recover` repairs an interrupted adoption. It needs the Compose engine.
- `hack config apply --json` applies a Compose config patch from stdin (it requires `--json`); check the same patch first with `hack config validate --stdin --json`.
