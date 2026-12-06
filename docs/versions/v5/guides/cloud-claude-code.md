# Claude Code on the web

> **Run on 2026-12-04 with `5.0.0-next.34`, in a local container reproducing
> the documented environment; not run in the service.** Ubuntu 24.04 x86_64 as
> root, with Ubuntu's `docker.io` and `docker-compose-v2` installed and no
> `dockerd` running, and outbound traffic only through an HTTPS proxy that
> allowed the hosts listed below. The hook below ran as a session start
> (`CLAUDE_CODE_REMOTE=true`, the key as a plain environment variable): 46 s to
> a running project, then 6 s on resume. The provider's documentation was read
> on 2026-12-04
> ([cloud environments](https://code.claude.com/docs/en/cloud-environments)).
> GitHub's per-repository proxy in the real service was not modeled.

Each cloud session is an Ubuntu 24.04 x86_64 VM that runs as root, with
`docker`, `dockerd` and `docker compose` installed. Until 5.0 is stable, the
hook installs the v5 prerelease as `hack-next`; see
[the hub page](cloud-environments.md#until-50-is-stable-the-pages-install-the-v5-prerelease).

## Set up the environment

Open the environment selector (the first control under the message box on the
new-session screen at claude.ai/code), choose **New environment**, and fill in:

**Environment variables:** add `HACK_ENV_SECRET_KEY=...` as an ordinary
environment variable. The dialog warns that anyone who uses the environment can
read these values, and it suggests a *network secret* instead. A network secret
never reaches the VM, though, and gives programs only a placeholder that cannot
decrypt anything. So for this key the environment variable is the only kind that
works; use a non-production key.

**Network access:** the default **Limited** with **Allow package managers**.
The run used these hosts: `github.com`, `api.github.com` and
`release-assets.githubusercontent.com` (Hack's installer and release),
`registry-1.docker.io`, `auth.docker.io` and
`production.cloudfront.docker.com` (Docker Hub images; layer downloads go to
the CloudFront host, and the pull failed until it was allowed). If a pull fails
with `Filtered` or a 403 from the proxy, add the named host under **Allowed
domains**. `hack-next global install` also tries to download mutagen from
`github.com/mutagen-io`; when that fails it only warns.

**Setup script:** leave Hack out of it. The setup script's result is saved and
restored for later sessions, and a `~/.hack-next` that comes back with a new
directory identity is refused. The hook installs Hack instead (about 7 s). To
save time on later sessions you may pre-pull the project's images there.

**Session hook** in the repository's `.claude/settings.json`. It runs on every
session start and resume, also in local sessions, so the script exits at once
outside the cloud. Copy the `.claude/` folder from
[`examples/cloud/claude-code`](https://github.com/hack-dance/hack/tree/next/examples/cloud/claude-code)
into the repository, merging `settings.json` into yours:

<!-- include: examples/cloud/claude-code/.claude/settings.json -->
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

<!-- include: examples/cloud/claude-code/.claude/hack-up.sh -->
```sh
#!/bin/sh
# SessionStart hook. Cloud sessions only; local sessions keep their own setup.
[ "${CLAUDE_CODE_REMOTE:-}" = "true" ] || exit 0
set -eu
cd "$CLAUDE_PROJECT_DIR"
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

Nothing in the install depends on Bun fetching packages: the installer uses
`curl`, and the downloads Hack makes itself honor `HTTPS_PROXY` (the run
installed through the proxy). The documented Bun proxy problem affects
`bun install` in your project, not Hack. `dockerd`, started by the hook,
inherits the session's proxy settings for image pulls.

## Cloud credentials

A browser sign-in cannot run here: Claude Code's documentation lists
"Interactive auth like AWS SSO" as not supported in cloud sessions. For API
keys and tokens it documents *network secrets*, which its proxy attaches to
requests for the hosts you list, so the key stays outside the VM. It documents
no OIDC or workload-identity federation; for private networks it points to
self-hosted environments. See
[cloud environments](https://code.claude.com/docs/en/cloud-environments).
Not tested here.

## Check it

The hook's output ends with `hack: https://<project host> answers (HTTP <code>)`.
To check again, ask the session to run (with your project's host):

```sh
curl --noproxy '*' --resolve myapp.hack.local:443:127.0.0.1 -k https://myapp.hack.local/
```

`--noproxy '*'` matters here: the session's HTTPS proxy would otherwise get the
request.

## HTTPS fails inside containers

Seen on 2026-12-04 on an environment with custom allowed hosts: a service's
start command could not download anything. `bun install` failed for every
package with `SELF_SIGNED_CERT_IN_CHAIN` (curl, Python and git report
`certificate verify failed` or `self-signed certificate in certificate chain`),
and the container exited about 36 seconds after `hack-next up --detach --json` had
printed `"ok": true`. The default environment did not need any of this in the
same trial.

The cause: the sandbox ends outbound TLS and re-signs it with its own CA. The
VM trusts that CA through `SSL_CERT_FILE` and `NODE_EXTRA_CA_CERTS`. Containers
get neither the file nor the variables.

Turn on Hack's host CA bundle setting once (add the line to
`.claude/hack-up.sh` above, before its `up` line):

```sh
"$hack" config set --global containers.host_ca_bundle auto
```

The setting is not in `5.0.0-next.34`, the version the hook installs. With
that version use the manual lines on the linked page.

`hack-next up` then mounts the VM's bundle read-only into every service and points
`SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`
and `GIT_SSL_CAINFO` at it. No project file changes.
[How the setting works](cloud-linux-docker.md#https-fails-inside-containers)
covers its values, its limits and the manual workaround for a Hack version
without it.

`"ok": true` from `hack-next up --detach --json` means the containers started, not
that each start command succeeded. After the app's usual start time, run
`hack-next ps`; a service that failed shows `exited (1)`, and `hack-next logs` has its
error.

## Expected differences

- No DNS for Hack's names in the VM: use `curl --resolve`, as above.
- No preview URL is documented. Check the app from inside the session.
- Running containers do not survive a paused or reclaimed VM. The session hook
  starts them again.

## Not known yet

Only a service run can show these: whether GitHub's proxy, which is limited to
the repositories attached to the session, lets the hook download
`hack-dance/hack` release assets (archive downloads of unattached repositories
are documented to fail with 403); whether `dockerd` already runs at session
start; and whether the VM allows binding ports 80 and 443. Hooks do not run in
sessions with several repositories; start one repository per session.
