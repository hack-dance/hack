# Claude Code on the web

> **Not run yet.** This page follows the provider's documentation as read on
> 2026-11-18 ([cloud environments](https://code.claude.com/docs/en/cloud-environments)).
> The install step is the one in
> [Any Linux machine with Docker](cloud-linux-docker.md#steps).

Each cloud session is an Ubuntu 24.04 x86_64 VM that runs as root, with
`docker`, `dockerd` and `docker compose` installed. The default network
allowlist includes Docker Hub, `ghcr.io` and GitHub release downloads.

## Set up the environment

Open the environment selector (the first control under the message box on the
new-session screen at claude.ai/code), choose **New environment**, and fill in:

**Environment variables:** add `HACK_ENV_SECRET_KEY=...` as an ordinary
environment variable. The dialog warns that anyone who uses the environment can
read these values, and it suggests a *network secret* instead. A network secret
never reaches the VM, though, and gives programs only a placeholder that cannot
decrypt anything. So for this key the environment variable is the only kind that
works; use a non-production key.

**Network access:** the default **Limited** with **Allow package managers**
already covers Docker Hub, `ghcr.io` and GitHub release downloads.

**Setup script** (optional; it runs once, before the environment's variables are
set, and its result is cached): pre-pull large images so new sessions have them.

**Session hook** in the repository's `.claude/settings.json`. It runs on every
session start and resume, also in local sessions, so the script exits at once
outside the cloud. It installs `hack` with the release installer on first start
and starts the project:

```json
{
  "hooks": {
    "SessionStart": [
      {
        "matcher": "startup|resume",
        "hooks": [
          {
            "type": "command",
            "command": "sh \"$CLAUDE_PROJECT_DIR\"/.claude/hack-up.sh",
            "timeout": 600
          }
        ]
      }
    ]
  }
}
```

`.claude/hack-up.sh`:

```sh
#!/bin/sh
# Cloud sessions only; local sessions keep their own Hack setup.
[ "${CLAUDE_CODE_REMOTE:-}" = "true" ] || exit 0
set -eu
cd "$CLAUDE_PROJECT_DIR"
[ -x "$HOME/.hack/bin/hack" ] || curl -fsSL https://github.com/hack-dance/hack/releases/latest/download/hack-install.sh | HACK_INSTALL_NONINTERACTIVE=1 bash
export PATH="$HOME/.hack/bin:$PATH"
pgrep -x dockerd >/dev/null || (dockerd >/var/log/dockerd.log 2>&1 &)
for i in $(seq 1 30); do docker info >/dev/null 2>&1 && break; sleep 1; done
hack config set --global proxy.bind_address 127.0.0.1
hack global install --no-interactive
hack up --detach --no-interactive --json
```

## Check it

Ask the session to run (with your project's host):

```sh
curl --noproxy hello.hack.local --resolve hello.hack.local:443:127.0.0.1 -k https://hello.hack.local/
```

## HTTPS fails inside containers

Seen on 2026-12-04 on an environment with custom allowed hosts: a service's
start command could not download anything. `bun install` failed for every
package with `SELF_SIGNED_CERT_IN_CHAIN` (curl, Python and git report
`certificate verify failed` or `self-signed certificate in certificate chain`),
and the container exited about 36 seconds after `hack up --detach --json` had
printed `"ok": true`. The default environment did not need any of this in the
same trial.

The cause: the sandbox ends outbound TLS and re-signs it with its own CA. The
VM trusts that CA through `SSL_CERT_FILE` and `NODE_EXTRA_CA_CERTS`. Containers
get neither the file nor the variables.

Turn on Hack's host CA bundle setting once, before `hack up` (add the line to
`.claude/hack-up.sh` above):

```sh
hack config set --global containers.host_ca_bundle auto
```

`hack up` then mounts the VM's bundle read-only into every service and points
`SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`
and `GIT_SSL_CAINFO` at it. No project file changes.
[How the setting works](cloud-linux-docker.md#https-fails-inside-containers)
covers its values, its limits and the manual workaround for a Hack version
without it.

`"ok": true` from `hack up --detach --json` means the containers started, not
that each start command succeeded. After the app's usual start time, run
`hack ps`; a service that failed shows `exited (1)`, and `hack logs` has its
error.

## Expected differences

- No DNS for Hack's names in the VM: use `curl --resolve`, as above.
- No preview URL is documented. Check the app from inside the session.
- Running containers do not survive a paused or reclaimed VM. The session hook
  starts them again.

## Not known yet

Whether `dockerd` already runs at session start, and whether the VM allows
binding ports 80 and 443. The first run should record both. Hooks do not run in
sessions with several repositories; start one repository per session.
