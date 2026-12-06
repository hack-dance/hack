# Trial: Hack setup in a Claude Code cloud session (2026-12-04)

One agent, one session, default cloud environment. Task given to the agent: "set
this project up with Hack and get its dev environment running here". Sources
used: the docs in this repository on `next`, GitHub release pages, and the CLI's
own help. `src/` was not read. Paths are shortened: `~` is the home directory,
`<repo>` is this checkout, `<tmp>` is a temp folder outside it.

## Result in one paragraph

A v5 prerelease (`hack-next` 5.0.0-next.34) installed and ran. A throwaway
project with one public image started and answered through Hack's proxy; from
`dockerd` start to a served page the commands took about 28 seconds. This
repository's own project (`.hack/`, the docs site) did **not** start as
committed: its image build runs `apt-get` against `deb.debian.org`, which the
default network policy blocks. `https://hack.foo` is blocked too, so the docs
had to be read from the repository.

Section 10 is a second pass, after the owner allowed `hack.foo` and
`deb.debian.org` in a new environment. Section 11 is a fresh session on that
environment. Sections 1 to 9 describe the default environment and are left as
first written, except where marked "Corrected".

State after all four passes: this repository's project starts in neither
environment as committed. In the default one the image cannot build. In the
one with allowed hosts the image builds, and then the container's own
`bun install` fails TLS verification. Section 12 is a fourth pass: with the
CA bundle mounted into the service and the repository's root `package.json`
mounted too (two uncommitted edits to `.hack/docker-compose.yml`), the docs
site served HTTP 200 on every page tried.

## 1. Sandbox facts

| Item | Value |
| --- | --- |
| OS / arch | Ubuntu 24.04.5 LTS, x86_64, kernel 6.18 (Firecracker microVM) |
| User | `uid=0(root)`, home is the root user's; `sudo` binary present |
| Init | PID 1 is the VM's own process helper, not systemd. `systemctl is-system-running` prints `offline`. No systemd-resolved. |
| CPU / RAM / disk | 4 CPUs, 15 GiB RAM, no swap, 60 GiB free on `/` |
| Docker binaries | `docker` 29.9.3, `dockerd`, `containerd`, `runc`, Compose v5.7.1. No `dockerd-rootless.sh`, no `podman`. |
| Docker daemon at session start | **Not running.** No `/var/run/docker.sock`. `service docker status`: "Docker is not running". |
| Starting it | `dockerd` (rootful, plain, in the background) was ready in 1.4 s. overlayfs, cgroup v1 (cgroupfs driver). The daemon picks up the session's HTTPS proxy for pulls by itself. Rootless: not tried, the binary is not installed. |
| Ports 80 / 443 | Hack's proxy bound `127.0.0.1:80` and `127.0.0.1:443` without trouble. |
| Other tools | `curl`, `git`, `tar`, `unzip`, `jq`, `tmux`, `bun` 1.4.4, `node` 22. Missing: `mkcert`, `caddy`, `gum`, `fzf`. |
| Env vars that identify it | `CLAUDE_CODE_REMOTE=true`, `CLAUDE_CODE_REMOTE_ENVIRONMENT_TYPE=cloud_default`, `IS_SANDBOX=1`, `CLAUDECODE=1`. Also set: `HTTPS_PROXY` (a local proxy on loopback), `NO_PROXY`, and CA variables that point at the sandbox's CA bundle (`SSL_CERT_FILE`, `CURL_CA_BUNDLE`, `NODE_EXTRA_CA_CERTS`, `GIT_SSL_CAINFO`, `REQUESTS_CA_BUNDLE`). |

### Network (default policy: "Limited" with package managers allowed)

Outbound HTTPS from the host goes through the session proxy, which re-signs TLS.
DNS inside the VM answers only for allowed hosts. Containers get no proxy
variables; they reach allowed hosts directly.

| Host | From the host | Note |
| --- | --- | --- |
| `github.com`, `api.github.com`, `raw.githubusercontent.com`, release asset downloads | reachable | installer and archives download fine |
| `hack.foo` | **blocked** | `curl: (56) CONNECT tunnel failed, response 403`; the name does not resolve; the agent's web-fetch tool fails with `ENOTFOUND` |
| `registry-1.docker.io`, `ghcr.io`, `gcr.io`, `public.ecr.aws` | reachable | pulls work; one anonymous pull got `429 Too Many Requests` from Docker Hub and worked on retry 4 minutes later |
| `registry.npmjs.org`, `pypi.org` | reachable | also from inside containers (`bun install` in a container worked) |
| `archive.ubuntu.com`, `security.ubuntu.com` | reachable | `apt-get update` works in an `ubuntu:24.04` container |
| `deb.debian.org`, `security.debian.org` and five other Debian mirror names | **blocked** | no DNS answer; `apt-get update` fails in Debian-based images, including during `docker build` |
| `dl-cdn.alpinelinux.org`, `quay.io` | no DNS answer | only the name lookup was tested |

## 2. Step log

Seconds are measured per command.

| # | Step | Command | Result | s |
| --- | --- | --- | --- | --- |
| 1 | Probe sandbox | `uname`, `id`, `nproc`, `free`, `df`, `docker info` | facts above; `docker info`: "failed to connect to the docker API at unix:///var/run/docker.sock" | 0.7 |
| 2 | Reach `hack.foo` | `curl https://hack.foo/` and `/llms.txt` | `CONNECT tunnel failed, response 403`, twice | 0.5 |
| 3 | Reach `hack.foo` with the agent's web-fetch tool | fetch `https://hack.foo/` | `getaddrinfo ENOTFOUND hack.foo` | 7.5 |
| 4 | Start Docker | `(nohup dockerd > <log> 2>&1 &)` then poll `docker info` | "API listen on /var/run/docker.sock" | 1.4 |
| 5 | Switch to v5 line | `git fetch origin next && git checkout next` | at `a64e5802` | 7.0 |
| 6 | Find install command | read 7 files, see section 3 | prerelease command found in the 7th | n/a |
| 7 | Check what "latest" is | GitHub releases API | `releases/latest` is `v4.3.1`; newest prerelease is `v5.0.0-next.35`; the guide pins `next.34` | 2.0 |
| 8 | Download prerelease installer | `curl --fail --location --proto '=https' --proto-redir '=https' --tlsv1.2 https://github.com/hack-dance/hack/releases/download/v5.0.0-next.34/hack-next-install.sh --output hack-next-install.sh` | 6857 bytes | 0.4 |
| 9 | Review it | `less` is interactive; read it with `grep` instead | 126 lines; downloads a manager, checks its SHA-256 | n/a |
| 10 | Install | `sh hack-next-install.sh` | `{"selected":"5.0.0-next.34",...}`, "Installed the Compose backend. The native backend is Apple Silicon macOS only." Installs `~/.hack-next` (264 MB). PATH unchanged. | 11.2 |
| 11 | Version, as the task said | `hack --version` | `hack: command not found` (the command is `hack-next`) | 0 |
| 12 | Version | `~/.hack-next/bin/hack-next --version` | `hack v5.0.0-next.34` | 0.4 |
| 13 | Doctor, before machine setup | `hack-next doctor` | exit 1; 58 checks; 2 errors (`network:hack-dev: Missing`, `network:hack-logging: Missing`), each with "run: hack global install". Printed next steps say `hack global up` and `hack doctor --fix`. | 0.9 |
| 14 | Proxy on loopback | `hack-next config set --global proxy.bind_address 127.0.0.1` | "Updated ~/.hack/hack.config.json" | 0.3 |
| 15 | Machine setup | `hack-next global install --no-interactive` | exit 0. Installed managed mutagen, created networks, pulled and started Caddy and CoreDNS. "Linux DNS result: skipped" (no systemd-resolved). hackd not started (candidate run). | 8.6 |
| 16 | **Start this repo's project** | `hack-next up --detach --no-interactive --json` (in `<repo>`) | **exit 1.** stdout: `{"ok": false, "error": {"code": "E_COMPOSE_FAILED", "message": "docker compose up failed (exit 1) during Compose image build/pull and container creation", ...}}`. stderr, from the build: `Could not resolve 'deb.debian.org'`, then `E: Unable to locate package inotify-tools`. | 12.9 |
| 17 | After the failure | `hack-next ps` | "0 services / nothing running. try: hack up", exit 0 | 0.4 |
| 18 | | `hack-next logs --no-follow` | no output, exit 0 | 0.4 |
| 19 | | `hack-next open --json` | `"url": "https://hack-cli.hack.local", "dns": "unresolved"` plus a hint with a `curl --noproxy ... --resolve ...` command. `open docs --json` gives `https://docs.hack-cli.hack.local`. | 0.4 |
| 20 | Diagnose (after the fact) | `docker run --rm busybox ...`, `getent hosts ...` | containers have no proxy variables; Debian mirror names do not resolve anywhere in the VM | 3 |
| 21 | Config check | `hack-next config validate` | "Compose project configuration is valid." | 0.4 |
| 22 | Env: add | `hack-next env add TRIAL_GREETING hello-from-trial --no-interactive` | "Updated <repo>/.hack/hack.env.default.yaml • shared repo env • scope=global" | 0.4 |
| 23 | Env: list | `hack-next env list` | `TRIAL_GREETING global set`; `project_key missing` | 0.4 |
| 24 | Env: get | `hack-next env get TRIAL_GREETING` | `hello-from-trial` | 0.3 |
| 25 | Host command with env | `hack-next env exec printenv TRIAL_GREETING`; `hack-next host exec -- sh -c 'echo "greeting=$TRIAL_GREETING"'`; `hack-next env exec --shell 'echo "g=$TRIAL_GREETING"'` | all three print the value | 0.4 each |
| 26 | Doctor as JSON | `hack-next doctor --json` | exit 0; 43 ok, 15 warn, 0 error (DNS, optional tools, CA not exported yet, `.hack/.gitignore` managed block) | 1.7 |
| 27 | Repo's dependency service | `HACK_DEPS_USER="$(id -u):$(id -g)" hack-next run --profile deps deps` | exit 0; "589 packages installed" inside an `oven/bun` container | 12.6 |
| 28 | **Throwaway project: init** | in an empty `<tmp>/hello`: `hack-next init --auto --no-interactive` | exit 0, asked nothing. See section 5. | 0.4 |
| 29 | Edit | replaced the placeholder service with `image: nginx:1.27-alpine` and `caddy.reverse_proxy: "{{upstreams 80}}"` | | n/a |
| 30 | Start | `hack-next up --detach --no-interactive --json` | `{"ok": true, ... "started": ["app"] ...}`. stderr: "WARN: Caddy Local CA cert not found; internal TLS trust is disabled. Run `hack global trust`". | 5.0 |
| 31 | | `hack-next ps` | `app  https://hello.hack.local  running` | 0.4 |
| 32 | | `hack-next logs --no-follow --tail 5` | nginx worker lines | 0.4 |
| 33 | | `hack-next open --json` | URL, `"dns": "unresolved"`, hint with the curl command | 0.4 |
| 34 | Fetch page, hint's command | `curl --noproxy 'hello.hack.local' --resolve 'hello.hack.local:443:127.0.0.1' 'https://hello.hack.local/'` | `curl: (60) SSL certificate problem` | 0 |
| 35 | Fetch page, guide's command | same with `-k` | "Welcome to nginx!" | 0 |
| 36 | Same without `--noproxy` | | `CONNECT tunnel failed, response 403` (the sandbox proxy takes the request) | 0 |
| 37 | Trust | `hack-next global trust --no-interactive` | exit 0. "System trust not changed ... It needs root (sudo)" and two long `sudo` commands (the session already is root). Wrote `~/.hack/caddy/pki/caddy-host-trust-env.sh`. | 0.7 |
| 38 | Fetch page without `-k` | `. ~/.hack/caddy/pki/caddy-host-trust-env.sh` then the command from step 34 | `200`. With that file loaded, `curl` to GitHub and npm and `git ls-remote` still worked. | 0 |
| 39 | Env into a container | `hack-next env add TRIAL_COLOR teal --no-interactive`, `hack-next exec app -- printenv TRIAL_COLOR` | exit 1, with "Env for service "app" changed since it started ... Run `hack restart app`" | 0.7 |
| 40 | | `hack-next restart app --no-interactive`, then the same `exec` | `teal` | 2.4 + 0.5 |
| 41 | One-off container | `hack-next run app -- sh -c 'echo one-off color=$TRIAL_COLOR'` | `one-off color=teal` | 1.1 |
| 42 | Experiment (after the fact, not committed): Ubuntu base | temporarily changed `.hack/docs/Dockerfile` to `FROM ubuntu:24.04` with Node copied from the Node image, then `hack-next up --detach --no-interactive --json` in `<repo>` | `{"ok": true, ... "started": ["docs"]}`; the image built, `bun install` ran in the container | 24.0 |
| 43 | Fetch the docs site | `curl --noproxy docs.hack-cli.hack.local --resolve docs.hack-cli.hack.local:443:127.0.0.1 -k https://docs.hack-cli.hack.local/` | **HTTP 500** on `/` and every `/docs/...` page tried; `/llms.txt` and `/llms-full.txt` return 200. Log: `./app/page.tsx:45:1 Error: Module not found: Can't resolve '../../package.json'` (and the same for `../../scripts/docs/versions.json`). `/app/package.json` does not exist in the container. | 189 polling |
| 44 | Clean up | `hack-next down --prune-caches --yes --no-interactive` in `<repo>` | stopped; removed the two cache volumes | 10.8 |
| 45 | | `hack-next down --no-interactive` in `<tmp>/hello`, delete the folder | stopped | 1.8 |
| 46 | | `hack-next projects prune --no-interactive` | `E_INTERACTIVE_REQUIRED ... Pass --json to apply the prune non-interactively`; with `--json` it removed the `hello` entry | 0.4 |
| 47 | | `hack-next global down --no-interactive`, stop `dockerd`, restore the Dockerfile, delete the test env file and installed `node_modules` | done; `git status` clean apart from the ignored `.hack/.internal/` | 0.9 |

Whole run, first probe to cleanup: about 12 minutes of wall-clock time.

## 3. Finding the install command

`https://hack.foo` could not be opened, so "start from hack.foo" became "start
from `README.md` on `next`". Files opened, in order:

1. `README.md`: `curl -fsSL https://github.com/hack-dance/hack/releases/latest/download/hack-install.sh | bash`. Says nothing about which version that is.
2. `docs/versions/v5/install.md`: the same command, under a v5 heading.
3. `docs/versions/v5/guides/cloud-claude-code.md`: the same command with `HACK_INSTALL_NONINTERACTIVE=1`, inside a session hook.
4. `docs/versions/v5/guides/cloud-environments.md`: no install command; links to 5.
5. `docs/versions/v5/guides/cloud-linux-docker.md`: the same command; says "installs the stable release".
6. `docs/guides/prereleases.md`: found by listing `docs/guides/`; points to 7.
7. `docs/guides/candidate-install.md`: the prerelease command, pinned to `v5.0.0-next.34`, with a Linux section.

Ambiguities and failures:

- `releases/latest` is `v4.3.1` today. Every v5 page (2, 3, 5) gives a command
  that installs v4. None of them says so, and none links to the prerelease
  installer. Whether the v5 pages' later commands work on 4.3.1 was not tested.
- No page under `docs/versions/v5/` (outside `originals/`) contains
  `hack-next-install`. **Corrected in the second pass:** the published site
  does have the page, at `/docs/v5/native/install` ("Install the prerelease").
  It is listed in `llms.txt`; the home page and `/docs/v5/install` do not link
  to it. See section 10.
- The prerelease installs `hack-next`, not `hack`, and does not touch PATH.
  Every command in the cloud guides is written as `hack ...`.
- The guide says `less hack-next-install.sh`; an agent has no pager.
- The newest prerelease is `next.35`; the guide names `next.34`. Followed as
  written.

## 4. This repository's project: where it stops

`hack-next up` stops in the image build for the `docs` service.
`.hack/docs/Dockerfile` is `FROM node:24.22.1-bookworm-slim` and runs
`apt-get update && apt-get install ... git ca-certificates inotify-tools`. The
sandbox does not resolve `deb.debian.org`. The CLI's JSON says only
`E_COMPOSE_FAILED ... during Compose image build/pull and container creation`;
the cause is in Compose's stderr.

With a temporary, uncommitted Ubuntu base (step 42) the service started, and
then the site returned HTTP 500 because `site/app/page.tsx` imports
`../../package.json`, which `.hack/docker-compose.yml` does not mount into the
container. This was seen only on the modified image, so it is reported as
likely, not proven, for the committed one.

Without any container: `config validate`, `env add/list/get`, `env exec`,
`host exec`, `doctor` and `doctor --json` all worked. `run --profile deps deps`
(an image that needs no build) worked too.

## 5. What `init` asked and assumed

`hack-next init --auto --no-interactive` in an empty folder that is not a Git
repository asked nothing and exited 0. It assumed:

- project name `hello` from the folder name, `dev_host` `hello.hack.local`;
- one placeholder service `app`: `image: imbios/bun-node:latest`,
  `command: bun run dev -- --port 3000 --host 0.0.0.0`, the folder mounted at
  `/app`, Caddy labels for port 3000, networks `hack-dev` and `default`;
- `hack.env.default.yaml` with no values, `secretsprovider: project_key`.

It warned: "No runnable service was found in this repository, so
.hack/docker-compose.yml has a placeholder service "app" ... Set its image and
command to how this project starts before hack up". It also wrote
`.hack/README.md`, `.hack/.gitignore` and left an empty-looking
`.hack/.hack-staging/` directory (it holds one `.gitignore`). There is no flag
to give the image, command or port, so the Compose file has to be edited by
hand after `init`.

## 6. Where a new agent gets stuck, by time cost

1. **The project's image cannot build** (about 5 minutes including the
   experiment, and not solved). The error envelope does not name the cause;
   the agent has to read build output, then work out that the sandbox blocks
   Debian mirrors while allowing Ubuntu ones.
2. **The site answers 500 after the build works** (about 3.5 minutes, mostly
   waiting). Looks like a project issue, not a sandbox one.
3. **Finding the v5 installer** (7 files, about 1 minute here because the files
   were local). The v5 pages give the v4 command. With the site blocked, the
   only route was listing `docs/guides/` in the repository. (Corrected: on the
   site the route is `llms.txt`, 4 pages; see section 10.)
4. **`hack.foo` is blocked** (3 failed attempts, about 10 seconds, then a change
   of plan).
5. **`hack` does not exist after a prerelease install** (seconds, but it applies
   to every documented command and to the CLI's own printed next steps).
6. **Docker is installed but not running** (seconds once known; the guide lists
   it under "Not known yet").
7. **HTTPS check fails without `-k`** (seconds). `hack open --json` prints the
   command without `-k`; the trust step is mentioned later in the same hint.
8. **`global trust` asks for `sudo` while running as root** (seconds; the
   no-sudo env file is enough for `curl`).
9. **`projects prune --no-interactive` refuses** (seconds; `--json` applies it).

## 7. Shortest sequence that worked

For a project whose images pull, or build from Ubuntu-based images. Each line
ran in this session; total about 28 seconds of command time.

```sh
# Claude Code cloud session: root, Ubuntu 24.04, Docker installed but stopped
pgrep -x dockerd >/dev/null || (nohup dockerd >/var/log/dockerd.log 2>&1 &)
for i in $(seq 1 30); do docker info >/dev/null 2>&1 && break; sleep 1; done

curl --fail --location --proto '=https' --proto-redir '=https' --tlsv1.2 \
  https://github.com/hack-dance/hack/releases/download/v5.0.0-next.34/hack-next-install.sh \
  --output /tmp/hack-next-install.sh
sh /tmp/hack-next-install.sh
export PATH="$HOME/.hack-next/bin:$PATH"

hack-next config set --global proxy.bind_address 127.0.0.1
hack-next global install --no-interactive

cd your-project            # for a new one: hack-next init --auto --no-interactive, then edit .hack/docker-compose.yml
hack-next up --detach --no-interactive --json
hack-next global trust --no-interactive
. "$HOME/.hack/caddy/pki/caddy-host-trust-env.sh"
curl --noproxy your-project.hack.local --resolve your-project.hack.local:443:127.0.0.1 https://your-project.hack.local/
```

Differences from what ran: the installer was downloaded to a scratch folder,
not `/tmp`, and the trust env file was loaded in a subshell.

For this repository, nothing shorter exists in the default environment: the
environment's allowed hosts need `deb.debian.org` first, and that was not
tried.

## 8. Not done, and why

- **Reading `hack.foo`**: blocked by the network policy in the default
  environment. The repository docs on `next` were used instead. Done in the
  second pass (section 10).
- **Running this repository's docs site as committed**: blocked at
  `deb.debian.org`. No network-policy change was requested in the first pass,
  because the trial measures the default environment. Still not done after the
  second pass (section 10).
- **The stable installer** (`releases/latest`, v4.3.1): not run; the task was a
  v5 prerelease.
- **Rootless Docker**: `dockerd-rootless.sh` is not installed.
- **The session hook, a setup script, and `HACK_ENV_SECRET_KEY`**: not tried.
  No secret or key was created; only two made-up plain values.
- **Session pause and resume**: not tried, so nothing is known about what
  survives.
- **DNS for `*.hack.local`**: not available (no systemd-resolved) and not
  configured; `--resolve` was used.
- **System trust store**: the printed `sudo` commands were not run.
- **The logging stack** (`global up --logging`) and `hackd`: not started.
- **A provider preview URL**: none was looked for.

## 9. Suggestions

Docs:

1. On `docs/versions/v5/install.md` and the three cloud pages, say which
   version `releases/latest` installs today, and link the prerelease installer
   (`/docs/v5/native/install` on the site) from them and from the home page's
   install block. Wording: "Until 5.0 is released, this command installs Hack 4. To
   run v5 now on Linux, use the prerelease installer:" followed by the command
   from `docs/guides/candidate-install.md`.
2. In `cloud-claude-code.md`, replace "Not known yet" with: "`dockerd` is not
   running at session start; `dockerd &` as root is ready in about 2 seconds.
   Ports 80 and 443 bind on loopback."
3. Same page, network paragraph: "The default allowlist covers Docker Hub,
   `ghcr.io`, GitHub downloads, npm, PyPI and Ubuntu's package mirrors. It does
   not cover `deb.debian.org`, so an image that runs `apt-get` on a Debian base
   fails to build until you add that host to the environment's allowed hosts.
   `hack.foo` is not covered either; read the docs in the repository."
4. Same page: the hook checks `[ -x "$HOME/.hack/bin/hack" ]` and calls `hack`.
   Give the `hack-next` variant, or say the hook is for stable only.
5. Put `hack global trust --no-interactive` and the trust env file in the cloud
   recipe before the `curl` check, or keep `-k` consistently. Say that loading
   the trust env file replaces the sandbox's own CA variables and that proxied
   HTTPS still worked afterwards in this run.
6. Replace `less hack-next-install.sh` with wording that works without a
   pager, for example "read it (`less`, or `cat` in an agent session)".
7. In `getting-started.md`, next to `hack init --auto`, show the two-line edit
   for "one service from a public image" (image and upstream port).
8. Note that Docker Hub can answer `429` to anonymous pulls from shared
   sandbox addresses, and that a retry or a pre-pull in the setup script helps.

Installer:

9. A flag or printed line for the missing `hack` name on a machine with no
   stable install, for example `sh hack-next-install.sh --link-hack`, or print
   "`hack` is not installed; every documented `hack ...` command is
   `hack-next ...` here".
10. A documented non-interactive one-liner for the prerelease, like the stable
    `curl ... | HACK_INSTALL_NONINTERACTIVE=1 bash`.

CLI messages:

11. `hack-next doctor`, `global install`, `exec` and `init` print bare
    `hack ...` next steps (`hack global up`, `hack doctor --fix`,
    `hack init && hack up`, `hack restart app`). `candidate-install.md` says a
    candidate never does that.
12. `E_COMPOSE_FAILED` in `--json`: add the last error line of the failed step
    to `detail`, and when it is a name-resolution failure during a build, add
    "this machine's network policy may block that host".
13. `global trust` when the user is root: run the two system-store steps
    directly, or say "you are root; run these without sudo". Today it says it
    "needs root (sudo)".
14. `hack open --json` in a sandbox: print a command that works as pasted,
    either with `-k` or after the trust step.
15. `hack open --json` with no target printed `https://hack-cli.hack.local`,
    which no service of this project serves; the routed host is
    `docs.hack-cli.hack.local`.
16. `hack logs` after a failed `up` prints nothing and exits 0. One line such
    as "no containers; the last `up` failed during image build" would help.
17. `projects prune`: accept `--yes`, or apply under `--no-interactive`.
18. `init`: flags for a non-interactive first service, for example
    `--image nginx:1.27-alpine --port 80`; remove `.hack/.hack-staging/` when
    it finishes.
19. `global install`: say where "managed mutagen" is downloaded from, so a
    blocked host can be named.

Project (this repository's `.hack/`):

20. `.hack/docs/Dockerfile` needs `deb.debian.org`. An Ubuntu base, or a base
    image that already has `git` and `inotify-tools`, would build in this
    sandbox's default policy.
21. `.hack/docker-compose.yml` does not mount the root `package.json` that
    `site/app/page.tsx` imports. Check whether the docs site returns 500 under
    `hack up` on an unmodified image.
22. `hack env add` reported `.hack/hack.env.default.yaml` as "shared repo env",
    and this repository's `.gitignore` ignores that file.

## 10. Second pass: after the owner allowed two hosts

The owner asked for the network policy to be changed. A new personal
environment was created for this repository with the same limited network plus
`hack.foo` and `deb.debian.org`, and the running session was moved onto it
(network only; the VM was not replaced).

| # | Step | Result | s |
| --- | --- | --- | --- |
| 48 | `curl https://hack.foo/`, `/llms.txt`, `/docs/v5/install` | 200 for all three, within seconds of the change | 0.8 |
| 49 | `curl https://deb.debian.org/debian/dists/bookworm/InRelease` from the host | 200 (through the session proxy) | 0.3 |
| 50 | `getent hosts hack.foo deb.debian.org` | no answer: plain DNS in the VM still does not resolve either name | 0 |
| 51 | `docker run --rm busybox nslookup deb.debian.org` | `NXDOMAIN` | 1 |
| 52 | Restart `dockerd`, `hack-next global up --no-interactive` | "Global infra is up" | 15.6 |
| 53 | `hack-next up --detach --no-interactive --json` in `<repo>`, unmodified | exit 1, `E_COMPOSE_FAILED`. stderr: `unexpected status from HEAD request to https://registry-1.docker.io/v2/library/node/manifests/24.22.1-bookworm-slim: 429 Too Many Requests` | 3.0 |
| 54 | Same, one retry | same `429` | 1.9 |
| 55 | Clean up: `hack-next global down --no-interactive`, stop `dockerd` | done | 1 |

What this shows:

- Allowing a host changes what the session **proxy** lets through. It did not
  change name lookups inside the running VM. Containers do not use the proxy,
  so `docker build` still cannot reach `deb.debian.org` in this session. The
  environment's own note says tools that bypass the proxy keep the earlier
  rules until the machine is replaced. A new session on the new environment was
  tried afterwards; see section 11.
- The repository's project therefore still did not start. This time it stopped
  earlier, at Docker Hub's anonymous rate limit (two `429` answers in a row for
  an image that had pulled about 30 minutes earlier).

Finding the install command from `https://hack.foo`, now that it opens:

1. Home page: `brew install hack-dance/tap/hack`, `hack global install`, and
   "Without Homebrew: docs/v5/install". The header shows `v4.3.1` and
   "native preview v5.0.0-next.34".
2. `/docs/v5/install`: the `releases/latest` command (v4.3.1). No link to the
   prerelease installer.
3. `/llms.txt`: lists "Install the prerelease" and "Prerelease channels".
4. `/docs/v5/native/install`: the pinned `hack-next-install.sh` command, the
   same one used in step 8.

Four pages, and the step from 2 to 3 is a guess: nothing on the home page or
the install page points to page 4. Page 4 sits under "Native backend (beta)"
and opens with "The native backend is a beta for Apple Silicon macOS", so a
Linux reader has to read past that to learn it also installs the Compose-only
Linux build. `/docs/v5/guides/cloud-claude-code` on the site is the same text
as in the repository ("Not run yet", `releases/latest`).

Raw markdown: `/llms.txt` (6 KB) and `/llms-full.txt` (1.6 MB, contains the
prerelease page) return 200. Per-page markdown does not exist:
`/docs/v5/install.md` and `.mdx` return 404.

Additional suggestions from this pass:

23. `cloud-claude-code.md`: "Adding a host to the environment's allowed hosts
    takes effect for the session's HTTPS proxy at once, but containers and
    `docker build` resolve names directly and only see the new host in a new
    session. Add the hosts your images need before starting the session."
24. Link "Install the prerelease" from the home page's install block and from
    `/docs/v5/install`, and say in its first paragraph that it is also the v5
    install for Linux.
25. Serve each docs page as markdown (for example `/docs/v5/install.md`), or
    say on `llms.txt` that `llms-full.txt` is the only raw form.
26. In the cloud recipe, pre-pull the project's base images in the
    environment's setup script, so a session does not depend on Docker Hub's
    anonymous limit at start.

## 11. Third pass: a fresh session on the environment with allowed hosts

A second agent session was started on the new environment, on unmodified `next`
(by then at `74c4107f`), with the same prerelease. It changed no files.

| # | Step | Result | s |
| --- | --- | --- | --- |
| 56 | `curl` to `https://hack.foo/` and `https://deb.debian.org/debian/dists/bookworm/InRelease` | 200, 200 | 1 |
| 57 | `getent hosts hack.foo deb.debian.org` | both resolve | 0 |
| 58 | Start `dockerd` | up on the first poll | 1 |
| 59 | `docker run --rm busybox:1.36 nslookup deb.debian.org` | resolves inside a container | 2 |
| 60 | Download and run `hack-next-install.sh` (same command as step 8) | `hack v5.0.0-next.34` | 11 |
| 61 | `hack-next config set --global proxy.bind_address 127.0.0.1`, `hack-next global install --no-interactive` | "Global infra is up" | 24 |
| 62 | **`hack-next up --detach --no-interactive --json`** in `<repo>` | **exit 0**, `{"ok":true,... "started":["docs"] ...,"durationMs":20500}`. The apt step fetched from `deb.debian.org`; "Image hack-cli-docs Built". No `429`. | 21 |
| 63 | `hack-next ps`, right after | `docs  https://docs.hack-cli.hack.local  running` | 0 |
| 64 | Poll the page for 4 minutes (the `curl --noproxy ... --resolve ... -k` form) | `502` from Hack's proxy at first, then no answer. Never 200, never 500. | 250 |
| 65 | `docker ps -a`, `docker logs hack-cli-docs-1`, `hack-next ps` | container `Exited (1)` 36 s after start; `ps` now says `exited (1)`. Log: `bun install v1.4.4`, then for every package `error: SELF_SIGNED_CERT_IN_CHAIN downloading tarball ...` | 1 |
| 66 | Host: `curl -sv --noproxy '*' https://registry.npmjs.org/` | `issuer: O=Anthropic; CN=Egress Gateway SDS Issuing CA (production)`, verify ok, 200 | 0 |
| 67 | Container: `docker run --rm curlimages/curl -sv https://registry.npmjs.org/` and `https://github.com/` | same issuer, `self-signed certificate in certificate chain (19)`, both fail | 2 |
| 68 | Container: `oven/bun:1.4.4`, `bun add is-odd`, no CA | fails, `SELF_SIGNED_CERT_IN_CHAIN` | 2 |
| 69 | Same with the host's CA bundle mounted at `/ca.crt` and `-e NODE_EXTRA_CA_CERTS=/ca.crt -e SSL_CERT_FILE=/ca.crt` | passes, `installed is-odd@3.0.1` | 2 |
| 70 | `hack-next up --help`, `hack-next env --help` | no option for a CA bundle or proxy settings for project containers | 0 |
| 71 | Back in the first session's VM, after it had moved to the new environment: `docker run --rm oven/bun:1.4.4 ... bun add is-odd` | fails, `SELF_SIGNED_CERT_IN_CHAIN`. The same VM ran `bun install` in a container successfully in step 27, while on the default environment. | 3 |

What this shows:

- In a new session the allowed host works everywhere, including inside
  containers and `docker build`. The build blocker from section 4 is gone.
- On the environment with allowed hosts, all outbound HTTPS is re-signed by the
  sandbox's egress CA, also for hosts listed in `NO_PROXY` and also from
  containers. The host trusts that CA through its CA variables; containers get
  neither the bundle nor the variables. Any HTTPS download inside a project
  container fails verification. On the default environment the same download
  from a container passed (steps 27 and 42). The difference was observed twice
  (step 71 in the same VM before and after the move, and the fresh session);
  why the two environments differ was not established.
- Giving the container the host's CA bundle fixes it (step 69). Hack has no
  documented way to do that for project containers.
- `up --json` said `ok: true` and `ps` said `running` for a service that
  exited 36 seconds later.
- The HTTP 500 from step 43 could be neither confirmed nor ruled out on the
  committed image: the dev server never started.

Additional suggestions from this pass:

27. `cloud-claude-code.md`: "On an environment with custom allowed hosts, HTTPS
    from containers is re-signed by the sandbox's CA and fails verification
    (`SELF_SIGNED_CERT_IN_CHAIN`). Mount the file `SSL_CERT_FILE` points to
    into the service and set `NODE_EXTRA_CA_CERTS` and `SSL_CERT_FILE` to it."
    Say that the default environment did not need this in this trial.
28. CLI: an opt-in way to pass the host's CA bundle into project containers,
    for example a `hack up` option or a project setting that mounts the bundle
    and sets the usual CA variables. `hack global trust` already builds a
    combined bundle for the host.
29. `hack up --detach --json`: in the cloud recipe, follow it with a check that
    the service is still running (`hack ps` after the app's start time, or
    `--wait`, which was not tested here), since a container that fails in its
    start command is reported as started.
30. When a service exits right after `up`, `hack ps` or `hack logs` could show
    the first error line of the container log.


## 12. Fourth pass: CA bundle mounted into the `docs` service

Asked for by the owner: retry `hack up` with the CA bundle mounted in the
container. Run in the first session's VM, which by now resolves
`deb.debian.org` on the host and inside containers (it could not right after
the move in section 10). Tree: detached `origin/next` at `73643b9b`, CLI
`hack-next` 5.0.0-next.34. The edits below were made to the working copy of
`.hack/docker-compose.yml` only, never committed, and reverted with
`git checkout` afterwards.

Edit A, the CA bundle (3 lines, `docs` service):

```yaml
    volumes:
      - ${SSL_CERT_FILE}:/ca.crt:ro
    environment:
      NODE_EXTRA_CA_CERTS: /ca.crt
      SSL_CERT_FILE: /ca.crt
```

| # | Command | Result | s |
|---|---------|--------|---|
| 72 | start `dockerd`; `docker run --rm busybox:1.36 nslookup deb.debian.org` | resolves | 2 |
| 73 | edit A; `hack-next config validate` | `Compose project configuration is valid.` | 8 |
| 74 | `hack-next global install --no-interactive` | rc 0 | 7 |
| 75 | `hack-next up --detach --no-interactive --json` | rc 1, `E_COMPOSE_FAILED`, `composePhase: images`: Docker Hub `429 Too Many Requests` on the `node:24.22.1-bookworm-slim` manifest. Third time in this trial. | 3 |
| 76 | `docker pull node:24.22.1-bookworm-slim` | same 429 | 1 |
| 77 | Workaround, labelled: `docker pull mirror.gcr.io/library/node:24.22.1-bookworm-slim`, then `docker tag` it as `node:24.22.1-bookworm-slim` | pulled and tagged | 4 |
| 78 | `hack-next up --detach --no-interactive --json` | rc 0, `ok: true`, `started: ["docs"]`, image built from the committed Dockerfile (apt step passed) | 25 |
| 79 | container log | `298 packages installed [4.55s]`, `Ready in 302ms`. No TLS error. Edit A fixes the `bun install` failure from section 11. | - |
| 80 | curl `/`, `/docs/v5/install`, `/docs/v5/guides/cloud-claude-code`, `/llms.txt` through Hack's proxy | 500, 500, 500, 200. First answer 6 s after `up` returned. `ps` says `running`. | 6 |
| 81 | container log (diagnosis after the failure; read `site/app/page.tsx` lines 45-46 and the Compose mounts) | `./app/page.tsx:45:1 Module not found: Can't resolve '../../package.json'` and the same for `../../scripts/docs/versions.json`. In the container `/app/package.json` does not exist: the Compose file mounts `docs`, `scripts/docs` and parts of `site`, not the repository's root `package.json`. `/app/scripts/docs/versions.json` does exist. | - |
| 82 | Edit B, labelled experiment: add `- ../package.json:/app/package.json:ro` (first try also mounted `../bun.lock`; removed again, not needed); `hack-next up --detach --no-interactive --json` | rc 0 | 8 |
| 83 | curl the same four paths | 200, 200, 200, 200. `/docs/v5/install` has `<title>Install \| Hack</title>`. First 200 on `/` 10-14 s after `up` returned. Both module errors are gone with the one extra mount. | 14 |
| 84 | `hack-next usage`; `docker stats --no-stream` | `docs` 1.4 GiB of its 6 GiB limit, 81 PIDs, 0.2% CPU idle (34.9% while compiling); proxy 21 MiB, DNS 10 MiB | 3 |
| 85 | `hack-next down --prune-caches --yes --no-interactive`; `hack-next global down`; `git checkout -- .hack/docker-compose.yml`; back on the trial branch; mirror tag removed; `dockerd` stopped | rc 0, tree clean, no containers left | 9 |

What this shows:

- This repository's docs site runs in a Claude Code cloud session with two
  changes to `.hack/docker-compose.yml`: the CA bundle (edit A, needed only
  where the sandbox re-signs HTTPS) and the root `package.json` mount (edit B).
- Edit B is not a sandbox matter. As committed on `next` at `73643b9b`, the
  Hack-managed docs container answers 500 on the home page and on docs pages
  because `site/app/page.tsx` imports a file the Compose file does not mount.
  This confirms step 43 on the committed image. Not checked: whether it also
  fails on a Mac, and which commit introduced the import.
- Docker Hub's anonymous rate limit is a recurring blocker from these
  sandboxes (steps 75-76). The public Docker Hub mirror `mirror.gcr.io` was
  reachable and had the same tag.
- No font or other blocked-host error appeared in the log.

Additional suggestions from this pass:

31. `.hack/docker-compose.yml`, `docs` service: mount `../package.json` at
    `/app/package.json` read-only (or stop importing the root `package.json`
    from `site/app/page.tsx`). Add a check that curls `/` in the Hack-managed
    docs container, so a missing mount fails a test instead of a first visit.
32. Suggestion 28, concrete form: when the host has a CA bundle variable set
    (`SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`) and the project opts in, Hack adds
    the mount and the variables in its generated Compose override, the same
    place it already puts env and local-directory overrides. Then no project
    file needs editing per sandbox. Edit A is the tested shape.
33. `cloud-claude-code.md` and `cloud-linux-docker.md`: on `429 Too Many
    Requests` from Docker Hub, name a mirror
    (`mirror.gcr.io/library/<image>:<tag>`) or `docker login`, since a retry
    does not help inside the rate-limit window.
