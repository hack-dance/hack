# Any Linux machine with Docker

> **Verified on 2026-11-19** with `hack` built from `next` at `6447491b33`, in
> a fresh Ubuntu 24.04 x86_64 container: a user without sudo, a private Docker
> Engine 29.1.3 with Compose 2.40.3, and a project with one encrypted value.
> The commands below ran as written, except step 1, which copied in the built
> binary. Step 1 now installs the stable release; that install was not part of
> this run.

This page is for a machine or sandbox you can open a shell on: a cloud VM, a
CI runner, a container with its own Docker daemon, a remote dev box. The same
`.hack/` folder you use on your laptop brings the project up here. Hack is not
a sandbox. It runs inside whatever machine you give it, with that machine's
isolation.

## What you need

- Linux on x86_64 or arm64. The published archives need glibc.
- A Docker Engine your user can reach, and Docker Compose v2. Check with
  `docker info` and `docker compose version`. Without them Hack stops at once
  and says which one is missing.
- Outbound network access to Docker Hub and the registries your project uses.
- The `hack` command (step 1).
- If the project defines lifecycle processes (`lifecycle.processes`) or
  long-running `up.before` hooks and does not set `lifecycle.runner` to
  `"supervisor"`, `tmux`: Hack runs those processes in a tmux session.
- If the project has encrypted values: its key, which goes in
  `HACK_ENV_SECRET_KEY`.

You do not need sudo, a browser or a desktop.

## Steps

**1. Install `hack`.** The release installer needs `curl` and `tar` and
installs `~/.hack/bin/hack` without sudo:

```sh
curl -fsSL https://github.com/hack-dance/hack/releases/latest/download/hack-install.sh | HACK_INSTALL_NONINTERACTIVE=1 bash
export PATH="$HOME/.hack/bin:$PATH"
hack --version
```

`HACK_INSTALL_NONINTERACTIVE=1` accepts the installer's defaults: it adds
`~/.hack/bin` to your shell profile and runs `hack global install` once, with
the proxy on every interface. Step 2 moves the proxy to loopback.

The verified run built `hack` from source instead (see
[Qualify a fresh Linux host](https://github.com/hack-dance/hack/blob/next/docs/guides/linux-host-qualification.md))
and copied `dist/hack` to `~/.local/bin/hack`. If you build your own and the
project sets `lifecycle.runner` to `"supervisor"`, also copy
`dist/hack-lifecycle-supervisor` beside `hack`: `hack up` refuses to start such
a project without it. The release archive includes it.

**2. Set up Hack's proxy once for this Docker engine.** It creates Hack's shared
networks and starts its proxy. The logging containers (Loki, Alloy, Grafana)
are opt-in and stay off unless you run `hack global up --logging`. It needs no
sudo and asks nothing with `--no-interactive`. The first line keeps the proxy
on this machine's loopback address: without it, the proxy listens on every
interface, and on a machine whose firewall lets in ports 80 and 443, anyone who
can reach it can open your app, and with logging on also query Hack's log store
(Loki, whose API has no authentication) and reach the Grafana log viewer's
sign-in page, which keeps its default admin password unless you change it:

```sh
hack config set --global proxy.bind_address 127.0.0.1
hack global install --no-interactive
```

**3. Start the project:**

If the project has encrypted values, provide `HACK_ENV_SECRET_KEY` through your
environment's secret settings first, so it is already in the environment. Never
type the key on the command line, where it lands in shell history. Then:

```sh
cd your-project
hack up --detach --no-interactive --json
```

`hack up` prints `{"ok": true, ...}` with the started services. If something
is missing it prints one error with a code and what to do; see
[When `hack up` cannot start the project here](cloud-environments.md#when-hack-up-cannot-start-the-project-here).

**4. Check it.** Use the project's host from `.hack/hack.config.json`
(`hello.hack.local` for a fresh project using the default suffix):

```sh
curl --noproxy hello.hack.local --resolve hello.hack.local:443:127.0.0.1 -k https://hello.hack.local/
```

You should see your app's page. `--noproxy` keeps an inherited HTTPS proxy
(common in sandboxes) from receiving the request instead of this machine. In the verified run, the first `global install`
took 33 seconds (it pulls images) and `up` took 3 seconds.

## What is different from a laptop

- **Addresses.** On Linux, Hack's names (`*.hack`, `*.hack.local`) need
  systemd-resolved, which most containers and sandboxes do not run. The app
  still runs, and Hack's proxy answers on this machine's ports 80 and 443. Use
  `curl --resolve` as above. `hack open` prints the same hint and the URL.
- **HTTPS trust.** To drop `-k`, run `hack global trust --no-interactive` once
  and load the file it prints: `. ~/.hack/caddy/pki/caddy-host-trust-env.sh`.
  That covers curl, Node, Python and git without sudo; the system trust store
  steps it lists need root. This works when Docker is the system engine (a
  root-owned `/var/run/docker.sock` and a `docker` client in a system
  directory), as in the verified run. With rootless Docker or Docker Desktop
  for Linux, Hack cannot confirm which certificate authority the running proxy
  uses and refuses to trust it automatically; keep `-k` for local checks there.
- **Secrets.** Hack decrypts with `HACK_ENV_SECRET_KEY` at `up` time. It writes
  neither the key nor decrypted values to disk (the generated Compose override
  holds only `${NAME}` references). The containers' environment does hold the
  values, as on a laptop.
- **Persistence.** Images, volumes and `~/.hack` live with the Docker engine and
  home directory. When the machine is recreated, run steps 2 and 3 again.

## HTTPS fails inside containers

Some machines end outbound TLS at a proxy that re-signs every certificate with
its own CA: corporate gateways, and some cloud agent sandboxes. The machine
trusts that CA through `SSL_CERT_FILE` or `NODE_EXTRA_CA_CERTS`. Containers get
neither the file nor the variables, so every HTTPS download inside one fails:

- Bun and Node: `SELF_SIGNED_CERT_IN_CHAIN`
- curl, git, Python: `certificate verify failed` or
  `self-signed certificate in certificate chain`

A service whose start command downloads packages then exits shortly after
`hack up` reported it started; `hack ps` shows `exited (1)`.

Hack can pass the machine's CA bundle to the containers. The setting is off by
default, also in cloud sandboxes:

```sh
hack config set --global containers.host_ca_bundle auto
hack up --detach --no-interactive --json
```

| Value | What `hack up`, `hack restart` and `hack run` do |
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
  directory or a file without a PEM certificate fails `hack up` with
  `E_CONFIG_INVALID` and a reason such as `host_ca_bundle_missing`. It is
  never skipped silently.
- **One start only:** `hack up --host-ca-bundle <auto|off|path>` overrides the
  setting for that command. A later `hack restart` or `hack run` reads the
  setting again, so use the setting for anything that should last.
- **Image builds are not covered.** A `build:` step that downloads over HTTPS
  (`RUN npm install`, `RUN apt-get update` from an HTTPS mirror) runs without
  the bundle. Give the Dockerfile the CA yourself, for example with a
  [build secret](https://docs.docker.com/build/building/secrets/), or build
  the image where no proxy re-signs TLS.
- **Compose backend only.** The native backend does not apply the setting:
  `hack up --host-ca-bundle` is refused there, and a start with the setting on
  prints a notice (`host_ca_bundle_native_unsupported`).
- **Not at login.** A project marked for automatic start (`hack up --always`)
  is not started at login while the setting adds the mount. Automatic start
  admits only Hack's own two trust files as bind mounts and refuses anything
  else with `compose_inputs_require_manual_start`. Start the project with
  `hack up`.
- **Hint:** while the setting is off and the machine sets one of the two
  variables, `hack doctor` prints one line that names the setting.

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
- Without a Docker daemon (and the right to start one) there is no way to run
  the project. `hack up` says so and stops.
