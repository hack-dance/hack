# GitHub Codespaces and dev containers

> **Dev container: run on 2026-12-04 with `5.0.0-next.34`** and the Dev
> Container CLI 0.91.0 on Linux x86_64, with the files below as checked in.
> `devcontainer up --secrets-file` started the project with no other command
> in 52 s with the base image and feature already pulled (140 s with nothing
> cached, in an earlier `5.0.0-next.35` run of the same steps, where a stop and
> `devcontainer up` brought the project back in 22 s).
>
> **GitHub Codespaces: not run in the service.** It reads the same
> `devcontainer.json`.

Until 5.0 is stable, these files install the v5 prerelease as `hack-next`; see
[the hub page](cloud-environments.md#until-50-is-stable-the-pages-install-the-v5-prerelease).

## What you need

- A repository with a working `.hack/` folder.
- For Codespaces: a GitHub account that can create codespaces on the repository.
  Locally: Docker and the [Dev Container CLI](https://github.com/devcontainers/cli)
  or an editor that supports dev containers.
- If the project has encrypted values: its key, stored as a secret named
  `HACK_ENV_SECRET_KEY`.

## Files to commit

Copy [`examples/cloud/dev-containers/.devcontainer`](https://github.com/hack-dance/hack/tree/next/examples/cloud/dev-containers/.devcontainer)
into the repository.

`.devcontainer/devcontainer.json`:

<!-- include: examples/cloud/dev-containers/.devcontainer/devcontainer.json -->
```json
{
  "name": "hack project",
  "image": "mcr.microsoft.com/devcontainers/base:ubuntu-24.04",
  "features": {
    "ghcr.io/devcontainers/features/docker-in-docker:2": {}
  },
  "remoteUser": "vscode",
  "containerEnv": {
    "HACK_NO_INTERACTIVE": "1"
  },
  "onCreateCommand": "sh .devcontainer/install-hack.sh",
  "postStartCommand": "sh .devcontainer/hack-up.sh"
}
```

The `docker-in-docker` feature gives the container its own Docker Engine and
Compose. `onCreateCommand` installs Hack once, in the running container, as
the `vscode` user, and adds a small `hack-next` wrapper to `~/.local/bin`, which
Ubuntu's login profile puts on PATH. (A `remoteEnv` PATH entry built from
`${containerEnv:HOME}` does not work: that variable was empty in the run, so
the entry became `/.hack-next/bin`.) `postStartCommand` runs on every start, so
the project comes back after a stop.

`.devcontainer/install-hack.sh`:

<!-- include: examples/cloud/dev-containers/.devcontainer/install-hack.sh -->
```sh
#!/bin/sh
# onCreateCommand: install Hack for the container user. No sudo.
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
# A wrapper in ~/.local/bin, which Ubuntu's login profile puts on PATH, so
# terminals can type hack-next. (A symlink does not work: the launcher finds
# its install from its own path.)
mkdir -p "$HOME/.local/bin"
printf '#!/bin/sh\nexec "$HOME/.hack-next/bin/hack-next" "$@"\n' > "$HOME/.local/bin/hack-next"
chmod 755 "$HOME/.local/bin/hack-next"
"$hack" --version
```

`.devcontainer/hack-up.sh`:

<!-- include: examples/cloud/dev-containers/.devcontainer/hack-up.sh -->
```sh
#!/bin/sh
# postStartCommand: runs on every container start.
set -eu
hack="$HOME/.hack-next/bin/hack-next"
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

Do not install Hack in a Dockerfile or an image feature: a `~/.hack-next`
built into an image layer is refused when the container starts.

The key is not in the files. In Codespaces, add `HACK_ENV_SECRET_KEY` as a
Codespaces secret for the repository (**Settings → Secrets and variables →
Codespaces → New repository secret**); Codespaces gives it to the container's
processes, including `postStartCommand`. Locally, the Dev Container CLI does the
same with `--secrets-file`, a JSON file such as
`{"HACK_ENV_SECRET_KEY": "..."}` kept outside the repository with mode 0600.
`devcontainer up` runs the checkout's `onCreateCommand`, `postStartCommand`
and scripts with that key, so pass `--secrets-file` only for a checkout you have
reviewed (a contributor's branch can change those files to send the key out).
Codespaces does not give repository secrets to a codespace created from a pull
request branch in a fork (see GitHub's
[security in Codespaces](https://docs.github.com/en/codespaces/reference/security-in-github-codespaces#working-with-other-peoples-contributions-and-repositories)).

## Alternative: the Hack Dev Container Feature or runtime image

Instead of the two scripts, add the Hack Dev Container Feature
(`ghcr.io/hack-dance/hack/features/hack:1`) alongside `docker-in-docker`, and
run `hack` directly from `postStartCommand`:

```json
"features": {
  "ghcr.io/devcontainers/features/docker-in-docker:2": {},
  "ghcr.io/hack-dance/hack/features/hack:1": { "version": "next" }
},
"postStartCommand": "hack config set --global proxy.bind_address 127.0.0.1 && hack global install --no-interactive && hack up --detach --no-interactive --json"
```

The Feature verifies release checksums and installs `hack`,
`hack-lifecycle-supervisor` and `hack-config-compiler` into `/usr/local/bin`
without running `hack global install` during the image build (`"version":
"next"` during v5 prereleases; `"latest"` or `"5.x"` once v5.0.0 ships). It was
tested locally with `@devcontainers/cli features test`; a full
`devcontainer up` with it was not part of the run above.

For a prebuilt base image instead, use `"image": "ghcr.io/hack-dance/hack:next"`
(`:latest` at v5.0.0), which already includes `hack`, the Docker CLI, Compose
v2 and `tmux`, paired with `docker-in-docker` or `docker-outside-of-docker`.
That plain Debian image runs as `root` and creates no `vscode` user, so omit
`"remoteUser"` or add `ghcr.io/devcontainers/features/common-utils:2` for a
non-root user. These images publish with the next prerelease and did not resolve when this
page was checked on 2026-12-04, so this alternative was not part of the run.
An image ships `hack` itself (no `hack-next` channel), so the image-layer
refusal above does not apply; commands are then `hack`, not `hack-next`.

## Start it

Locally (run):

```sh
npx @devcontainers/cli@0.91.0 up --workspace-folder . --secrets-file <secrets-file>
```

The output ends with `hack: https://<project host> answers (HTTP <code>)` from
the health check, then the CLI's `{"outcome":"success",...}`.

In Codespaces (not run): create a codespace on the branch; `postStartCommand`
should start the project.

## Check it and work with it

In the container's terminal (use your project's host):

```sh
curl --noproxy '*' --resolve myapp.hack.local:443:127.0.0.1 -k https://myapp.hack.local/
hack-next logs web --no-follow --tail 50
```

`hack-next exec`, `logs` and `down` read the project key too. Locally, the
Dev Container CLI gives `--secrets-file` values only to the lifecycle commands
(`onCreateCommand`, `postStartCommand`), not to later shells or editor
terminals, and `devcontainer exec` has no `--secrets-file`. Without the key
those commands stop with `E_ENV_KEY_MISSING`. Pass it on stdin, so it never
appears in a command line. This form ran, with the key read from the same
secrets file:

```sh
jq -r .HACK_ENV_SECRET_KEY <secrets-file> |
  npx @devcontainers/cli@0.91.0 exec --workspace-folder . sh -c \
    'read -r HACK_ENV_SECRET_KEY && export HACK_ENV_SECRET_KEY && hack-next logs web --no-follow --tail 50'
```

In Codespaces the secret is in every terminal.

## Cloud credentials

Not covered: the Codespaces documentation on cloud-provider access was not
read for this page. Codespaces secrets arrive as environment variables.

## What is different from a laptop

- **Addresses.** The container has no DNS for Hack's names. Use
  `curl --resolve` inside it, or the `hack-next open` hint, which prints the same
  form. A Codespaces forwarded port (`https://<name>-<port>.app.github.dev`)
  sends its own host name, and Hack's proxy has no route for it yet, so
  forwarding 443 does not show the app.
- **Secrets.** Codespaces secrets are environment variables in the container.
  Anyone with access to the codespace can read them.
- **Persistence.** The `docker-in-docker` feature keeps Docker's data
  (`/var/lib/docker`: images, volumes, stopped containers) in a Docker volume,
  so it survives a stop and a rebuild. A rebuild replaces the container's own
  filesystem and reinstalls configured Features.

## What does not work yet

- Codespaces itself has not been run.
- Browser preview through forwarded ports (see Addresses).
