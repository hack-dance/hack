# Daytona

> **Not run.** This page follows the provider's documentation as read on
> 2026-12-04 ([snapshots](https://www.daytona.io/docs/en/snapshots/),
> [process execution](https://www.daytona.io/docs/en/process-code-execution/),
> [secrets](https://www.daytona.io/docs/en/secrets/),
> [preview](https://www.daytona.io/docs/en/preview/)). The start script below
> has the same steps as the one run for
> [Claude Code on the web](cloud-claude-code.md) (root, `dockerd` started by
> the script).

Daytona sandboxes are driven through its API, SDK or CLI. They have no
repository hook. Docker-in-Docker is documented with a Docker-capable snapshot
of at least 2 vCPU and 4 GiB. Until 5.0 is stable, the script installs the v5
prerelease as `hack-next`; see
[the hub page](cloud-environments.md#until-50-is-stable-the-pages-install-the-v5-prerelease).

## Set up

- **Snapshot** from
  [`examples/cloud/daytona/Dockerfile`](https://github.com/hack-dance/hack/blob/next/examples/cloud/daytona/Dockerfile):
  Ubuntu with Docker installed the way Daytona's docs do it, and `tmux` for
  projects with lifecycle processes. Hack is not installed in the image: a
  `~/.hack-next` built into an image layer is refused at run time. Build it
  with the CLI: `daytona-v0 snapshot create <name> --dockerfile ./Dockerfile`
  (the dashboard builds image-based snapshots only).

<!-- include: examples/cloud/daytona/Dockerfile -->
```dockerfile
# A Docker-capable Daytona snapshot. Hack is installed by hack-start.sh at
# run time, not here: a channel built into an image layer is refused.
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl git tmux \
 && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL https://get.docker.com | VERSION=28.3.3 sh -
```

- **Create the sandbox** with `HACK_ENV_SECRET_KEY` in `envVars`. Daytona
  *Secrets* give the process a placeholder and cannot decrypt Hack's values.
- **Clone the project** into the sandbox once (Daytona's Git operations, or
  `git clone` in a command), for example to `~/project`.
- **After each start**, run
  [`examples/cloud/daytona/hack-start.sh`](https://github.com/hack-dance/hack/blob/next/examples/cloud/daytona/hack-start.sh)
  in the project directory. With the SDK, pass the directory and a longer
  timeout: `process.executeCommand` stops a command after 10 seconds by default
  (TypeScript: `executeCommand(command, cwd, env, timeout)`; Python:
  `process.exec(command, cwd=..., timeout=...)`). Give it at least 300 seconds:
  the first run pulls images.

<!-- include: examples/cloud/daytona/hack-start.sh -->
```sh
#!/bin/sh
# Run in the project directory after each sandbox start (as root).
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
pgrep -x dockerd >/dev/null || (dockerd >/var/log/dockerd.log 2>&1 &)
for i in $(seq 1 30); do docker info >/dev/null 2>&1 && break; sleep 1; done
"$hack" config set --global proxy.bind_address 127.0.0.1
"$hack" global install --no-interactive
"$hack" up --detach --no-interactive --json
# Health check: the project's address answers through Hack's proxy on loopback.
host=$("$hack" open --json 2>/dev/null | sed -n 's|^ *"url": "https://\([^/"]*\).*|\1|p')
for i in $(seq 1 30); do
  code=$(curl --silent --insecure --noproxy '*' --resolve "$host:443:127.0.0.1" \
    --connect-timeout 5 --max-time 10 \
    --output /dev/null --write-out '%{http_code}' "https://$host/" || true)
  case "$code" in 000|502|503|504) sleep 1 ;; *) break ;; esac
done
case "$code" in 000|502|503|504) echo "hack: https://$host did not answer (HTTP $code)" >&2; exit 1 ;; esac
echo "hack: https://$host answers (HTTP $code)"
```

## Alternative: start from the Hack runtime image

The snapshot Dockerfile can start `FROM ghcr.io/hack-dance/hack:next`
(`:latest` once v5.0.0 ships), which already includes `hack`,
`hack-lifecycle-supervisor`, `hack-config-compiler`, the Docker CLI, Compose
v2, `git`, `curl` and `tmux`, with no custom entrypoint. Install Docker Engine
(`dockerd`) on top, for example with Daytona's documented
`curl -fsSL https://get.docker.com | VERSION=28.3.3 sh -`, plus your project's
language toolchains. These images publish with the next prerelease and did not resolve when this
page was checked on 2026-12-04, so this alternative was not part of the run.
An image ships `hack` itself (no `hack-next` channel), so the image-layer
refusal above does not apply; commands are then `hack`, not `hack-next`.

With the image, edit `hack-start.sh`: delete its install block (from
`if ! "$hack" --version` to its `fi`) and change
`hack="$HOME/.hack-next/bin/hack-next"` to `hack=hack`, so it uses the image's
`hack` instead of downloading a `hack-next` channel.

## Cloud credentials

Not documented in the Daytona pages read for this guide. Daytona *Secrets*
give processes a placeholder; use `envVars` for values a program must read.

## Check it

The script's output ends with `hack: https://<project host> answers (HTTP <code>)`.
To check again:

```sh
curl --noproxy '*' --resolve myapp.hack.local:443:127.0.0.1 -k https://myapp.hack.local/
```

## Expected differences

- Preview URLs (`https://<port>-<sandbox>.<domain>`) carry their own host name,
  which Hack's proxy has no route for yet.
- Stopping a sandbox keeps its files but not running processes. Run the start
  script again.
