# Any Linux machine with Docker

> **Run on 2026-12-04 with `5.0.0-next.34` and `5.0.0-next.35`, in a local
> container.** A fresh
> Ubuntu 24.04 x86_64 container with its own system Docker Engine (Ubuntu's
> `docker.io` 29.1.3 and `docker-compose-v2` 2.40.3) and a user in the
> `docker` group without sudo. The project was a web service and Postgres, with
> one plain and one encrypted value. The steps ran one by one with
> `5.0.0-next.35` (install 7 s, global install 19 s while it pulls the proxy
> images, `up` 28 s on first pull); the script below ran as checked in with
> `5.0.0-next.34`: 43 s from an empty home to a running project, 5 s again.
> The two releases differ only in a native-backend fix.

This page is for a machine or sandbox you can open a shell on: a cloud VM, a
CI runner, a container with its own Docker daemon, a remote dev box. The same
`.hack/` folder you use on your laptop brings the project up here. Hack is not
a sandbox. It runs inside whatever machine you give it, with that machine's
isolation.

Until 5.0 is stable, this page installs the v5 prerelease as `hack-next`; see
[the hub page](cloud-environments.md#until-50-is-stable-the-pages-install-the-v5-prerelease).

## What you need

- Linux on x86_64 or arm64 with glibc.
- A Docker Engine your user can reach, and Docker Compose v2. Check with
  `docker info` and `docker compose version`. Without them Hack stops at once
  and says which one is missing.
- Outbound HTTPS to `github.com` and its release downloads, to Docker Hub, and
  to the registries your project uses.
- If the project defines lifecycle processes (`lifecycle.processes`) or
  long-running `up.before` hooks and does not set `lifecycle.runner` to
  `"supervisor"`: `tmux`. Without it, `global install` prints a warning you can
  ignore for other projects.
- If the project has encrypted values: its key, in `HACK_ENV_SECRET_KEY`.

You do not need sudo, a browser or a desktop.

## The short way

Copy [`examples/cloud/linux-docker/hack-up.sh`](https://github.com/hack-dance/hack/blob/next/examples/cloud/linux-docker/hack-up.sh)
into the project and run it from the project directory. It runs steps 1 to 4
below and can run again.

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

The health check accepts any answer from the app, including an error page:
it shows that Hack's proxy reaches the app. In the run, the first request got
HTTP 500 because the sample app queried Postgres before it was ready; the
second run got 200.

## Steps

**1. Install `hack-next`.** The installer needs `curl`, `sha256sum` (or
`shasum`) and `mktemp`, installs `~/.hack-next/bin/hack-next` without sudo and
does not change PATH:

```sh
curl --fail --location --proto '=https' --tlsv1.2 \
  https://github.com/hack-dance/hack/releases/download/v5.0.0-next.34/hack-next-install.sh \
  --output hack-next-install.sh
sh hack-next-install.sh
export PATH="$HOME/.hack-next/bin:$PATH"
hack-next --version
```

Running the installer again for the same version changes nothing. Install at
run time, not in a Dockerfile: a `~/.hack-next` built into an image layer is
refused when the container starts.

**2. Set up Hack's proxy once for this Docker engine.** It creates Hack's shared
networks and starts its proxy. The logging containers (Loki, Alloy, Grafana)
are opt-in and stay off unless you run `hack-next global up --logging`. It
needs no sudo and asks nothing with `--no-interactive`. The first line keeps the
proxy on this machine's loopback address: without it, the proxy listens on every
interface, and on a machine whose firewall lets in ports 80 and 443, anyone who
can reach it can open your app, and with logging on also query Hack's log store
(Loki, whose API has no authentication) and reach the Grafana log viewer's
sign-in page, which keeps its default admin password unless you change it:

```sh
hack-next config set --global proxy.bind_address 127.0.0.1
hack-next global install --no-interactive
```

Its output ends with a DNS note: Hack configures names only through
systemd-resolved, which containers rarely run, and skips that step. Nothing to
do; step 4 works without it.

**3. Start the project.** If the project has encrypted values, provide
`HACK_ENV_SECRET_KEY` through your environment's secret settings first, so it is
already in the environment. Never type the key on the command line, where it
lands in shell history. Then:

```sh
cd your-project
hack-next up --detach --no-interactive --json
```

`up` prints `{"ok": true, ...}` with the started services on stdout and
Compose's pull progress on stderr. If something is missing it prints one error
with a code and what to do; see
[When `hack up` cannot start the project here](cloud-environments.md#when-hack-up-cannot-start-the-project-here).

**4. Check it.** Use the project's host from `.hack/hack.config.json`
(`<project>.hack.local` for a fresh project; `hack-next open --json` prints it
as `url`):

```sh
curl --noproxy '*' --resolve myapp.hack.local:443:127.0.0.1 -k https://myapp.hack.local/
```

`--noproxy` keeps an inherited HTTPS proxy (common in sandboxes) from receiving
the request instead of this machine.

**5. Work with it.**

```sh
hack-next exec web -- printenv GREETING        # a command in a running service
hack-next logs web --no-follow --tail 50       # recent logs, then exit
hack-next down --no-interactive --json         # stop the project
```

Plain `hack-next logs` follows the logs until you stop it, even without a
terminal; give an agent `--no-follow`.

## Start a new project here

`hack-next init --auto --no-interactive` writes `.hack/` without questions: it
found a Bun app in the run and chose a Bun image for it (a community image on
its `latest` tag; pin or replace it before you rely on it). Add services to
`.hack/docker-compose.yml` by hand. Set values with `hack-next env set`; for a
secret, pipe it in so it never reaches your shell history:

```sh
hack-next env set GREETING "hello" --service web --no-interactive
printf %s "$TOKEN_FROM_YOUR_SECRET_STORE" | hack-next env set API_TOKEN --secret --value-stdin --service web --no-interactive
```

The first `--secret` value creates the project key in `.hack.secret.key` and
adds it to the project's `.gitignore`. Keep that file out of Git and give its
contents to other machines as `HACK_ENV_SECRET_KEY`.

## What is different from a laptop

- **Addresses.** On Linux, Hack's names (`*.hack`, `*.hack.local`) need
  systemd-resolved, which most containers and sandboxes do not run. The app
  still runs, and Hack's proxy answers on this machine's ports 80 and 443. Use
  `curl --resolve` as above. `hack-next open` prints the same hint and the URL.
- **HTTPS trust.** To drop `-k`, run `hack-next global trust --no-interactive`
  once and load the file it prints: `. ~/.hack/caddy/pki/caddy-host-trust-env.sh`.
  That covers curl, Node, Python and git without sudo; the system trust store
  steps it lists need root. This works when Docker is the system engine (a
  root-owned `/var/run/docker.sock` and a `docker` client in a system
  directory). With rootless Docker or Docker Desktop for Linux, Hack cannot
  confirm which certificate authority the running proxy uses and refuses to
  trust it automatically; keep `-k` for local checks there. Not part of this
  run.
- **Secrets.** Hack decrypts with `HACK_ENV_SECRET_KEY` at `up` time. It writes
  neither the key nor decrypted values to disk (the generated Compose override
  holds only `${NAME}` references). The containers' environment does hold the
  values, as on a laptop. `exec`, `logs` and `down` also read the key, so keep
  it in the environment of later shells too.
- **Persistence.** Images, volumes, `~/.hack` and `~/.hack-next` live with the
  Docker engine and home directory. After a restart, run
  `hack-next global up --no-interactive` before `up`: the proxy does not
  restart by itself. When the machine is recreated, run the steps again.

## HTTPS fails inside containers

Some machines end outbound TLS at a proxy that re-signs every certificate with
its own CA: corporate gateways, and some cloud agent sandboxes. The machine
trusts that CA through `SSL_CERT_FILE` or `NODE_EXTRA_CA_CERTS`. Containers get
neither the file nor the variables, so every HTTPS download inside one fails:

- Bun and Node: `SELF_SIGNED_CERT_IN_CHAIN`
- curl, git, Python: `certificate verify failed` or
  `self-signed certificate in certificate chain`

A service whose start command downloads packages then exits shortly after
`hack-next up` reported it started; `hack-next ps` shows `exited (1)`.

Hack can pass the machine's CA bundle to the containers. The setting is off by
default, also in cloud sandboxes. It is not in `5.0.0-next.34`; with that
version use the manual lines at the end of this section.

```sh
hack-next config set --global containers.host_ca_bundle auto
hack-next up --detach --no-interactive --json
```

| Value | What `hack-next up`, `hack-next restart` and `hack-next run` do |
| --- | --- |
| `off` (default) | Nothing. |
| `auto` | Use the file `SSL_CERT_FILE` names, else the one `NODE_EXTRA_CA_CERTS` names. With neither set, nothing. |
| a path | Use that file. It must be a whole bundle (public roots and your CA), like `SSL_CERT_FILE`. |

With a bundle, Hack copies it into `~/.hack/host-ca-bundles/`, mounts the copy
read-only at `/etc/hack/ca/host-ca-bundle.pem` in every service, and sets
`SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`
and `GIT_SSL_CAINFO` to that path. The copy also holds Hack's own local CA, so
containers keep trusting `*.hack` names.

- **The project file wins.** A CA variable a service sets under `environment`
  in the Compose file keeps its value. Variables from `env_file` are not read
  and are overridden.
- **A bundle that cannot be used stops the start.** A missing file, a
  directory or a file without a PEM certificate fails `hack-next up` with
  `E_CONFIG_INVALID` and a reason such as `host_ca_bundle_missing`. It is
  never skipped silently.
- **One start only:** `hack-next up --host-ca-bundle <auto|off|path>` overrides the
  setting for that command. A later `hack-next restart` or `hack-next run` reads the
  setting again, so use the setting for anything that should last.
- **Image builds are not covered.** A `build:` step that downloads over HTTPS
  (`RUN npm install`, `RUN apt-get update` from an HTTPS mirror) runs without
  the bundle. Give the Dockerfile the CA yourself, for example with a
  [build secret](https://docs.docker.com/build/building/secrets/), or build
  the image where no proxy re-signs TLS.
- **Compose backend only.** The native backend does not apply the setting:
  `hack-next up --host-ca-bundle` is refused there, and a start with the setting on
  prints a notice (`host_ca_bundle_native_unsupported`).
- **Not at login.** A project marked for automatic start (`hack-next up --always`)
  is not started at login while the setting adds the mount. Automatic start
  admits only Hack's own two trust files as bind mounts and refuses anything
  else with `compose_inputs_require_manual_start`. Start the project with
  `hack-next up`.
- **Hint:** while the setting is off and the machine sets one of the two
  variables, `hack-next doctor` prints one line that names the setting.

**Hack versions without the setting.** Add this to each service that downloads
over HTTPS, in the project's `.hack/docker-compose.yml`:

```yaml
    volumes:
      - ${SSL_CERT_FILE}:/ca.crt:ro
    environment:
      NODE_EXTRA_CA_CERTS: /ca.crt
      SSL_CERT_FILE: /ca.crt
```

With these lines a `bun install` of 298 packages passed in a sandbox where it
had failed for every package. The edit ties the project file to machines that
set `SSL_CERT_FILE`; remove it once the setting is available.

## What does not work here

- No DNS for Hack's names without systemd-resolved (use `--resolve`).
- No native backend: it is Apple Silicon macOS only.
- Without a Docker daemon (and the right to start one) `hack-next up` cannot
  run the project. It says so and stops; env and host commands still work, as
  on [Codex cloud](cloud-codex.md).
