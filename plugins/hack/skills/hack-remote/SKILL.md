---
name: hack-remote
description: >
  Prepare and verify an existing Hack project on a fresh remote development
  machine, in a cloud agent sandbox such as Codex Cloud, or in a managed CI
  container. Use for installing the selected Hack CLI, supplying an env key
  securely, running commands with managed env where no containers can run,
  writing a cloud start skill, and starting the project's services where
  Docker is available.
---

# Prepare a Hack project remotely

Start with the existing repository and the requested development workflow. Reuse its Hack configuration, runtime pins, lockfiles, and documented start commands. Installing this plugin does not install Hack, provide credentials, provision a machine, or make a local MCP connection available in a cloud task.

## Two tiers: env-only first, the full stack only with Docker

**Env-only works in any sandbox.** It needs the `hack` executable and the project env key, and no container engine:

- `hack host exec --env base -- <command>` gives one command the project's managed env, private registry tokens included, without writing a secret to a shell profile or a file. `--env base` uses the base layers only; name an overlay to add it, and add `--scope <service>` for service-scoped values.
- `hack env explain <key>` checks where a value comes from and whether it resolves, without showing it.
- Use this tier to install locked dependencies that need a private registry token, and to run tests, type checks and code generation that need no services.

**The full stack needs a container engine.** Run `docker info` first. Only when it passes: `hack up -d --no-interactive`, then `hack ps`. Check readiness with `hack exec <service> -- <health check>`, which needs no routing or DNS. Read logs with `hack logs <service> --compose --no-follow`, which needs no logging stack. Run `hack down` only for a stack this task started. When `docker info` fails, say what is missing and carry on with the env-only tier.

## Identify the target and selected CLI

1. Establish the authorized machine or cloud environment, checkout, intended branch, non-production env overlay, and success check. Infer these from the request and repository when possible. Ask only for missing information that blocks correct execution. Creating cloud resources, publishing/sharing a cloud environment, changing production, and privileged host setup need authority for that effect.
2. Read AGENTS.md and the project's setup instructions. Inspect non-secret Hack configuration and runtime pins; never dump env files, process environments, key files, or secret values. Check `uname -s`, `uname -m`, `git status --short`, and `git rev-parse --show-toplevel` on the target itself.
3. Select an absolute CLI path and check its `--version` and `--help`. For an installed `hack-next` candidate, select that channel's `bin/hack-next` launcher. A bare candidate `hack-cli` does not select its native executor or private homes. Keep stable and candidate state separate; never silently fall back to whichever `hack` appears on PATH.

Use `hack_cli` and `project_root` below as local shell variables containing those reviewed absolute paths; they are not Hack configuration keys. Set `HACK_NO_INTERACTIVE=1` and `NO_COLOR=1` for unattended commands. An interactive requirement must fail visibly rather than wait forever.

## Install only what this target can run

- If the selected CLI is absent, pick the installer by the version the project needs, from a specific release tag. A stable release publishes `hack-install.sh` (full install to `~/.hack/bin/hack`) and the slim `hack-codex-install.sh`. A `5.0.0-next.N` prerelease publishes only `hack-next-install.sh`, which installs `~/.hack-next/bin/hack-next` beside any stable `hack`. Download the script from that exact release, inspect it, then install into dedicated paths.
- `releases/latest` is the newest stable release, whatever its major version, and never a prerelease. Before using it, read that release's tag; while it is not the major version the project needs, install the wanted version by its tag. Afterwards confirm with `--version`; for a candidate, `hack-next --manager status` shows the selected version. Do not overwrite a different channel or treat the slim installer as the `hack-next` installer.
- The slim installer accepts `HACK_INSTALL_TAG`, `HACK_INSTALL_BIN`, and `HACK_INSTALL_ASSETS`.
- Portable/slim mode (`HACK_EXECUTION_MODE=codex`) supports env resolution and `host exec`; it skips machine-wide routing, TLS, observability services, and Docker event watching. It does not install Docker, a VM provider, or project dependencies. The native engine runs on Apple Silicon macOS only. A Linux or cloud target runs Compose: stable Hack, or the Compose-only `hack-next` candidate that releases with Linux assets publish for glibc x86_64 and arm64.
- For an existing Compose workflow, verify `docker info` and `docker compose version` on the authorized target before starting services. A Docker client alone is insufficient. Use Hack to manage project services. If the engine is missing, report the requirement or perform an explicitly authorized host setup; do not switch to unsupported Hack node/gateway/dispatch commands or assume nested virtualization is available.
- A slim install provides no container engine. Without a reachable engine, Compose services cannot start and `hack up` reports `E_DOCKER_UNAVAILABLE`, but do not use `hack up` as the probe: the project's `up.before` hooks run before that check. Probe with `docker info`. These still work without an engine: `hack env explain`, `hack env list`, `hack env exec` and `hack host exec`. Report that services cannot run there; do not look for another way to start containers.
- On a machine with Docker, set the shared proxy up once before the first start: `hack config set --global proxy.bind_address 127.0.0.1`, then `hack global install --no-interactive`. The first command keeps the proxy on loopback; without it the proxy listens on every interface. The full installer offers to run `hack global install` itself, and accepts when run non-interactively, which starts the proxy on every interface first; decline that step where you can, and otherwise run these two commands straight after it.
- Install the repository's pinned toolchain and use its locked dependency command, such as `bun install --frozen-lockfile` for a Bun project. A lockfile failure requires diagnosis; do not retry with an unlocked install. Use an existing host development script when it is the project's supported portable path.

## Supply the env key without exposing it

Request `HACK_ENV_SECRET_KEY` through the target's approved secret manager or direct process injection. The user enters the value in its native secret UI, never in chat. Hack needs the real key bytes locally to decrypt the committed env; an HTTPS proxy placeholder cannot replace them. Do not print the key, pass it as a command argument, write it into a plugin, image, shell profile, or cached file, or export decrypted values for later reuse. Use non-production credentials and review the chosen command's own logging.

Current Codex Cloud uses an Install script and Start skill. Request the key as a direct environment variable, preferably a personal value scoped to the chosen environment; it is available to the task. Network secrets substitute HTTPS credentials and cannot decrypt Hack env. Keep prepared files free of keys and plaintext secrets. After approved publication, verify a fresh task. See current Cloud environments under Further reading.

Reported from a real current Codex Cloud environment on Dec 4 2026, not yet repeated in a Hack trial: `docker info` answered there, so the full stack can be possible; check `docker info` in the task instead of assuming either way. With restricted internet and the package-manager preset, a pinned Hack release downloaded through `github.com` and `release-assets.githubusercontent.com`; a project's private registry and any other binary download host must be added as custom domains.

Recommended shape: keep the install script in the repository and have the environment form only call it; keep the startup instructions in the repository's AGENTS.md or the start skill; install tools into a writable folder in the workspace and put its `bin` on PATH in each shell.

Legacy Codex Cloud secrets are setup-only and removed before the agent phase; a setup export does not persist. Do not bypass that boundary by saving the key or decrypted env in cached files. Runtime decryption needs a separately authorized injection mechanism, or the task must use a secret-free workflow. See legacy Cloud environments under Further reading.

A plugin or personal skill installed on the user's own computer does not exist in a cloud task. Cloud guidance has to live in the repository (AGENTS.md or repository skills) or in the environment's start skill. `hack setup codex`, run in the repository, writes the project-scoped `.codex/skills/hack-cli/SKILL.md` and `.codex/skills/hack-init/SKILL.md` to commit; Hack v5 writes no AGENTS.md section. Confirm the available skills in the target task.

## When cloud credentials are missing

A project whose services or lifecycle hooks need cloud access (for example a tunnel through a bastion) cannot complete a browser sign-in in a sandbox. When a hook or `hack up` fails for missing cloud credentials: check with one read-only call of the provider's own CLI, report the missing prerequisite by name, and continue with the env-only tier. Never start an interactive sign-in, and never copy a credential into the task. Workload identity (such as an OIDC connection the environment offers), a VPN or proxy-substituted HTTP secrets are set up by the user in the environment's own settings. For OIDC the workspace admin creates the connection first, since its issuer, audience and subject exist only after that, and the cloud-provider admin then creates the role; point to the platform's documentation instead of inventing steps.

## Start and verify the requested workflow

Use the selected CLI for every command. From the intended checkout, inspect resolution without exposing values:

```sh
"$hack_cli" env explain DATABASE_URL --path "$project_root" --env default --json
"$hack_cli" host exec --path "$project_root" --env default -- sh -c 'test -n "$DATABASE_URL"'
```

Replace DATABASE_URL with a declared required key name and `default` with the authorized overlay; add `--scope SERVICE` to `host exec` for service-scoped values. The boolean check proves injection, not service connectivity. Run the repository's actual test/start command through `host exec` when it uses host dependencies. `--target compose` changes the env view; it does not start a container.

When the selected runtime is ready and the project's lifecycle hooks have been reviewed for this target:

```sh
"$hack_cli" up --detach --path "$project_root" --env default --json
"$hack_cli" ps --path "$project_root" --json
```

Check an actual application endpoint or repository health command with a bounded timeout, then perform one meaningful development operation. Follow the project's approved network access and authentication flow; do not bypass provider restrictions. Report the CLI version/path, target, workflow, env overlay name, readiness result, and remaining blocker without secrets. Installation, a listed MCP server, or a running container alone does not prove the app works. Stop only resources created and owned by this task when cleanup is requested; preserve reusable caches and application data.

## Start skill template

A cloud environment that takes a start skill or start instructions (for example the current Codex Cloud form) can use this shape. Replace each `<placeholder>` from the repository; keep tools in a folder that the published filesystem retains, beside the checkout, and re-export PATH in each shell instead of editing a shell profile. Set `hack_cli` to the selected launcher (a candidate installs `hack-next`, not `hack`) and check every command against its `--version` before saving it.

````markdown
# Work in this repository

Work from the existing checkout. Each cloud task is already isolated; make a git worktree only when asked.

## Activate the tools in each shell

```sh
cd <checkout>
export PATH="<tools-dir>/bin:$PATH"
export HACK_NO_INTERACTIVE=1
hack_cli="<absolute path of the selected hack or hack-next launcher>"
"$hack_cli" --version
```

## Secrets

The environment injects the Hack env key as an environment variable. Use Hack to resolve tokens for one command. Keep credentials out of shell profiles, logs and files. If the install step stopped, fix that before running type checks or tests.

## Tests that need no services

```sh
"$hack_cli" host exec --env base -- <test command>
```

## Full stack, only after these checks pass

```sh
docker info
```

If it fails, report what is missing and continue with the tests above. If it passes:

```sh
"$hack_cli" up -d --no-interactive
"$hack_cli" ps
"$hack_cli" exec <service> -- <one-line health check>   # retry for up to 60 seconds
"$hack_cli" logs <service> --compose --no-follow        # on failure
```

Run `"$hack_cli" down` only if this task started the stack.
````

## Reach the app without local DNS

Most sandboxes have no DNS for Hack's names. The app still runs and the proxy answers on the machine's ports 80 and 443. `hack open --json` gives the address; request it with `curl --noproxy '<host>' --resolve '<host>:443:127.0.0.1' 'https://<host>/'`. For HTTPS, run `hack global trust` once and load the host trust env file it prints. A provider's preview URL or forwarded port sends its own host name, which the proxy does not route.

## Pick the page for the environment

Each page says at its top whether it was run and with which build; treat a page marked not run as a starting point, not as proof. Follow the page that matches the target (links under Further reading):

- A VM, CI runner or remote box with Docker: Any Linux machine with Docker.
- GitHub Codespaces or a local dev container: Codespaces and dev containers.
- Claude Code on the web, Cursor cloud agents, boat.dev, Daytona, OpenAI Codex cloud: the page of that name.
- Env-only use without containers: Managed environments.

## Further reading

- [Current Cloud environments](https://learn.chatgpt.com/docs/environments/cloud-environments)
- [Legacy Cloud environments](https://learn.chatgpt.com/docs/environments/cloud-environment)
- [Cloud and remote environments](https://hack.foo/docs/v5/guides/cloud-environments)
- [Any Linux machine with Docker](https://hack.foo/docs/v5/guides/cloud-linux-docker)
- [Codespaces and dev containers](https://hack.foo/docs/v5/guides/cloud-dev-containers)
- [Claude Code on the web](https://hack.foo/docs/v5/guides/cloud-claude-code)
- [Cursor cloud agents](https://hack.foo/docs/v5/guides/cloud-cursor)
- [boat.dev](https://hack.foo/docs/v5/guides/cloud-boat)
- [Daytona](https://hack.foo/docs/v5/guides/cloud-daytona)
- [OpenAI Codex cloud](https://hack.foo/docs/v5/guides/cloud-codex)
- [Managed environments](https://hack.foo/docs/v5/guides/codex-managed-environments)
- Docs as plain text: `https://hack.foo/v5/llms.txt` lists every v5 page and `https://hack.foo/v5/llms-full.txt` holds them all in one file.
