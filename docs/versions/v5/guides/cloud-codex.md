# OpenAI Codex cloud

Whether Docker runs depends on the environment: check `docker info`. To support
environments with or without Docker, use two tiers:

1. **Env-only, always:** Hack resolves the project's values, including
   encrypted ones, and gives them to one command at a time: tests, type
   checks, dependency installs that need a private registry token.
2. **Full stack, only where `docker info` passes** and the project's own cloud
   credentials exist.

Until 5.0 is stable, the Install script installs the v5 prerelease as
`hack-next`; see
[the hub page](cloud-environments.md#until-50-is-stable-the-pages-install-the-v5-prerelease).
If the workspace already has a channel, [check its version before setup](#republishing-can-invalidate-the-install).
The v4 slim installer (`hack-codex-install.sh`) does not install v5.

## The environment

From Codex's documentation:

- **VM:** 4 vCPU, 16 GiB memory and 32 GiB disk on Pro, Business and
  Enterprise; 2 vCPU, 8 GiB and 8 GiB on Plus.
- **Fields:** Repositories, Install script, Start skill, internet access, HTTP
  secrets, Environment variables, and Advanced (OIDC, Tailscale VPN).
  Publishing captures the prepared filesystem, and new tasks start from it.
- **Ports:** HTTP Previews give you a private HTTPS link to a port. It carries
  its own host name, which Hack's proxy has no route for yet.

## Set up the environment

- **Environment variable:** `HACK_ENV_SECRET_KEY`. Environment variables reach
  programs; HTTP secrets give programs only a placeholder, which cannot decrypt
  anything.
- **Internet access:** the "Package managers" preset includes `github.com`,
  `release-assets.githubusercontent.com` and `registry.npmjs.org`, but not
  `api.github.com`, which the `hack-next` installer also calls. Add
  `api.github.com` under additional domains. Without `api.github.com`, the
  install stops with `hack-next: Network unavailable or interrupted;
  installation unchanged.`; a proxy that blocks `github.com` answers the
  first download with HTTP 403. Docker Hub hosts are not in the preset either. Add your project's
  private registry and any other binary download host as custom domains too.
- **Install script:** commit
  [`examples/cloud/codex/hack-setup.sh`](https://github.com/hack-dance/hack/blob/next/examples/cloud/codex/hack-setup.sh)
  to the repository (for example as `scripts/hack-setup.sh`) and make the
  form's Install script only call it: `sh scripts/hack-setup.sh`. The script
  then changes with the code it sets up. It installs into `/workspace/.<repo>-tools`, beside the checkout, because the
  published filesystem is what persists, and it does not edit shell profiles.
  It skips the install when the pinned version is already there, checks the
  installer against the release's `INSTALLER-SHA256SUMS`, asserts the version,
  and runs the project's dependency install through Hack:

<!-- include: examples/cloud/codex/hack-setup.sh -->
```sh
#!/bin/sh
# Codex cloud Install script. Codex runs it from the checkout with network
# access and then publishes the filesystem, so tools go in a folder beside the
# checkout, not in $HOME or /usr/local/bin. Safe to run again: it skips the
# install when the pinned version is already there.
set -eu
export HACK_NO_INTERACTIVE=1
repo=$(pwd -P)
tools="$(dirname "$repo")/.$(basename "$repo")-tools"
hack_version=5.0.0-next.41
hack="$tools/hack-next/bin/hack-next"
mkdir -p "$tools"

if [ "$("$hack" --version 2>/dev/null || true)" = "hack v$hack_version" ]; then
  echo "hack: v$hack_version already installed"
else
  tmp=$(mktemp -d)
  # The installer is checked against the release's INSTALLER-SHA256SUMS; it
  # then checks the manager it downloads and the bundle against their digests.
  curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
    https://github.com/hack-dance/hack/releases/download/v5.0.0-next.41/hack-next-install.sh \
    --output "$tmp/hack-next-install.sh"
  curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
    https://github.com/hack-dance/hack/releases/download/v5.0.0-next.41/INSTALLER-SHA256SUMS \
    --output "$tmp/INSTALLER-SHA256SUMS"
  (cd "$tmp" && grep ' hack-next-install.sh$' INSTALLER-SHA256SUMS | sha256sum --check --quiet)
  sh "$tmp/hack-next-install.sh" --root "$tools/hack-next"
  rm -rf "$tmp"
fi
[ "$("$hack" --version)" = "hack v$hack_version" ] ||
  { echo "hack: expected v$hack_version, got $("$hack" --version)" >&2; exit 1; }

# Project steps: replace with your own. Dependencies that need a private
# registry token from Hack's env get it for this one command only; it is never
# written to a profile or file. --env base skips overlays, --ignore-scripts
# blocks install scripts. The key must be an Environment variable here.
if [ -f package-lock.json ]; then
  "$hack" host exec --env base -- npm ci --ignore-scripts --no-audit --no-fund
fi

# Health check: the project's values decrypt with this environment's key
# (nothing is printed; a missing or wrong key fails here, not in a task).
"$hack" env exec --env base -- true && echo "hack: $("$hack" --version) ready in $tools"
```

A registry token stored in Hack's env (global scope, encrypted) is injected
inside `hack-next host exec --env base` and kept out of the surrounding shell.
For Bun projects, `hack-next host exec --env base -- bun --no-env-file install
--frozen-lockfile --ignore-scripts` does the same; `--no-env-file` stops Bun
from reading `.env` itself. If you need a Bun version other than the image's,
install it from the npm registry (`@oven/bun-linux-<arch>`), which the preset
allows, rather than from `bun.sh`, which it does not.

If an environment accepts a custom base image, use
`hackdance/hack:next-slim` from Docker Hub (`:slim` at v5.0.0) to avoid
running the installer on every setup. See
[Managed environments](https://github.com/hack-dance/hack/blob/next/docs/guides/codex-managed-environments.md).

- **Start skill:** keep the startup instructions in the repository's
  `AGENTS.md`, and make the form's Start skill one line: "Follow the Cloud
  environment section of AGENTS.md." Add the section below to `AGENTS.md`,
  with your repository name, services and health check filled in. It is
  addressed to the agent.

<!-- include: examples/cloud/codex/agents-md-section.md -->
````markdown
## Cloud environment

For agents in a cloud environment (the environment's Start skill points here).
Work from the existing checkout. Each cloud task is already isolated; make a
git worktree only when asked.

### Activate the tools in each shell

```sh
cd /workspace/<repo>
export PATH="/workspace/.<repo>-tools/hack-next/bin:$PATH"
export HACK_NO_INTERACTIVE=1
hack-next --version
```

### Secrets

The environment provides `HACK_ENV_SECRET_KEY`. Use Hack to give tokens to the
one command that needs them (`hack-next env exec` or `hack-next host exec`);
never print them or write them to a shell profile, log or file. If the Install
script stopped, fix that before type checks or tests.

### Tier 1: always available, no services

Run commands that need the project's env through Hack:

```sh
hack-next env exec --service <service> -- <test or type-check command>
hack-next env explain <KEY> --service <service>
```

### Tier 2: the full stack, only when the preflight passes

```sh
docker info >/dev/null 2>&1 && docker compose version >/dev/null 2>&1
```

Also run the project's own read-only cloud-credential checks, if it has any.
If any check fails, report what is missing and carry on with tier 1. Do not
start an interactive sign-in. If they pass:

```sh
hack-next config set --global proxy.bind_address 127.0.0.1
hack-next global install --no-interactive
hack-next up --detach --no-interactive --json
hack-next ps
ready=no
for i in $(seq 1 60); do
  if timeout 10 hack-next exec <service> -- <one-line health check>; then ready=yes; break; fi
  sleep 1
done
echo "ready: $ready"
```

`global install` creates and starts Hack's proxy on loopback; the Install
script does not, because Docker may not exist there. If `ready` is `no`, read
`hack-next logs <service> --compose --no-follow --tail 200` and report it.
Run `hack-next down` only if this task started the stack.
````

Values set for a service (`hack-next env set ... --service web`) reach host
commands only when you name that service: `env exec --service web`, or
`host exec --scope web` (the same option under another name). Without it, only
`global` values are injected and `env explain` reports `available no`.

## Agent guidance lives in the repository

Codex's documentation notes that skills stored in the repository are available
in cloud tasks, whereas personal skills from your local computer are not synced
to cloud environments. A Hack plugin or skill installed on your own machine does
not exist in a cloud task. Put the guidance in the repository instead:
`hack-next setup codex` (project scope by default) writes Hack's Codex skills
into the checkout under `.codex/skills/`, and the `AGENTS.md` section above
carries the environment-specific steps. Commit both.

## Cloud credentials

A browser sign-in (SSO) cannot run in a cloud task. Codex documents a
workload-identity route under **Advanced → OIDC**: add a connection (or create
one for a supported provider), configure trust in the provider with the
**Issuer**, **Audience** and **Subject** that Codex shows, confirm the alias,
save and republish, then test one allowed and one denied call in a new task.
The provider's endpoints must also be allowed in the network policy. The
environment shows no Issuer, Audience or Subject until a workspace admin creates
the identity connection, so create the connection in Codex first to read its
claims, then configure the cloud provider role that trusts them. Alternatives
include a Tailscale VPN (reusable, ephemeral auth key) and HTTP secrets that the
proxy substitutes for allowed HTTPS hosts. See
[cloud environments](https://learn.chatgpt.com/docs/environments/cloud-environments).

## Republishing can invalidate the install

The channel under `/workspace/.<repo>-tools/hack-next` records its directory's
identity. If republishing or restoring an image gives that directory a new
device or inode, `hack-next` refuses the installation receipt
(`Foreign or malformed installation receipt...`), and offline tasks cannot
reinstall it. Preserve the old directory. Republish from a fresh workspace so
the Install script creates a new channel. Reusing the rejected directory
will fail again. Do not edit the receipt.

The setup script skips a matching installation. Running the installer over
a working older channel does not select the new version. If the launcher
reports .39 or .40, let active Hack commands finish. From the checkout
with network access, use the existing manager before running setup again.

```sh
repo=$(pwd -P)
hack="$(dirname "$repo")/.$(basename "$repo")-tools/hack-next/bin/hack-next"
"$hack" --manager upgrade --version 5.0.0-next.41 &&
  "$hack" --version
```

Check for `hack v5.0.0-next.41` before publishing the environment. If the
upgrade fails, keep the existing channel intact and use a fresh workspace.

If the existing channel still works but reports .38, the setup script cannot
replace its manager by reinstalling .41. Use a fresh workspace or follow the
[manager replacement instructions](../native/install.md#rollback-recovery-and-replacing-the-manager)
with the channel path above. Verify `hack-next --version` before publishing
the environment.

## Docker

Docker availability varies by Codex Cloud environment. Run the tier 2 preflight
in `AGENTS.md` (`docker info` and `docker compose version`) to check whether the
full stack can start. Where no Docker daemon is available (for example, in the
unprivileged `codex-universal` container image), `hack-next up` stops with
`E_DOCKER_UNAVAILABLE` and tier 1 env-only commands (`env exec`, `host exec`)
continue to work.
