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

The installer checks the downloaded archive against a SHA-256 before it unpacks
or runs anything, and stops on a mismatch. The digest never comes from inside
the archive. It is, in order:

1. `HACK_INSTALL_SHA256`, if you set it;
2. the digest written into the installer for the release it was published with;
3. the `hack-<version>-SHA256SUMS` file of that release, fetched from GitHub.

Which release it installs: a version you pass as its argument
(`bash hack-install.sh 5.0.0`, or `curl ... | bash -s -- 5.0.0`), else
`HACK_INSTALL_TAG` or `HACK_INSTALL_VERSION`, else the release the installer
was downloaded from. So an installer fetched from one release's download URL
installs that release; only the `releases/latest` copy follows the latest
release. The same holds for `hack-codex-install.sh`.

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

The installer keeps its download in a temporary folder under `TMPDIR` (`/tmp` when
unset), on Linux and macOS, and removes it when it exits.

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

## Turn on the native engine (preview)

The standard Apple Silicon macOS install includes the native engine. Hack uses
Compose by default. Stop a running project on its current engine before changing
the setting. Native and Compose keep separate volumes and images.

```sh
hack config set runtime.engine native          # current project
hack native setup                             # prepare the VM runtime once
hack status
```

Native projects do not need Docker. Without a `docker` executable on the current `PATH`,
`hack global install` skips its Docker steps (networks, proxy, DNS and logging
containers) in one line and still succeeds. Until `hack native setup` has run,
`hack status` and `hack doctor` say the native runtime is not set up yet.

### What the native engine needs

Native runs every native project in one Linux VM. Before it starts that VM, Hack
checks the Mac and refuses the start if there is not enough room:

| What | Needs | Why |
| --- | --- | --- |
| Free disk, first start | 58 GiB | 42 GiB reserved for the VM's two disks (32 GiB storage and 10 GiB overlay), plus a 16 GiB reserve for macOS. |
| Free disk, later starts | 16 GiB | The VM's disks are already in place, so only the reserve is needed. |
| Available memory | 10 GiB | Free memory plus file cache: 6 GiB for the VM, 2 GiB for the process that runs it and 2 GiB left for macOS. |
| Machine state | settled | Critical or unreadable memory pressure, a thermal or performance warning, or swapping while the start is checked refuses it. |

A VM that is already running is not checked again: a start joins it and needs
no new disk or memory.

A refused start says which number fell short, and starts nothing:

```text
Native start refused (admission_rejected): the native VM was not started. Free disk is 55.7 GiB; the first native start needs 58 GiB free (42 GiB for the VM's disks plus a 16 GiB reserve), and later starts with the VM in place need 16 GiB. Free disk space, then run the command again.
```

`hack doctor` reports the same check, with the same numbers, as
`native start capacity`, so you can see it before you try a start. The numbers
are fixed in this release; there is no setting or flag that skips the check.

Use `hack config set --global runtime.engine native` to set the machine default.
A project setting overrides the machine default. Set
`HACK_RUNTIME_BACKEND=compose` or `HACK_RUNTIME_BACKEND=native` to override both
settings for one command. See [native setup and first start](native/start.md).
