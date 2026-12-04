# Run a project on another machine or in a cloud agent sandbox

The `.hack/` folder you commit with your code holds what Hack needs to run the
project. The same folder and the same commands start the project on your laptop
and on another machine with Docker. The table below says where that has been
run.

Hack does not provide the machine or the sandbox, and it adds no isolation: it
runs inside whatever you give it, with that environment's rules for Docker,
secrets, network and persistence.

On Linux, Hack's Compose backend needs a Docker Engine the user can reach, and
Docker Compose v2.

## Until 5.0 is stable: the pages install the v5 prerelease

These pages install the v5 prerelease `5.0.0-next.34` with its own installer,
`hack-next-install.sh`. It needs `curl` and no sudo, installs the command
`hack-next` under `~/.hack-next`, and does not change PATH or your shell
profile. Every command on these pages is therefore `hack-next`, run as
`"$HOME/.hack-next/bin/hack-next"` or after
`export PATH="$HOME/.hack-next/bin:$PATH"`. Error messages and other pages say
`hack`: it is the same CLI.

Do not use the stable installer (`releases/latest`) here yet. It installs Hack
4.3.1, which has no Linux arm64 archive and ignores `proxy.bind_address`: the
setting is saved, but the proxy still listens on every interface.

When 5.0 is stable, these pages and scripts will install the stable release
with `releases/latest/download/hack-install.sh`, and `hack-next` becomes `hack`.

## Setup files to copy

Each environment has checked-in setup files in
[`examples/cloud`](https://github.com/hack-dance/hack/tree/next/examples/cloud)
that the pages below show in full. An agent can copy them as they are. Each
script can run again safely, installs `hack-next` when it is missing, and ends
with a one-line health check: `hack: https://<project host> answers (HTTP <code>)`
once the project answers through Hack's proxy, or an error and exit status 1.

## Network hosts and release archives

A pinned `hack-next` install needs HTTPS to `github.com`,
`release-assets.githubusercontent.com` (release downloads redirect there) and
`api.github.com` (the installer's manager looks up the release). In a run
behind a proxy that allowed only `registry.npmjs.org`, the install got 403;
without `api.github.com` it stopped with
`hack-next: Network unavailable or interrupted; installation unchanged.`
`global install` also pulls the proxy images from Docker Hub
(`registry-1.docker.io`, `auth.docker.io`, and `production.cloudfront.docker.com`
for the layers), and tries to download mutagen from `github.com/mutagen-io`,
which may fail with only a warning.

What each release publishes for Linux:

| Release | Linux archives | Checksums |
| --- | --- | --- |
| `4.3.1` (current `latest`) | `hack-4.3.1-linux-x86_64.tar.gz` only | none outside the archive |
| `5.0.0-next.34`, `5.0.0-next.35` | `hack-<version>-linux-x86_64-compose.tar.gz` and `-linux-arm64-compose.tar.gz`, through `hack-next-install.sh` | `SHA256SUMS-linux`, `INSTALLER-SHA256SUMS` |

## Agent guidance in cloud sessions

A Hack plugin or skill installed on your own machine is not there in a cloud
session: Codex says personal skills are not synced, and Claude Code loads only
the repository's `CLAUDE.md`, `.claude/` skills and settings. Commit the
guidance with the code: `hack-next setup codex` writes Hack's Codex skills into
the repository (`.codex/skills/`), and each page below gives the session hook,
start script or `AGENTS.md` section to commit. Keep setup scripts in the
repository too, and have the environment's form only call them. Whether each service loads
those skills was not tested.

## Container images and Dev Container Feature

v5 publishes multi-arch (`linux/amd64`, `linux/arm64`) OCI artifacts from
releases:

| Artifact | Prerelease tag (`next`) | Stable tag (v5.0.0+) | What is inside |
| --- | --- | --- | --- |
| Runtime image | `ghcr.io/hack-dance/hack:next` (and `hackdance/hack:next`) | `:latest` and `:<version>` | Plain Debian image with `hack`, `hack-lifecycle-supervisor`, `hack-config-compiler`, Docker CLI, Compose v2, `git`, `curl`, `tmux`. No daemon or gateway entrypoint. |
| Slim image | `ghcr.io/hack-dance/hack:next-slim` (and `hackdance/hack:next-slim`) | `:slim` and `:<version>-slim` | `hack` + Bun for env and host commands without Docker (`HACK_EXECUTION_MODE=codex`). |
| Dev Container Feature | `ghcr.io/hack-dance/hack/features/hack:1` (`"version": "next"`) | `"version": "latest"` or `"5.x"` | Checksum-verified `hack` install for glibc Linux (`x86_64`, `arm64`) dev containers. |

Until `v5.0.0` ships on `main`, `:latest` still points to the legacy v4 remote
image. Use `:next` / `:next-slim` (or pin a specific `5.0.0-next.N` tag) for v5
prereleases.
These tags publish with the next prerelease; on 2026-12-04 none of them
resolved yet, so the runs on these pages install `hack-next` instead. Where an
environment builds from a Dockerfile, an image avoids that page's run-time
install step, because it ships `hack` itself rather than a `hack-next` channel.

## Pick your environment

Each page says at the top what was run, when, with which version, and where:
in the service itself, or in a local container that reproduces the
environment as its provider documents it.

| Environment | Status | Page |
| --- | --- | --- |
| Any Linux machine with Docker | Run 2026-12-04 with `5.0.0-next.34`, in a local Ubuntu 24.04 container | [Any Linux machine with Docker](cloud-linux-docker.md) |
| Dev containers (local) | Run 2026-12-04 with `5.0.0-next.34`, Dev Container CLI 0.91.0; the Hack Dev Container Feature was tested separately with its own feature tests 2026-12-04 | [Codespaces and dev containers](cloud-dev-containers.md) |
| GitHub Codespaces | Not run in the service | [Codespaces and dev containers](cloud-dev-containers.md) |
| Claude Code on the web | Run 2026-12-04 with `5.0.0-next.34`, in a local container reproducing the documented environment; not run in the service | [Claude Code on the web](cloud-claude-code.md) |
| Cursor cloud agents | Run 2026-12-04 with `5.0.0-next.34`, in a local container reproducing the documented environment; not run in the service | [Cursor cloud agents](cloud-cursor.md) |
| OpenAI Codex cloud | Install script and env-only tier run 2026-12-04 with `5.0.0-next.34`, in the `codex-universal` image; a reachable Docker daemon reported from a real environment (Dec 4 2026); not run in the service by us | [Codex cloud](cloud-codex.md) |
| boat.dev | Not run; page checked against the provider's documentation | [boat.dev](cloud-boat.md) |
| Daytona | Not run; page checked against the provider's documentation | [Daytona](cloud-daytona.md) |

Not covered: Google Jules (read-only since 2026-11-11, closing 2026-12-31) and
Cube Computer (closing 2026-12-20). Other sandboxes that document a Docker
daemon include E2B, Modal (VM runtime), Vercel Sandbox, Cloudflare Sandbox and
Coder. They have no page yet.

## What is the same everywhere

- **Secrets:** give the project key as the environment variable
  `HACK_ENV_SECRET_KEY` through the environment's secret settings. Several
  providers offer "secrets" that only reach the network proxy and give programs
  a placeholder. Those cannot decrypt anything, so use the plain
  environment-variable kind. Never commit the key or bake it into an image or
  snapshot.
- **The key reaches whatever the checkout runs:** commands that run in the
  started environment (session hooks, `postStartCommand`, start scripts and the
  `hack` binary itself) get `HACK_ENV_SECRET_KEY` and network access. Setup
  steps that run before the key is set, such as a Dockerfile build or a setup
  script, can still install code that reads it later. Someone who can change
  these files on a branch can therefore send the key out. Start an environment
  with the key only from a branch you trust, review changes to `.devcontainer/`,
  `.claude/`, `.cursor/` and `.hack/` first, and use a
  development key, not a production one.
- **Addresses:** most sandboxes have no DNS for Hack's names. The app still
  runs, and Hack's proxy answers on the machine's ports 80 and 443. Check it from
  inside with `curl --resolve`, as
  [Reaching the app without local DNS](#reaching-the-app-without-local-dns)
  shows.
- **Provider preview URLs and forwarded ports** send their own host name. Hack's
  proxy has no route for it yet, so they do not show the app.
- **Install at run time, not in an image:** run the installer in the
  environment's setup or start step, as the scripts do. A `~/.hack-next`
  installed during a Dockerfile build is refused at run time, because image
  layers give its directory a new identity.
- **Keep the proxy on loopback:** every recipe runs
  `hack-next config set --global proxy.bind_address 127.0.0.1` before
  `hack-next global install`. Without it, Hack's proxy listens on every interface,
  and anyone who can reach the machine's ports 80 and 443 can open the app,
  and with the opt-in logging stack on (`hack global up --logging`) also
  query Hack's log store (Loki, whose API has no authentication) and reach the
  Grafana log viewer's sign-in page, which keeps its default admin password
  unless you change it. Leave it unset only if you want that
  exposure and protect it yourself.
- **Persistence:** running containers do not survive a sandbox stop or a
  snapshot restore, and Hack's proxy does not restart by itself. Run
  `hack-next global up` (or `global install`, which also starts it) and then
  `hack-next up` from the environment's start hook. Without the proxy, `up`
  can still report success while nothing answers on ports 80 and 443.

For env-only use without containers (resolving values, running host commands),
see [Managed environments](https://github.com/hack-dance/hack/blob/next/docs/guides/codex-managed-environments.md).
Deploying an app to a hosting service is a different workflow: Hack does not
translate project configuration into a deployment.

## Reaching the app without local DNS

Hack's project addresses need local DNS. A fresh project defaults to
`https://<project>.hack.local`; use the configured `dev_host` for an existing
project. On Linux, Hack sets
it up only through systemd-resolved, which most containers and cloud sandboxes
do not run, so the name has no address there. The app still runs, and Hack's
proxy answers on this machine's ports 80 and 443. `hack open` then warns and
prints the address with a command that needs no DNS, for example:

```sh
curl --noproxy 'hello.hack.local' --resolve 'hello.hack.local:443:127.0.0.1' 'https://hello.hack.local/'
```

The command sends the request to the address the proxy publishes on, and
`--noproxy` keeps an inherited HTTPS proxy (common in sandboxes) out of it. The
address is read from
Hack's proxy Compose file (`~/.hack/caddy/docker-compose.yml`): loopback by
default, or the address `proxy.bind_address` had when `hack global install`
last rendered that file. When the file cannot be read, the hint shows
`<address>` instead of guessing. It is offered only for the proxy's own ports
(80 and 443).

For `https`, run `hack global trust` once and load the host trust env file it
prints (`~/.hack/caddy/pki/caddy-host-trust-env.sh`). That part needs no sudo;
the system trust store steps it lists do. Where no program can open a URL
(no `xdg-open`, as on most servers and sandboxes), `hack open` prints only the
URL on stdout, its notes on stderr, and exits 0. `hack doctor` reports a missing Bun as a warning for the
compiled CLI, which does not need it.

## When `hack up` cannot start the project here

On the Compose backend, `hack up` checks the machine after the project's
`up.before` hooks (which may start the engine or create a network) and before it
pulls an image or starts a container. The checks select the engine the same way
Compose does, so a project's `DOCKER_HOST`, `DOCKER_CONTEXT` or SSH agent applies.
When something is missing, it stops with one line that says what and what to do
(the `--json` envelope carries the same `code` and `message`):

| Code | What it means | What to do |
| --- | --- | --- |
| `E_DOCKER_UNAVAILABLE` "This machine has no `docker` command…" | No Docker CLI on PATH. | Install Docker Engine and Docker Compose v2, or turn on the environment's Docker option. Where no container engine can run, `hack up` cannot start the project, but `hack env exec --service <service> -- <command>` still runs host commands with the project's env (see [Codex cloud](cloud-codex.md)). |
| `E_PERMISSION` "Permission denied connecting to the Docker engine…" | Docker runs, but this user cannot open its socket. | Add the user to the `docker` group and start a new login session, or select a usable engine with `docker context use`. |
| `E_DOCKER_UNAVAILABLE` "The Docker engine is not reachable…" | The CLI is there, but no engine answers (not started, or `DOCKER_HOST` points elsewhere). | Start the engine (in a container sandbox, `dockerd` must already run or be started by the environment's setup), then retry. |
| `E_DOCKER_UNAVAILABLE` "…Hack needs the Docker Compose v2 plugin" | `docker compose version` fails. | Install the Compose plugin (`docker-compose-v2` or `docker-compose-plugin` on Ubuntu and Debian). |
| `E_GLOBAL_INFRA_DOWN` "This project joins Hack's shared network hack-dev…" | A service that this `up` starts joins Hack's shared network, and `hack global install` has not run on this Docker engine yet. | Run `hack global install` once. Creating the network and starting the proxy need no sudo; its DNS and certificate trust steps can ask for it and can be skipped. |
| `E_GLOBAL_INFRA_DOWN` "Global proxy is stopped (caddy, coredns)…" | Hack's proxy containers exist but are stopped, as after a sandbox restart or snapshot restore. Releases after `5.0.0-next.35` refuse here; `5.0.0-next.34` and `5.0.0-next.35` start the project anyway, and nothing answers on ports 80 and 443. | Run `hack global up`, then retry. The setup scripts do this on every start. |
| `E_ENV_KEY_MISSING` "Missing project env key at …" | The project has encrypted values and this checkout has no key. | Provide the same key as `HACK_ENV_SECRET_KEY` through the environment's secret settings, or copy `.hack.secret.key` from a checkout that has it. A new key cannot decrypt existing values. |
