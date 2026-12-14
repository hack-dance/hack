# Install Hack Desktop

## From the CLI

Run `hack desktop` to open Hack Desktop if it is already installed. When the
app is missing, `hack desktop` prints the release link and—in an interactive
terminal—offers to download and install the desktop release matching your CLI
version after you confirm. It downloads `SHA256SUMS-desktop` first, verifies
the archive's SHA-256 digest before extracting, and never installs silently.

```sh
hack desktop            # open Hack Desktop (or offer a verified install)
hack desktop --menubar  # start the macOS menu bar helper
hack desktop --json     # print installed state, version, and path
```

## Manual download

Open [Hack releases](https://github.com/hack-dance/hack/releases) and choose
the stable release or the `hack-next` prerelease you want. Expand **Assets**
and look for files starting with `hack-desktop-`. Older releases may only
have CLI downloads. The desktop preview uses a separately installed Hack 5 CLI
and its matching `hackd` to manage projects.

## macOS

On macOS 15 or later, open **About This Mac**. Choose the `darwin-arm64.dmg`
download for an Apple chip or `darwin-x86_64.dmg` for an Intel processor.
Open the disk image, drag **Hack Desktop** to **Applications**, then eject the
image and open the app. The DMG, **Hack Desktop**, and the embedded menu bar
helper (`Contents/Library/LoginItems/HackMenuBar.app`) are signed and
notarized together. The matching ZIP contains the same stapled app bundle.

## Linux

Use `uname -m` to choose the download. Pick `linux-x86_64` for `x86_64`
and `linux-arm64` for `aarch64`. The packages are built on Ubuntu 24.04.
The app needs a graphical session (Wayland or X11) and a Vulkan driver.

On Ubuntu, open a terminal in the download directory. Replace `VERSION` and
`ARCH` with the version and architecture in the filename, then run:

```sh
sudo apt install ./hack-desktop-VERSION-linux-ARCH.deb
```

Open **Hack Desktop** from your application menu. For the tarball, extract
the binary and desktop files under your user prefix:

```sh
mkdir -p "$HOME/.local"
tar -xzf hack-desktop-VERSION-linux-ARCH.tar.gz -C "$HOME/.local"
"$HOME/.local/bin/hack-desktop"
```

## Verify a download

Download `SHA256SUMS-desktop` from the same release. On macOS, run
`shasum -a 256 FILENAME`. On Linux, run `sha256sum FILENAME`. Compare the
digest with the line for that exact filename.

When you open the app, **Setup** shows which CLI and daemon it found. See
[Desktop app](./desktop-app.md) for CLI selection and project controls.
