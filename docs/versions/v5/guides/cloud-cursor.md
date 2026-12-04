# Cursor cloud agents

> **Not run yet.** This page follows the provider's documentation as read on
> 2026-11-18 ([setup](https://cursor.com/docs/cloud-agent/setup),
> [builds](https://cursor.com/docs/cloud-agent/builds)).
> The install step is the one in
> [Any Linux machine with Docker](cloud-linux-docker.md#steps).

Cloud agents run in Ubuntu VMs. Cursor documents a Docker setup in a
`.cursor/environment.json` Dockerfile. A Build keeps the disk, including
Docker's data directory, so pulled images survive between agents. Processes do
not.

## Files to commit

`.cursor/environment.json`:

```json
{
  "build": { "dockerfile": "Dockerfile", "context": ".." },
  "install": "sudo service docker start && hack config set --global proxy.bind_address 127.0.0.1 && hack global install --no-interactive",
  "start": "sudo service docker start && hack up --detach --no-interactive --json"
}
```

`.cursor/Dockerfile`: start from the plain v5 runtime image
(`ghcr.io/hack-dance/hack:next`, or `:latest` once v5.0.0 ships) — which already
includes `hack`, `hack-lifecycle-supervisor`, `hack-config-compiler`, the Docker
CLI, Compose v2, `git`, `curl`, and `tmux` with no custom entrypoint — or copy
the binaries into your existing Ubuntu Dockerfile in two lines:

```dockerfile
FROM ghcr.io/hack-dance/hack:next AS hack
COPY --from=hack /usr/local/bin/hack /usr/local/bin/hack-lifecycle-supervisor /usr/local/bin/hack-config-compiler /usr/local/bin/
```

Complete `.cursor/Dockerfile` with Cursor's documented Docker Engine setup
(`docker.io`, `fuse-overlayfs`, legacy iptables, and a sudo user in the `docker`
group):

```dockerfile
FROM ghcr.io/hack-dance/hack:next
RUN apt-get update && apt-get install -y --no-install-recommends \
      sudo docker.io fuse-overlayfs iptables \
 && rm -rf /var/lib/apt/lists/*
RUN update-alternatives --set iptables /usr/sbin/iptables-legacy \
 && update-alternatives --set ip6tables /usr/sbin/ip6tables-legacy
RUN mkdir -p /etc/docker && printf '{"storage-driver":"fuse-overlayfs"}\n' > /etc/docker/daemon.json
RUN (id ubuntu >/dev/null 2>&1 || useradd -m -s /bin/bash ubuntu) \
 && echo 'ubuntu ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/ubuntu \
 && usermod -aG docker ubuntu
USER ubuntu
```

**Secret:** in the Cursor dashboard, **Cloud Agents → Secrets**, add
`HACK_ENV_SECRET_KEY` as an *Environment Variable* or *Runtime Secret*. A *Build
Secret* is not visible to the running agent.

**Environment:** in **Cloud Agents → Environments**, create an environment for
the repository and set its **environment.json location** to that repository. A
new environment defaults to **None (skip environment.json)**, which ignores the
file above. Builds use the file from the default branch.

## Check it

Ask the agent to run (with your project's host):

```sh
curl --noproxy hello.hack.local --resolve hello.hack.local:443:127.0.0.1 -k https://hello.hack.local/
```

## Expected differences

- No DNS for Hack's names: use `curl --resolve`.
- Forwarded ports send their own host name, which Hack's proxy has no route for
  yet.

## Not known yet

The VM's CPU architecture and whether systemd-resolved runs. The first run
should record both.
