# Install

Start here: **1. Install** → [2. First project](getting-started.md).
Using v4? Follow [Upgrade from v4](upgrade.md) instead of a fresh install.

## Before you install

Hack runs your project's services with Docker Compose. You need a running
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
`hack global install` for you:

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

Check the install:

```sh
hack --version
```

## Set up the machine

Run this once per machine. It creates `~/.hack`, starts the shared proxy and
local DNS, and trusts Hack's local certificate authority so
`https://*.hack.local` works in your browser:

```sh
hack global install
```

Read the prompts for DNS and certificate trust. Some steps need your
administrator password.

- To see every step, including the exact commands that run as root, without
  running anything: `hack global install --plan --json`. For certificate trust
  alone: `hack global trust --plan --json`.
- On macOS, a non-interactive run skips the optional `chafa` and `mkcert` and
  prints how to install them. If DNS needs `dnsmasq`, it stops with
  `E_INTERACTIVE_REQUIRED` and prints `brew install dnsmasq`. Pass
  `--install-brew-deps` to let Hack install them with Homebrew.
- Log history (Loki, Alloy and Grafana) is opt-in. Add it any time with
  `hack global up --logging`.

If something looks wrong, run `hack doctor`. Then continue to
[First project](getting-started.md).

## Desktop app

The desktop app is a preview: a window over the `hack` CLI that shows your
projects, services, logs and env. It uses the CLI and `hackd` you installed
above, so install the CLI first.

Download it from the **Assets** of the
[latest release](https://github.com/hack-dance/hack/releases/latest). Replace
`VERSION` with the release's version:

| Platform | Download |
| --- | --- |
| macOS, Apple Silicon | `hack-desktop-VERSION-darwin-arm64.dmg` |
| macOS, Intel | `hack-desktop-VERSION-darwin-x86_64.dmg` |
| Linux x86_64 | `hack-desktop-VERSION-linux-x86_64.deb` or `.tar.gz` |
| Linux arm64 | `hack-desktop-VERSION-linux-arm64.deb` or `.tar.gz` |

- **macOS** (15 or newer): open the disk image and drag **Hack Desktop** to
  **Applications**. The disk image and the app are signed and notarized.
- **Linux** (Wayland or X11, with a Vulkan driver): on Ubuntu, run
  `sudo apt install ./hack-desktop-VERSION-linux-ARCH.deb` in the download
  folder. For the tarball, extract it under your user prefix and start it:

  ```sh
  mkdir -p "$HOME/.local"
  tar -xzf hack-desktop-VERSION-linux-ARCH.tar.gz -C "$HOME/.local"
  "$HOME/.local/bin/hack-desktop"
  ```

To check a download, compare `shasum -a 256 FILE` (macOS) or
`sha256sum FILE` (Linux) with its line in `SHA256SUMS-desktop` from the same
release. See [Desktop app](guides/desktop-app.md) for what the window does.

## Update

Compose is the default backend on every platform. Updates keep your projects,
settings and Docker volumes.

- Homebrew: `brew upgrade hack-dance/tap/hack`
- Release installer: `hack update`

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

## Try the native preview

The native backend runs projects in a Linux VM instead of Docker. It is an
opt-in preview for Apple Silicon macOS only, shipped through a separate
`hack-next` channel. It installs under `~/.hack-next` and leaves your `hack`
install alone. Linux and Intel Macs use Compose.

Download the installer from an exact release and review it before running it:

```sh
curl --fail --location --proto '=https' --proto-redir '=https' --tlsv1.2 \
  https://github.com/hack-dance/hack/releases/download/v5.0.0-next.35/hack-next-install.sh \
  --output hack-next-install.sh
less hack-next-install.sh
sh hack-next-install.sh
"$HOME/.hack-next/bin/hack-next" --version
"$HOME/.hack-next/bin/hack-next" --manager status
```

Newer preview releases are listed on
[GitHub](https://github.com/hack-dance/hack/releases); read a release's notes
before you change the tag. The installer does not edit `PATH`, start a VM, or set
up DNS or certificate trust.

`hack-next` selects native by default on Apple Silicon. To run one command on
Compose through it, set `HACK_RUNTIME_BACKEND=compose`. Native and Compose keep
separate data.

Next: [Try native on Apple Silicon](native/start.md). The
[preview channel guide](../guides/candidate-install.md) covers checksums,
custom roots, upgrades, rollback and removal.
