# OpenAI Codex cloud

> **Run on 2026-12-04 with `5.0.0-next.34`, in a local container reproducing
> the documented environment; not run in the service.** The container was the
> `codex-universal` reference image (amd64; root, Ubuntu 24.04, Node, npm and
> Bun 1.2.14, no Docker), with the checkout at `/workspace/<repo>`. The Install
> script below ran twice with network access (8 s, then 3 s without
> reinstalling). The Start skill's tier 1 then ran with the network removed and
> the key as an environment variable. Network rules were modeled with a proxy
> that allowed only listed hosts. The provider's documentation was read on
> 2026-12-04
> ([cloud environments](https://learn.chatgpt.com/docs/environments/cloud-environments)).
>
> **Reported from a real environment, Dec 4 2026** (a user's Codex Cloud
> session, not run by us): `docker info` reported Docker server 29.9.2; with
> restricted internet and the Package managers preset, a pinned Hack release
> download worked through `github.com` and `release-assets.githubusercontent.com`,
> and Bun installed from `registry.npmjs.org`; `HACK_ENV_SECRET_KEY` as an
> Environment variable reached tasks.

Whether Docker runs depends on the environment: check `docker info`. A real
Codex Cloud environment reported a reachable Docker daemon; the reproduced
container had none (see [Docker](#docker)). So the honest shape has two tiers:

1. **Env-only, always:** Hack resolves the project's values, including
   encrypted ones, and gives them to one command at a time: tests, type
   checks, dependency installs that need a private registry token.
2. **Full stack, only where `docker info` passes** and the project's own cloud
   credentials exist.

Until 5.0 is stable, the Install script installs the v5 prerelease as
`hack-next`; see
[the hub page](cloud-environments.md#until-50-is-stable-the-pages-install-the-v5-prerelease).
The v4 slim installer (`hack-codex-install.sh`) has no v5 prerelease release.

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
  `api.github.com` under additional domains. With only the preset's hosts, the
  install stopped with `hack-next: Network unavailable or interrupted;
  installation unchanged.`; with only `registry.npmjs.org`, the first download
  got 403. Docker Hub hosts are not in the preset either. Add your project's
  private registry and any other binary download host as custom domains too.
  (The real-environment report above downloaded a stable release archive,
  which needs no `api.github.com`; the `hack-next` installer does.)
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
hack_version=5.0.0-next.34
hack="$tools/hack-next/bin/hack-next"
mkdir -p "$tools"

if [ "$("$hack" --version 2>/dev/null || true)" = "hack v$hack_version" ]; then
  echo "hack: v$hack_version already installed"
else
  tmp=$(mktemp -d)
  # The installer is checked against the release's INSTALLER-SHA256SUMS; it
  # then checks the manager it downloads and the bundle against their digests.
  curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
    https://github.com/hack-dance/hack/releases/download/v5.0.0-next.34/hack-next-install.sh \
    --output "$tmp/hack-next-install.sh"
  curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
    https://github.com/hack-dance/hack/releases/download/v5.0.0-next.34/INSTALLER-SHA256SUMS \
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

In the run, a registry token stored in Hack's env (global scope, encrypted)
was present inside `hack-next host exec --env base` and absent outside it. For
Bun projects, `hack-next host exec --env base -- bun --no-env-file install
--frozen-lockfile --ignore-scripts` does the same; `--no-env-file` stops Bun
from reading `.env` itself. If you need a Bun version other than the image's,
install it from the npm registry (`@oven/bun-linux-<arch>`), which the preset
allows, rather than from `bun.sh`, which it does not.

If an environment accepts a custom base image, use
`ghcr.io/hack-dance/hack:next-slim` (or `hackdance/hack:next-slim`, moving to
`:slim` at v5.0.0) instead of running the installer on every setup. Codex's
current environment form has no base-image field, and these images publish
with the next prerelease (they did not resolve on 2026-12-04), so neither was
part of this run. See
[Managed environments](https://github.com/hack-dance/hack/blob/next/docs/guides/codex-managed-environments.md).

- **Start skill:** keep the startup instructions in the repository's
  `AGENTS.md`, and make the form's Start skill one line: "Follow the Cloud
  environment section of AGENTS.md." Add the section below to `AGENTS.md`,
  with your repository name, services and health check filled in. It is
  addressed to the agent. Tier 1 and the tier 2 preflight ran in the reproduced
  environment; tier 2 ran on a Linux machine with Docker, not in Codex.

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

Codex's documentation: "Skills stored in your repository are available in
cloud tasks. Personal skills from your local computer aren't synced to cloud
environments." A Hack plugin or skill installed on your own machine does not
exist in a cloud task. Put the guidance in the repository instead:
`hack-next setup codex` (project scope by default) writes Hack's Codex skills
into the checkout under `.codex/skills/`, and the `AGENTS.md` section above
carries the environment-specific steps. Commit both. Whether Codex cloud tasks load
`.codex/skills/` was not tested.

## Cloud credentials

A browser sign-in (SSO) cannot run in a cloud task. Codex documents a
workload-identity route under **Advanced → OIDC**: add a connection (or create
one for a supported provider), configure trust in the provider with the
**Issuer**, **Audience** and **Subject** that Codex shows, confirm the alias,
save and republish, then test one allowed and one denied call in a new task.
The provider's endpoints must also be allowed in the network policy.
Reported from a real environment, Dec 4 2026: the environment shows no
Issuer, Audience or Subject until a workspace admin creates the identity
connection, so the order is: the workspace admin creates the connection and
reads its claims, then the cloud provider's admin creates the role that trusts
them. The
alternatives it documents are a Tailscale VPN (reusable, ephemeral auth key)
and HTTP secrets that the proxy substitutes for allowed HTTPS hosts. See
[cloud environments](https://learn.chatgpt.com/docs/environments/cloud-environments).
Not tested here.

## Republishing can invalidate the install

The channel under `/workspace/.<repo>-tools/hack-next` records its directory's
identity. When the run's container was committed to an image and started
again, the directory came back with a new device and inode. Every `hack-next`
command was then refused (`Foreign or malformed installation receipt...`), and
the agent phase had no network to reinstall. Whether a real Codex publish keeps
the identity is not known. If tasks show that refusal, republish so the
Install script runs again, and report it.

## Docker

Reported from a real environment, Dec 4 2026: `docker info` reported server
29.9.2, so the Docker daemon was reachable. Full-stack startup (Compose,
creating containers, `hack-next up`) was not verified there, and not run by us
in the service. Run the `AGENTS.md` section's tier 2 preflight in your
environment.

In the reproduced container (no Docker in the image, unprivileged):

- `hack-next up` with no Docker installed stops with `E_DOCKER_UNAVAILABLE`:
  "This machine has no `docker` command…".
- With Docker installed but the container unprivileged, `dockerd` exits at once:
  `failed to create NAT chain DOCKER: iptables failed: ... Permission denied (you must be root)`.
  With `--iptables=false --bridge=none` it starts, but cannot unpack any image:
  `failed to mount ... operation not permitted`.

Those failures describe an unprivileged container without Docker, not the
Codex Cloud VM.
