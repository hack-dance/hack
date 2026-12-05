# boat.dev

> **Not run.** This page follows the provider's documentation as read on
> 2026-12-04 ([environments](https://docs.boat.dev/environments),
> [FAQ](https://docs.boat.dev/faq), [public URLs](https://docs.boat.dev/hosting)).
> The script it uses was run on 2026-12-04 with `5.0.0-next.34` on a plain
> Ubuntu machine with Docker; see
> [Any Linux machine with Docker](cloud-linux-docker.md).

boat.dev sandboxes are Ubuntu VMs with passwordless sudo, systemd, and Docker
with Compose installed. Environment variables arrive as ordinary environment
variables. Until 5.0 is stable, the script installs the v5 prerelease as
`hack-next`; see
[the hub page](cloud-environments.md#until-50-is-stable-the-pages-install-the-v5-prerelease).

## Set up

- **Environment variable:** `HACK_ENV_SECRET_KEY`.
- **Repository setup script:** in the dashboard, **Environment**, under GitHub
  repositories select **Setup** below the repository, then save the
  environment. It runs inside the repository folder on every create, resume and
  fork. Use
  [`examples/cloud/linux-docker/hack-up.sh`](https://github.com/hack-dance/hack/blob/next/examples/cloud/linux-docker/hack-up.sh)
  as it is (commit it and run `sh hack-up.sh`, or paste it). It installs
  `hack-next` when missing, waits for Docker, keeps the proxy on loopback,
  starts the proxy and the project, and ends with a health check:

<!-- include: examples/cloud/linux-docker/hack-up.sh -->
```sh
#!/bin/sh
# Start a Hack project on a Linux machine whose user can reach Docker.
# Run it from the project directory. Safe to run again; needs no sudo.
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

A saved snapshot (`boat new --from`) can carry `~/.hack-next` and the pulled
images. Whether a snapshot keeps the installed channel usable is not known:
if the restored home directory has a new device or inode, `hack-next` refuses
the channel and the script's installer stops. Start from a snapshot taken
before Hack was installed if that happens.

## Cloud credentials

Not documented in the boat.dev pages read for this guide; environment secrets
arrive as environment variables and secret files.

## Check it

From your machine, `boat exec <sandbox> --cwd <repo> '<command>'` runs a command
in the sandbox (the default timeout is 30 seconds):

```sh
curl --noproxy '*' --resolve myapp.hack.local:443:127.0.0.1 -k https://myapp.hack.local/
```

A VM with systemd-resolved may also resolve Hack's names after
`hack-next global install` (that step asks for sudo). The first run should
record whether it does.

## Expected differences

- `boat host <id> <port>` gives an HTTPS address with its own host name, which
  Hack's proxy has no route for yet.
