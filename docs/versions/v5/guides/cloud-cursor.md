# Cursor cloud agents

Cursor cloud agents run in Ubuntu VMs. Cursor supports a Docker setup through a
Dockerfile named in `.cursor/environment.json`. A Build runs `install` and
saves the disk, including Docker's data directory, so pulled images survive
between agents. Processes do not: `start` runs on every agent start. (These
steps were verified in a local privileged Ubuntu 24.04 container matching the
documented Build and start flow; verify restored disk behavior in your Cursor
environment.)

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
    https://github.com/hack-dance/hack/releases/download/v5.0.0-next.40/hack-next-install.sh \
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
not restart by themselves, so it starts them before the project:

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

Use `hackdance/hack:next` from Docker Hub as the base image and add the
Docker Engine setup above. This Debian image includes the Hack executables,
Docker CLI, Compose v2, `git`, `curl` and `tmux`. It has no custom entrypoint.

If you use another base, copy all four Hack executables into the same directory.
Some commands still call `hack-cli-compat`, even when `hack --version` works
without it. Install the Docker CLI and Compose v2 separately in this case.

```dockerfile
FROM hackdance/hack:next AS hack
FROM ubuntu:24.04
COPY --from=hack /usr/local/bin/hack /usr/local/bin/hack-cli-compat /usr/local/bin/hack-lifecycle-supervisor /usr/local/bin/hack-config-compiler /usr/local/bin/
```

An image ships `hack` itself (no `hack-next` channel), so the image-layer
refusal above does not apply; commands are then `hack`, not `hack-next`. Verify
that `sudo service docker start` works with the Docker package you install
(Docker CE ships `/etc/init.d/docker`; Ubuntu's `docker.io` does not).

With an image, edit the two `.cursor` scripts: delete the install block in
`hack-install.sh` (from `if ! "$hack" --version` to its `fi`) and change the
line `hack="$HOME/.hack-next/bin/hack-next"` to `hack=hack` in both, so they use
the image's `hack` instead of downloading a `hack-next` channel.

## Cloud credentials

Cursor's
[security and network](https://docs.grok.com/build/agents-window/cloud-agent/security-network)
page recommends short-lived OIDC tokens over long-lived keys, and notes that a
cloud agent can mint a signed JWT from a local socket to present to AWS, GCP,
Azure or Vault. For private resources it supports Tailscale userspace networking
or Cloudflare Tunnel. *Runtime Secrets* are redacted from the agent's output;
*Build Secrets* reach only the Docker build.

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

## Caveats

If a restored Cursor Build gives `~/.hack-next` a new filesystem device or
inode, `hack-next` refuses the channel receipt; in that case run
`hack-install.sh` into a fresh home or use the runtime image alternative above.
