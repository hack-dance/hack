---
name: hack-branches
description: >
  Run parallel branch instances of a Hack project with `--branch <name>` and manage their aliases
  with `hack branch`. Trigger when asked to run two versions of a project side by side; start,
  open, tail or stop a branch instance; review a pull request in its own instance; or add, list,
  open or remove a branch alias.
---

# Hack branch instances

## Branch instances (parallel envs)

- Use a branch instance when you need two versions running at once (PR review, experiments, migrations) or want to keep a stable environment while testing another branch.
- Target one with `--branch <name>` (for example: `hack up --branch <name> --detach`). It works on up, down, restart, ps, open, logs, run, exec, doctor, `config show`, `data`, `files` and `commands`.
- Use the same `--branch <name>` for later commands. See Linked git worktrees for when Hack can infer the branch.
- Containers in Compose-format and native-format projects, on both engines, receive `HACK_RUNTIME_METADATA` plus `HACK_DEV_URL`, `HACK_ALIAS_URL`, and current-service URL fields derived from effective routes; explicit project env and authored env values win. Use Compose DNS for internal traffic and this metadata for browser-facing links, OAuth callbacks, and webhooks.

## Branch aliases

- Aliases are entries in `.hack/hack.branches.json`; `hack up --branch <name>` records or refreshes its entry automatically.
- `hack branch add <name> --note <text>` registers one ahead of time, and `hack branch list` shows each alias with its note and last use.
- `hack branch open <name>` opens that branch's routed host; `hack branch open <name> --prefer <auto|alias|dev>` selects which host.
- `hack branch remove <name>` deletes only the alias entry and leaves any running instance alone; stop the instance with `hack down --branch <name>`.

## Linked git worktrees (optional)

- Secret key inherits from the primary checkout automatically through the shared git common dir; set `HACK_ENV_SECRET_KEY` for CI or detached environments.
- With a Compose file, `hack up` in a linked worktree uses the checked-out branch by default. A detached linked worktree needs `--branch <name>`. Set `worktree.auto_branch=false` to use the base instance by default.
- For a native-format project on the native engine, use `hack up --branch <name>` even in a linked worktree. Without `--branch`, Hack selects the base instance and refuses a route that resolves to the worktree branch.
- Before `hack up` or `hack restart` auto-targets a new branch instance, Hack warns when the same worktree already owns a non-terminal instance; pass `--branch <name>` to make the target explicit.
- Implicit `hack down` retargets a uniquely owned same-checkout runtime after a Git branch rename, including Created and stopped containers; when multiple runtimes belong to the checkout, pass `--branch <name>` explicitly.
- `hack doctor` flags divergent secret keys and dev_host collisions across checkouts.
