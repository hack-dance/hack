# Cursor cloud agents

> **Run on 2026-12-04 with `5.0.0-next.34`, in a local container reproducing
> the documented environment; not run in the service.** The container was
> built from the Dockerfile below and run privileged, with `/run` cleared on
> each boot as in a VM. `install` ran, the container was then replaced by one
> with the same disk and no processes (as a saved Build is restored), and
> `start` ran: `install` 14 s, `start` 36 s with the project's images not yet
> pulled (Docker CE image build 89 s). The provider's documentation was read on 2026-12-04
> ([setup](https://docs.grok.com/build/agents-window/cloud-agent/setup),
> [builds](https://docs.grok.com/build/agents-window/cloud-agent/builds)).

Cloud agents run in Ubuntu VMs. Cursor documents a Docker setup through a
Dockerfile named in `.cursor/environment.json`. A Build runs `install` and
saves the disk, including Docker's data directory, so pulled images survive
between agents. Processes do not: `start` runs on every agent start.

Until 5.0 is stable, these files install the v5 prerelease as `hack-next`; see
[the hub page](cloud-environments.md#until-50-is-stable-the-pages-install-the-v5-prerelease).

## Files to commit

Copy [`examples/cloud/cursor/.cursor`](https://github.com/hack-dance/hack/tree/next/examples/cloud/cursor/.cursor)
into the repository.

`.cursor/environment.json`:

<!-- include: examples/cloud/cursor/.cursor/environment.json -->
```json
{
  "build": { "dockerfile": "Dockerfile", "context": ".." },
  "install": "sudo service docker start && sh .cursor/hack-install.sh",
  "start": "sudo service docker start && sh .cursor/hack-start.sh"
}
```

`.cursor/Dockerfile`: the parts of Cursor's documented Docker recipe that
matter here. Use Docker CE as Cursor does: Ubuntu's own `docker.io` package
ships no `/etc/init.d/docker`, so `sudo service docker start` fails with
`docker: unrecognized service`. Hack is not installed here: a `~/.hack-next`
built into an image layer is refused at run time.

<!-- include: examples/cloud/cursor/.cursor/Dockerfile -->
```dockerfile
# Docker CE (it ships the /etc/init.d/docker script `service docker start`
# needs; Ubuntu's docker.io package does not), fuse-overlayfs, legacy
# iptables and a sudo user in the docker group. Hack itself is installed by
# .cursor/hack-install.sh at run time, not here.
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl git sudo fuse-overlayfs iptables tmux \
 && install -m 0755 -d /etc/apt/keyrings \
 && curl -fsSL https://download.docker.com/linux/ubuntu/gpg -o /etc/apt/keyrings/docker.asc \
 && echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/ubuntu noble stable" \
      > /etc/apt/sources.list.d/docker.list \
 && apt-get update && apt-get install -y --no-install-recommends \
      docker-ce docker-ce-cli containerd.io docker-compose-plugin \
 && rm -rf /var/lib/apt/lists/*
RUN update-alternatives --set iptables /usr/sbin/iptables-legacy \
 && update-alternatives --set ip6tables /usr/sbin/ip6tables-legacy
RUN mkdir -p /etc/docker && printf '{"storage-driver":"fuse-overlayfs"}\n' > /etc/docker/daemon.json
RUN (id ubuntu >/dev/null 2>&1 || useradd -m -s /bin/bash ubuntu) \
 && echo 'ubuntu ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/ubuntu \
 && usermod -aG docker ubuntu
USER ubuntu
```

`.cursor/hack-install.sh` runs once per Build. It installs Hack and pulls the
proxy images into the saved disk:

<!-- include: examples/cloud/cursor/.cursor/hack-install.sh -->
```sh
#!/bin/sh
# Cursor "install": runs in the VM once per Build, and the disk is then saved.
# Install Hack here, not in the Dockerfile: a channel built into an image
# layer is refused at run time.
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
"$hack" --version
```

`.cursor/hack-start.sh` runs on every agent start. Hack's proxy containers do
not restart by themselves, so it starts them before the project. Without
`global up`, `5.0.0-next.34` and `5.0.0-next.35` reported `"ok": true` while nothing answered on
port 443:

<!-- include: examples/cloud/cursor/.cursor/hack-start.sh -->
```sh
#!/bin/sh
# Cursor "start": runs on every agent start. Containers do not survive a
# saved Build, and Hack's proxy does not restart on its own, so start it first.
set -eu
hack="$HOME/.hack-next/bin/hack-next"
for i in $(seq 1 30); do docker info >/dev/null 2>&1 && break; sleep 1; done
"$hack" global up --no-interactive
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

**Secret:** in the Cursor dashboard, **Cloud Agents → Secrets**, add
`HACK_ENV_SECRET_KEY` as an *Environment Variable* or *Runtime Secret*. A *Build
Secret* is not visible to the running agent.

**Environment:** in **Cloud Agents → Environments**, create an environment for
the repository and set its **environment.json location** to that repository. A
new environment defaults to **None (skip environment.json)**, which ignores the
files above. Builds use the files from the default branch.

## Alternative: start from the Hack runtime image

`ghcr.io/hack-dance/hack:next` (`:latest` once v5.0.0 ships) is a plain Debian
image that already includes `hack`, `hack-lifecycle-supervisor`,
`hack-config-compiler`, the Docker CLI, Compose v2, `git`, `curl` and `tmux`,
with no custom entrypoint. Start the Dockerfile `FROM` it and add the Docker
Engine setup above, or copy the binaries into your own Dockerfile:

```dockerfile
FROM ghcr.io/hack-dance/hack:next AS hack
FROM ubuntu:24.04
COPY --from=hack /usr/local/bin/hack /usr/local/bin/hack-lifecycle-supervisor /usr/local/bin/hack-config-compiler /usr/local/bin/
```

These images publish with the next prerelease and did not resolve when this
page was checked on 2026-12-04, so this alternative was not part of the run.
An image ships `hack` itself (no `hack-next` channel), so the image-layer
refusal above does not apply; commands are then `hack`, not `hack-next`. Check that `sudo service docker start` works with the Docker
package you install: Ubuntu's `docker.io` failed it in the run, and Debian's
was not checked.

With an image, edit the two `.cursor` scripts: delete the install block in
`hack-install.sh` (from `if ! "$hack" --version` to its `fi`) and change the
line `hack="$HOME/.hack-next/bin/hack-next"` to `hack=hack` in both, so they use
the image's `hack` instead of downloading a `hack-next` channel.

## Cloud credentials

Cursor's
[security and network](https://docs.grok.com/build/agents-window/cloud-agent/security-network)
page says to prefer short-lived OIDC tokens over long-lived keys, and that a
cloud agent can mint a signed JWT from a local socket to present to AWS, GCP,
Azure or Vault. It gives no setup steps for the provider side. For private
resources it names Tailscale userspace networking or Cloudflare Tunnel.
*Runtime Secrets* are redacted from the agent's output; *Build Secrets* reach
only the Docker build. Not tested here.

## Check it

The start output ends with `hack: https://<project host> answers (HTTP <code>)`.
To check again, ask the agent to run (with your project's host):

```sh
curl --noproxy '*' --resolve myapp.hack.local:443:127.0.0.1 -k https://myapp.hack.local/
```

## Expected differences

- No DNS for Hack's names: use `curl --resolve`.
- Forwarded ports send their own host name, which Hack's proxy has no route for
  yet.

## Not known yet

Only a service run can show these: whether a restored Build keeps
`~/.hack-next` usable (the run kept the same disk; a restore that gives the
home directory a new device or inode makes the installer refuse it, and
`hack-install.sh` must then run in a fresh home), the VM's CPU architecture,
and whether systemd-resolved runs.
