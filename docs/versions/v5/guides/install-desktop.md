# Install Hack Desktop

Open [Hack releases](https://github.com/hack-dance/hack/releases) and choose
the stable release or the `hack-next` prerelease you want. Expand **Assets**
and look for files starting with `hack-desktop-`. Older releases may only
have CLI downloads. The desktop preview uses a separately installed Hack 5 CLI
and its matching `hackd` to manage projects.

## macOS

On macOS 15 or later, open **About This Mac**. Choose the `darwin-arm64.dmg`
download for an Apple chip or `darwin-x86_64.dmg` for an Intel processor.
Open the disk image, drag **Hack Desktop** to **Applications**, then eject the
image and open the app. The DMG and the app are signed and notarized. The
matching ZIP contains the same stapled app bundle.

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
