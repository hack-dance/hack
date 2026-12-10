---
name: hack-env
description: >
  Inspect and change Hack-managed env values, overlays and worktree-local overrides without
  exposing secret values. Trigger when asked to explain where an env value comes from; list, get
  or set an env value; select or compare env overlays; write a worktree-local env override; run a
  host command with managed env; refresh a service after an env change; or check a project env key
  or its format.
---

# Hack env

## Env composition

- Layer order: `.hack/hack.env.default.yaml`, the selected `.hack/hack.env.<overlay>.yaml`, then worktree-local `.hack/hack.env.local.yaml` and `.hack/hack.env.<overlay>.local.yaml`; service values override `global`, and host commands apply `host` values last.
- `hack.env*.local.yaml` files are local-only, can contain plaintext and must not be committed. Check existing file permissions and Git tracking; ignore rules do not untrack a file already in Git.
- `hack env list` hides every value by default, including plaintext values migrated from a v4 `.hack/.env`; JSON contains metadata without values too. Prefer this inventory or `hack env explain` when checking configuration without exposing values.
- Omit `--env` to use the configured default overlay; `--env base` (or `default`/`none`) selects base layers only, the same on every command. An overlay name grants no production authority and no network or instance isolation.
- Use `hack env explain <KEY> --env <overlay> --service <service>` for provenance without the value; `hack env get <KEY>` and `hack secrets get <name>` print plaintext. Use them only when the value itself is explicitly needed, and treat their output as secret.
- Generated env and override files (such as `.hack/.env` and `.hack/.internal/compose.env.override.yml`) may hold decrypted or runtime values — do not read them; use `hack env explain` instead.
- Store a secret by piping it: `<secret-source> | hack env add <KEY> --service <service> --secret --value-stdin` (or the hidden prompt in a terminal); never pass secret values as command arguments, where shell history and process listings expose them.
- Running containers keep the env they were created with; after an env change, refresh with `hack env apply --service <service>` or `hack restart`.
- Accepted flags, injection timing and refresh path per command: the command and delivery matrix in Hack's env guide, `https://hack.foo/docs/v5/env`.

## Env commands

- `hack env list --env <overlay> --service <service>` shows names, scope, source layer and set/unset state without values; add `--json` for metadata. Plaintext values are hidden too, including migrated entries. Modern metadata inspection does not require the decryption key.
- `hack env set <key> <value> --local` writes a non-secret value to the worktree-local override file for the selected overlay; drop `--local` only when the request covers the shared, committed overlay.
- `hack env exec --env <overlay> --service <service> -- <cmd...>` runs one host command with the resolved env injected; use `hack env exec --env <overlay> --shell '<command>'` when `$VAR` must expand inside the child shell, and add `--timeout <seconds>` to bound a non-TTY job.
- `hack env apply --env <overlay> --service <service>` recreates that one service so it picks up changed values.

## Env safety

- A secret value never goes in command arguments or agent prompts. Store one with `hack env set <key> --secret` and no value, which the user runs in their own terminal and answers at its hidden prompt.
- Generated env and override files (such as `.hack/.env` and `.hack/.internal/compose.env.override.yml`) may hold decrypted or runtime values — do not read them; use `hack env explain` instead.
- `hack env protect` lists plaintext key names without values; `hack env protect KEY...` encrypts matching entries in their existing scopes and overlays. It does not move values or remove legacy compatibility copies. `--env` and `scope.KEY` narrow the conversion. `hack env add KEY --secret` and `hack env set KEY --secret` refuse positional values; use `--value-stdin` or the hidden prompt. Never use the unsafe `--allow-secret-argv` compatibility flag for real secrets. `hack env get`, `hack secrets get` and interactive `hack env list --show-values` are plaintext sinks: run them only when the user asks for the value itself, never to check that a key exists, and do not repeat their output in replies, logs or files.

## Project env key

- The first `--secret` value in a project creates its key file, `.hack.secret.key`. Never print, commit or copy the key into chat; `hack doctor` reports its state and format without the key.
- A project started on v5 gets a key that begins with `hack-env-key-v2:`. Its secrets are stored as `v2:...` values, and an env file that holds one has `version: 2` and an `id` line. Keep both lines.
- A `v2:` secret opens only in the layer file, scope and variable name it was written for. Copy the whole env file, never a single encrypted value, and re-enter a secret with `hack env set <key> --secret` to move it.
- Hack v4 cannot read a `version: 2` env file, so everyone who shares that project needs v5. An existing project keeps its legacy key and its `v1:...` secrets, which v4 still reads; nothing converts them.
- `hack doctor` names the format in its env key check: `key format: v2`, `key format: legacy` or `key format: legacy text`. A v2 key and a legacy key do not open each other's values.
- If the key is missing, copy the original from a checkout that has it; a new key cannot decrypt existing values.
- Use another key for one run with `--key-file <path>` or `--key-env <NAME>` on `hack env list`, `get`, `add` and `set`. Pass a path or a variable name, never the key itself.
