# Install

Start here: **1. Install** → [2. First project](getting-started.md).
Using v4? Follow [Upgrade from v4](upgrade.md) instead of a fresh install.

## Before you install

On Apple Silicon macOS, the standard Hack install bundles the native engine and
uses it by default; no Docker install is required for native projects. On Linux,
Intel macOS, or when pinning Docker Compose, you need a running
Docker-compatible engine with Docker Compose:

```sh
docker info
docker compose version
```

Hack supports macOS (Apple Silicon and Intel) and Linux (x86_64 and arm64,
glibc). On Linux, read [Linux host setup](../guides/linux-setup.md) and
[Linux certificate trust](../guides/linux-certificate-trust.md) before the
machine setup step below.

## Install the CLI

With Homebrew (macOS or Linux):

```sh
brew install hack-dance/tap/hack
```

Without Homebrew, use the release installer. It installs `~/.hack/bin/hack`,
offers to add that directory to your `PATH`, and offers to run
`hack native setup` on Apple Silicon macOS (where the native runtime is bundled
and default) or `hack global install` on platforms that default to Docker
Compose:

```sh
curl -fsSL https://github.com/hack-dance/hack/releases/latest/download/hack-install.sh | bash
```

To review the script before it runs, download it first:

```sh
curl -fsSL https://github.com/hack-dance/hack/releases/latest/download/hack-install.sh \
  --output hack-install.sh
less hack-install.sh
bash hack-install.sh
```

The installer checks the downloaded archive against a SHA-256 before it unpacks
or runs anything, and stops on a mismatch. The digest never comes from inside
the archive. It is, in order:

1. `HACK_INSTALL_SHA256`, if you set it;
2. the digest written into the installer for the release it was published with;
3. the `hack-<version>-SHA256SUMS` file of that release, fetched from GitHub.

`HACK_RELEASE_BASE_URL` points the archive download at a mirror. It does not
change where the digest comes from, so a mirror cannot swap the archive. This
protects against a changed archive; it still trusts the GitHub release itself.

On a host that cannot reach GitHub, set all three: the mirror, the version and
the digest (lowercase hex) from the release's `hack-<version>-SHA256SUMS` file:

```sh
HACK_RELEASE_BASE_URL=https://mirror.example/hack \
HACK_INSTALL_VERSION=<version> \
HACK_INSTALL_SHA256=<sha256> \
  bash hack-install.sh
```

Releases published before this check have no checksum file, and their own
installers do not verify the archive. To install one, run the current installer
with `HACK_INSTALL_VERSION` and a `HACK_INSTALL_SHA256` from a source you trust.

The installer keeps its download in a scratch folder under `TMPDIR` (`/tmp` when
unset), on Linux and macOS, and removes it when it exits.

Check the install:

```sh
hack --version
```

## Set up the machine

Run this once per machine. On Apple Silicon macOS installs with the bundled
native runtime, run `hack native setup` to prepare the native VM runtime and
local host routing:

```sh
hack native setup
```

On Linux, Intel macOS, or a machine configured for Docker Compose, run
`hack global install` to create `~/.hack`, start the shared proxy and local DNS,
and trust Hack's local certificate authority so `https://*.hack.local` works in
your browser:

```sh
hack global install                               # Linux, Intel macOS, or Compose-pinned machines
HACK_RUNTIME_BACKEND=compose hack global install  # default-native Apple Silicon Mac setting up Compose routing
```

Read the prompts for DNS and certificate trust. Some steps need your
administrator password.

- To see every Compose setup step, including the exact commands that run as
  root, without running anything: `hack global install --plan --json` (prefix
  with `HACK_RUNTIME_BACKEND=compose` on a default-native Apple Silicon Mac).
  For certificate trust alone: `hack global trust --plan --json`.
- On macOS, a non-interactive `hack global install` skips the optional `chafa`
  and `mkcert` and prints how to install them. If DNS needs `dnsmasq`, it stops
  with `E_INTERACTIVE_REQUIRED` and prints `brew install dnsmasq`. Pass
  `--install-brew-deps` to let Hack install them with Homebrew.
- Log history (Loki, Alloy and Grafana) is opt-in. Add it any time with
  `hack global up --logging`.

If something looks wrong, run `hack doctor`. Then continue to
[First project](getting-started.md).

## Update

On Apple Silicon macOS installs with the bundled native runtime, native is the
default engine; Docker Compose stays the default on Linux and Intel macOS, and
already-running Compose projects stay on Compose across upgrade until stopped.
Updates keep your projects, settings, and Docker volumes.

- Homebrew: `brew upgrade hack-dance/tap/hack`
- Release installer: `hack update`. It checks the archive against the SHA-256
  that GitHub records for the release file, and refuses a release that has none.

To check for a newer release without changing anything, run
`hack update --check --json --observe`. It prints the right upgrade command for
your install.

Installing a new CLI does not replace a running daemon. If `hackd` was running,
run `hack daemon start --json` after a Homebrew upgrade; it restarts the daemon
on the new version. `hack update` does this for you when the daemon runs as a
login service.

## Remove Hack

Stop your projects with `hack down` first. If you installed the login daemon,
run `hack daemon stop` and `hack daemon uninstall`.

- Homebrew: `brew uninstall hack-dance/tap/hack`
- Release installer: remove `~/.hack/bin/hack`. Keep the rest of `~/.hack` if
  you want its configuration and keys.

Removing the CLI does not undo host DNS or certificate trust, and does not
remove project files or Docker volumes.

## Choose the engine

The standard Apple Silicon macOS install bundles the native engine and uses it
by default when no explicit engine override is configured. Docker Compose stays
the default on Linux, Intel macOS, and installs without the bundled native
runtime. Stop a running project on its current engine before changing the
setting. Native and Compose keep separate volumes and images.

```sh
hack native setup                             # prepare the VM runtime once on Apple Silicon
hack status                                   # shows the active engine, source, and reason
```

Native projects do not need Docker. The standard Apple Silicon installer offers
to run `hack native setup` after installing the binary. Without a `docker`
executable on the current `PATH`, `hack global install` skips its Docker steps
(networks, proxy, DNS and logging containers) in one line and exits 0; when
Docker is installed while the native engine is active, `hack global install`
refuses without changing Docker routing and points to `hack native setup` or
`HACK_RUNTIME_BACKEND=compose hack global install`. Until `hack native setup`
has run, `hack status` and `hack doctor` say the native runtime is not set up
yet. If a project uses Compose features native cannot run yet, the Apple
Silicon default falls back to Docker Compose before startup (when Docker is
reachable) and prints one line naming how to pin Compose.

Use `hack config set runtime.engine compose` (project) or
`hack config set --global runtime.engine compose` (machine) to pin Compose on
Apple Silicon, or `native` to pin native explicitly without automatic fallback.
A project setting overrides the machine default. Set
`HACK_RUNTIME_BACKEND=compose` or `HACK_RUNTIME_BACKEND=native` to override both
settings for one command. See [native setup and first start](native/start.md).
