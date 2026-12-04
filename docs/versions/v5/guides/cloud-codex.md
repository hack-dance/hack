# OpenAI Codex cloud

> **Env-only use run on 2026-12-04 with `5.0.0-next.34`, in a local container
> reproducing the documented environment; not run in the service.** Ubuntu
> 24.04 as root (the base of the `codex-universal` reference image, which was
> not used: it is about 11 GB compressed). The setup script below ran with
> network access (6 s); the commands under [Use it](#use-it) then ran with
> the network removed and the key as an environment variable. As read on
> 2026-12-04, neither the
> [current cloud environments](https://learn.chatgpt.com/docs/environments/cloud-environments)
> nor the [legacy environment](https://learn.chatgpt.com/docs/environments/cloud-environment)
> documentation mentions a Docker daemon.

Hack's Compose runtime needs a Docker Engine the task can reach, and Codex
does not document one. In the reproduced environment Docker could not run
either (see [What happens with Docker](#what-happens-with-docker)), so
`hack up` is not available here. What works is env-only use: resolving the
project's values, including encrypted ones, and running host commands with
them.

Until 5.0 is stable, the setup script installs the v5 prerelease as
`hack-next`; see
[the hub page](cloud-environments.md#until-50-is-stable-the-pages-install-the-v5-prerelease).
The v4 slim installer (`hack-codex-install.sh`) has no v5 release.

## Set up the environment

- **Setup script:** paste
  [`examples/cloud/codex/hack-setup.sh`](https://github.com/hack-dance/hack/blob/next/examples/cloud/codex/hack-setup.sh)
  or run it from the repository. Setup has network access; the agent phase
  usually does not, so Hack must be installed here.
- **Environment variable:** `HACK_ENV_SECRET_KEY`, as an environment variable.
  Legacy Codex *secrets* are removed before the agent phase, and network
  secrets give programs only a placeholder.

<!-- include: examples/cloud/codex/hack-setup.sh -->
```sh
#!/bin/sh
# Codex setup script: runs with network access before the agent phase.
# Codex tasks have no Docker engine, so this sets up env-only use.
set -eu
# Hack v5 prerelease until 5.0 is stable; see the page for the stable line.
hack="$HOME/.hack-next/bin/hack-next"
if ! "$hack" --version >/dev/null 2>&1; then
  tmp=$(mktemp -d)
  curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
    https://github.com/hack-dance/hack/releases/download/v5.0.0-next.34/hack-next-install.sh \
    --output "$tmp/hack-next-install.sh"
  sh "$tmp/hack-next-install.sh"
  rm -rf "$tmp"
fi
# Health check: the project env resolves (values stay hidden).
"$hack" env list --no-interactive >/dev/null && echo "hack: $("$hack" --version) ready for env commands"
```

## Use it

Ask the agent to use these (with `export PATH="$HOME/.hack-next/bin:$PATH"`).
Values set for a service (`hack env set ... --service web`) reach host commands
only when you name that service:

```sh
hack-next env exec --service web -- printenv GREETING   # run a command with the service's values
hack-next host exec --scope web -- printenv GREETING    # the same; host exec calls it --scope
hack-next env explain API_TOKEN --service web           # where a value comes from, never the value
```

Without `--service` (or `--scope`), only values in the `global` scope are
injected, and `env explain` reports `available no`.

## What happens with Docker

In the reproduced agent phase:

- `hack-next up` with no Docker installed stops with `E_DOCKER_UNAVAILABLE`:
  "This machine has no `docker` command…".
- With Docker installed but the container unprivileged, `dockerd` exits at once:
  `failed to create NAT chain DOCKER: iptables failed: ... Permission denied (you must be root)`.
  With `--iptables=false --bridge=none` it starts, but cannot unpack any image:
  `failed to mount ... operation not permitted`.

A community thread reports the same kind of failure in Codex
(`unshare: operation not permitted`). If your Codex environment does run
`docker info` and `docker compose version` successfully, follow
[Any Linux machine with Docker](cloud-linux-docker.md#steps) and record the
result here.
