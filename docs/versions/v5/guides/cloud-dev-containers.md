# GitHub Codespaces and dev containers

> **Dev container: verified on 2026-11-19** with the Dev Container CLI 0.90.0
> on Linux x86_64 and `hack` built from `next` at `6447491b33`.
> `devcontainer up` with the files then committed started the project with no
> other command. That run's install script copied in the built binary; the
> release installer shown below was not part of it.
>
> **GitHub Codespaces: not run yet.** It reads the same `devcontainer.json`.

## What you need

- A repository with a working `.hack/` folder.
- For Codespaces: a GitHub account that can create codespaces on the repository.
  Locally: Docker and the [Dev Container CLI](https://github.com/devcontainers/cli)
  or an editor that supports dev containers.
- If the project has encrypted values: its key, stored as a secret named
  `HACK_ENV_SECRET_KEY`.

## Files to commit

`.devcontainer/devcontainer.json` — add the Hack Dev Container Feature
(`ghcr.io/hack-dance/hack/features/hack:1`) alongside `docker-in-docker`:

```json
{
  "name": "hack project",
  "image": "mcr.microsoft.com/devcontainers/base:ubuntu-24.04",
  "features": {
    "ghcr.io/devcontainers/features/docker-in-docker:2": {},
    "ghcr.io/hack-dance/hack/features/hack:1": { "version": "next" }
  },
  "remoteUser": "vscode",
  "containerEnv": {
    "HACK_NO_INTERACTIVE": "1"
  },
  "postStartCommand": "hack config set --global proxy.bind_address 127.0.0.1 && hack global install --no-interactive && hack up --detach --no-interactive --json"
}
```

The `docker-in-docker` feature gives the container its own Docker Engine and
Compose. The Hack Feature verifies release checksums and installs `hack`,
`hack-lifecycle-supervisor`, and `hack-config-compiler` into `/usr/local/bin`
without running `hack global install` during image build (`"version": "next"`
during v5 prereleases; switch to `"latest"` or `"5.x"` once v5.0.0 ships).
`postStartCommand` runs on every start, so the project comes back after a stop.
A project with lifecycle processes also needs `tmux` (see
[Any Linux machine with Docker](cloud-linux-docker.md#what-you-need)).

If you prefer a prebuilt base image instead of a Feature, use
`"image": "ghcr.io/hack-dance/hack:next"` (`:latest` at v5.0.0), which already
includes `hack`, Docker CLI, Compose v2, and `tmux`, paired with
`docker-in-docker` or `docker-outside-of-docker`. That plain Debian image runs
as `root` and does not create a `vscode` user, so either omit `"remoteUser"` or
add `ghcr.io/devcontainers/features/common-utils:2` if you want a non-root user.

The key is not in the file. In Codespaces, add `HACK_ENV_SECRET_KEY` as a
Codespaces secret for the repository (**Settings → Secrets and variables →
Codespaces → New repository secret**); Codespaces gives it to the container's
processes, including `postStartCommand`. Locally, the Dev Container CLI does the
same with `--secrets-file`, a JSON file such as
`{"HACK_ENV_SECRET_KEY": "..."}` kept outside the repository with mode 0600.
`devcontainer up` runs the checkout's lifecycle hooks (such as
`postStartCommand`) with that key, so pass `--secrets-file`
only for a checkout you have reviewed (a contributor's branch can change those
files to send the key out). Codespaces does not give repository secrets to a
codespace created from a pull request branch in a fork (see GitHub's
[security in Codespaces](https://docs.github.com/en/codespaces/reference/security-in-github-codespaces#working-with-other-peoples-contributions-and-repositories)).

## Start it

Locally (verified):

```sh
devcontainer up --workspace-folder . --secrets-file <secrets-file>
```

In Codespaces (not run yet): create a codespace on the branch;
`postStartCommand` should start the project.

## Check it

In the container's terminal (use your project's host):

```sh
curl --noproxy hello.hack.local --resolve hello.hack.local:443:127.0.0.1 -k https://hello.hack.local/
```

In the verified run, `devcontainer up` started the project. The key came from `--secrets-file`, the page printed `token-present`,
and the key did not appear in the CLI's output.

## What is different from a laptop

- **Addresses.** The container has no DNS for Hack's names. Use
  `curl --resolve` inside it, or the `hack open` hint, which prints the same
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

- The Hack Dev Container Feature (`"version": "next"`) has been tested locally
  with `@devcontainers/cli features test`, while the earlier full
  `devcontainer up` project run used a `hack` built from source. Stable
  `"version": "latest"` / `"5.x"` becomes usable once `v5.0.0` ships.
- Browser preview through forwarded ports (see Addresses).
