# Install

Start here: **1. Install** → [2. First project](getting-started.md).

**Choose the version you want to run.**

- **Stable v4.3.1** uses Docker Compose. Install `hack` below, then follow
  [the v4 guide](/docs/v4). If you already use v4, read
  [Upgrade from v4](upgrade.md) before changing versions.
- **v5.0.0-next.40** is a separate download. Follow
  [Install the prerelease](native/install.md). On Apple Silicon, the launcher
  checks the project before choosing an engine. New eligible projects use
  Hack VMM. Existing Compose data stays on Compose by default. Linux uses
  Compose only. On an Intel Mac, use stable v4.3.1.
- **Standard v5 builds with automatic engine selection** use the rules
  [below](#check-the-selected-engine). These builds are still being qualified.
  Neither download above installs this version.

After installation, check the version for your channel. The candidate installer
leaves `PATH` alone.

```sh
# Stable
hack --version
# Prerelease
"$HOME/.hack-next/bin/hack-next" --version
```

If an older build prints a blank help page, try `NO_COLOR=1 hack --help` or
`NO_COLOR=1 "$HOME/.hack-next/bin/hack-next" --help` for the prerelease.
This skips the external formatter. New builds print help, tables and
diagnostics directly. You do not need Gum. Warnings and errors go to stderr
so that scripts can read results on stdout.

The Rust CLI includes its own help and terminal dashboard. Keep the files
from the installer together. Some commands still use a bundled compatibility
executable. You do not need to install Bun separately. If Hack reports a
missing companion, reinstall the complete bundle for the same channel.

If a candidate install stops before the new version is selected, check
`"$HOME/.hack-next/bin/hack-next" --manager status` and keep both versions.
Follow the [candidate recovery steps](https://github.com/hack-dance/hack/blob/next/docs/guides/candidate-install.md)
for your manager version. Deleting an older version can also remove the
data a newer version uses.

New macOS installs with a v3 receipt tolerate a changed device number after
a restart. If an older manager refuses the root, preserve it and follow
[the macOS recovery steps](https://github.com/hack-dance/hack/blob/next/docs/guides/candidate-install.md#after-a-macos-restart).
Do not edit the receipts.

On Apple Silicon, the .40 manager and bundle choose an engine per
project. They check explicit settings and
existing Compose data first. If only one home registers a name, the command
can use that checkout for a detached start or restart without copying the
registration or automatic start settings. For `up --always` on Compose,
use `--path` if only the other home knows the name. Also use `--path` if
the name identifies different checkouts. These rules do not change how
the .38 bundle launches.

## Before you install

A fresh native-format project on [Hack VMM](#turn-on-the-native-engine-preview)
needs no Docker setup. For Compose, or to check an existing Compose project
before selecting an engine, verify Docker and its Compose plugin.

```sh
docker info
docker compose version
```

For a Compose file, the Rust CLI may check the host Docker daemon for
existing data even if the guest runs without Docker. See [Direct VM projects](native/start.md#direct-vm-projects-in-the-rust-cli)
for the startup and data ownership rules.

Choose the download for your system.

| Release | macOS | Linux |
| --- | --- | --- |
| Stable v4.3.1 | Apple Silicon or Intel | x86_64 |
| v5.0.0-next.40 | Apple Silicon only | glibc x86_64 or arm64, Compose only |

See [Linux host setup](../guides/linux-setup.md) and
[certificate trust](../guides/linux-certificate-trust.md).

## Install the CLI

These commands install **stable**. For Homebrew, run

```sh
brew install hack-dance/tap/hack
hack --version
```

For the standalone install, download and read the script first.

```sh
curl -fsSL https://github.com/hack-dance/hack/releases/download/v4.3.1/hack-install.sh \
  --output hack-install.sh
less hack-install.sh
```

The [v4.3.1 installer](https://github.com/hack-dance/hack/releases/tag/v4.3.1)
downloads the archive and unpacks it **without checking its SHA-256**.
It uses `HACK_INSTALL_TAG`, then `HACK_INSTALL_VERSION`, then the latest stable
release. A version passed as an argument and `HACK_INSTALL_SHA256` have no
effect in this script. Downloading the script from a tagged release alone
does not pin the archive. If you need archive verification, use Homebrew or
verify the archive against the release digest yourself before unpacking it.

To install that version with the reviewed v4 script, run

```sh
HACK_INSTALL_TAG=v4.3.1 bash hack-install.sh
"$HOME/.hack/bin/hack" --version
```

On a Mac, the installer may ask to install Homebrew dependencies. It can
also offer to edit your shell profile for `PATH` and `HACK_ASSETS_DIR`
and run `hack global install`. Review each prompt before accepting.

### Archive verification in the v5 stable installer

These instructions apply only to an installer distributed with a stable v5
release. The separate `hack-next` bootstrap verifies its own pinned manager.

The v5 installer checks the archive before unpacking it. It uses
`HACK_INSTALL_SHA256` if set, then the embedded digest for its own release,
then the requested release's `hack-<version>-SHA256SUMS` file from GitHub.
The first version argument takes precedence over `HACK_INSTALL_TAG` and
`HACK_INSTALL_VERSION`. If you omit all three, it uses the release that
supplied the installer. The same rules apply to `hack-codex-install.sh`.

When a Mac release includes the native runtime, both installers and the v5
`hack update` command set the guest agent to mode `0755` inside the private
`0700` native directory. This lets Hack verify the agent at startup even if
you unpacked the archive with `umask 077`.

`HACK_RELEASE_BASE_URL` changes the archive URL only. For an offline mirror,
set it along with `HACK_INSTALL_VERSION` and `HACK_INSTALL_SHA256`. Use the
lowercase hex digest from a trusted source. Older releases may have no
checksum file. The v5 installer removes its temporary download on exit.

## Check the selected engine

These rules apply to standard v5 builds with automatic selection. On Apple
Silicon, Hack checks for the matching native bundle and asks macOS whether
it supports virtualization. With both checks satisfied, a new native-format
project defaults to native without querying Docker. Intel Macs and Linux
keep Compose. The standard CLI reads your regular Hack registry for both
engines. A separate native runtime home does not change that registry.

Run `hack config get runtime.engine --json` in the checkout. Add `--global`
to inspect the machine choice. `HACK_RUNTIME_BACKEND` overrides the project’s
`runtime.engine`, which overrides the global setting. `engine_source` tells
you which choice won. For an automatic Apple Silicon choice, `engine_reason`
explains why. `native_available` describes the installed files. It cannot
tell you whether setup is complete or a VM can start.

For an unpinned project, a saved Compose launch, a matching running or stopped
container, or a labelled volume left after `down` keeps the instance on
Compose. For a legacy checkout Hack may need to inspect the selected Docker
daemon. If that read fails or ownership is unclear, restore access and check
the checkout, branch and Docker context. Hack stops before starting services
when it cannot tell which store to use.

If the bundle or virtualization check fails, Hack checks Docker and Compose
v2 before choosing Compose. Existing native data can prevent that fallback.
Hack respects an explicit choice and never retries a failed start on another
engine. Stop services before you change engines. Images and volumes stay
with the engine that created them.

## Set up the machine

For a standard v5 build that selects native, run `hack native setup` and
review the download prompt. When the machine selects native, the standard
installer skips the Compose proxy and the Homebrew prompts for `dnsmasq`
and `mkcert`. See [Prepare the native runtime](native/setup.md) for sharing
and HTTPS.

For Compose, use the CLI that will run your projects. Start Docker first.
Setting up the shared proxy, DNS and
certificate trust can require your administrator password.

**Stable v4.3.1** uses `.hack` and `.hack.gy`. If the installer skipped
setup, run this command once with stable Hack.

```sh
hack global install
```

Continue with [the v4 guide](/docs/v4). This version does not set up
`.hack.local` for new v5 projects.

**v5.0.0-next.40** uses `.hack.local` for new projects. You can start with
the prerelease alone, including on Linux arm64. On a machine with v4,
[stop the stable daemon](native/install.md#stop-stable-hackd-before-a-compose-run)
before using the candidate on Compose. Both use the same Hack home by
default. Do not run them against it at the same time.

Preview the v5 changes first. Run the last command only after reviewing
the plan and the changes to your shared setup.

```sh
HACK_RUNTIME_BACKEND=compose "$HOME/.hack-next/bin/hack-next" global install --plan --json
HACK_RUNTIME_BACKEND=compose "$HOME/.hack-next/bin/hack-next" global trust --plan --json
HACK_RUNTIME_BACKEND=compose "$HOME/.hack-next/bin/hack-next" global install
```

For a standard v5 build on Compose, use `hack` in place of the candidate
launcher. In both cases, keep the Compose selection for every command.
If setup reports a problem, run `doctor` with that same CLI.

On macOS, a noninteractive v5 install skips optional `chafa` and `mkcert`.
If setup reports `E_INTERACTIVE_REQUIRED` for DNS, run `brew install dnsmasq`
and retry, or use `global install --install-brew-deps` to allow Homebrew
installation. For optional log history use `global up --logging`.

Continue to [First project](getting-started.md) for v5.

## Desktop app

Hack Desktop is a preview app for macOS and Linux. It uses the local CLI
and daemon. Check the supported version and install the matching CLI first.
[Install Hack Desktop](guides/install-desktop.md) shows which download to pick,
how to install it and how to check it.

## Refresh shared Compose files after an upgrade

Use the same Compose CLI as in [Set up the machine](#set-up-the-machine)
and review `global install --plan --json` first. The following changes
apply to .40. They are absent from v4.3.1 and `5.0.0-next.38`.

Hack regenerates the proxy Compose file from your settings. It backs up
a hand-edited copy first. For other files, Hack asks once about older
generated files and separately about each file you edited. It saves a
`.bak-<UTC>` copy before each replacement. Noninteractive runs keep files
that would require confirmation.

Hack checks proxy DNS and HTTPS after the host DNS step. If host DNS is
not configured, Hack checks CoreDNS and loopback HTTPS directly. This
includes Linux setups with a dynamic IP or manual DNS.

On macOS, Homebrew can fail to upgrade `dnsmasq` if the service ran as
root. Use the same CLI to run `doctor` before upgrading. If you see
a warning about root-owned files, review the listed files and the suggested
repair. Hack leaves the decision to you.

## Update

Follow the channel you installed.

- Homebrew uses `brew upgrade hack-dance/tap/hack`.
- The standalone stable install uses `hack update`. On v4.3.1,
  `hack update --check --json` checks for updates. A stable update does not
  select a prerelease. Read [Upgrade from v4](upgrade.md) before upgrading
  across major versions.
- For a prerelease, [use the candidate manager](native/install.md#upgrade-roll-back-and-return-to-stable).
  If an older Mac channel fails its receipt check after a restart, keep the
  existing directory and [use a fresh channel root](native/install.md#after-a-macos-restart).
  Replacing the manager preserves the device number in the old receipt.
  If your .38 channel still works, let candidate commands finish and stop affected
  native projects and their runtime. [Verify and replace the manager](native/install.md#rollback-recovery-and-replacing-the-manager)
  with the one from .40, then retry the upgrade. The .38 manager cannot install
  the new `hack-cli-compat` file.
  Check `hack-next --manager status` before rollback. Let candidate commands exit
  and stop affected native runtimes first. Keep the version directory that owns
  the shared homes. Rolling back the executable cannot undo data changes.

After rollback, .38 can report “Native Compose state is unsafe or changed”
for a native-format project that a newer CLI ran on Compose. Keep the saved
state and the original Docker settings. Once the channel is idle, use
`"$HOME/.hack-next/bin/hack-next" --manager select --version 5.0.0-next.NEWER`.
Replace `NEWER` with the installed version number that last ran the project.
In the same checkout and branch, confirm Compose with
`"$HOME/.hack-next/bin/hack-next" config get runtime.engine --json`
before trying `"$HOME/.hack-next/bin/hack-next" ps --json` again.

The v5 CLI adds `hack update --check --json --observe` to show the upgrade
command for your installation. Its stable updater checks GitHub's SHA-256
digest and refuses an archive without one. A CLI update can leave the old
daemon running. On v4.3.1, restart it with `hack daemon stop` followed by
`hack daemon start`. For a standard v5 installation run `hack daemon start --json`
to start the current version.

## Remove Hack

For a standard installation, stop your projects with `hack down` first. If you installed the login daemon,
run `hack daemon stop` and `hack daemon uninstall`.

- Homebrew: `brew uninstall hack-dance/tap/hack`
- Release installer: remove `~/.hack/bin/hack`. Keep the rest of `~/.hack` if
  you want its configuration and keys.

Removing the CLI leaves host DNS, certificate trust, project files and Docker
volumes in place. For the separate prerelease installation, follow
[Return to stable](native/install.md#upgrade-roll-back-and-return-to-stable).

## Turn on the native engine (preview)

Use the [v5 candidate](native/install.md) on an Apple Silicon Mac. Stop the
project on its current engine first. Native and Compose use separate volumes
and images. Switching engines does not copy data.

```sh
"$HOME/.hack-next/bin/hack-next" native setup
```

Review the download prompt. From a project with a native-format
`.hack/hack.config.json`, run `"$HOME/.hack-next/bin/hack-next" config validate`.
For a project with a Compose file, run
`"$HOME/.hack-next/bin/hack-next" doctor --native-preflight --path /absolute/project`.
[Try native](native/start.md) explains how to read that preflight report.
From the checkout, run `"$HOME/.hack-next/bin/hack-next" config get runtime.engine --json`
before starting. If Hack cannot verify which engine owns the project, check
the checkout, branch and Docker context first. A forced selection does not
move your data. Stable v4.3.1 has no Hack VMM and cannot run
`hack config set runtime.engine native`.

### What the native engine needs

On Apple Silicon, .40 checks eligible new native projects for
[Direct VM support](native/limits.md#direct-vm-projects) before starting
the shared pool. A Direct VM runs one project without a Docker daemon in
the guest. Existing pool projects stay in the pool. The table below applies
only to the pool. A Direct VM uses two virtual CPUs and 2 GiB of guest
memory. It needs space for images and project data, but skips the pool's
42 GiB disks and 58 GiB first-start check.

For a supported [local Dockerfile](native/existing-compose-project.md#direct-vm-builds),
Hack runs BuildKit in a separate temporary VM with two virtual CPUs and
2 GiB of memory. It exits before the project VM starts. Allow space for the
build context, base images, exported archive and cached service images.
Prebuilt images skip this step.

Before starting the shared pool, Hack checks the Mac for available capacity.

| What | Needs | Why |
| --- | --- | --- |
| Free disk, first start or full disk check | 58 GiB | 42 GiB for the VM's disks (32 GiB storage and 10 GiB overlay), plus a 16 GiB reserve for macOS. |
| Free disk, verified VM | 16 GiB | Hack verified a running VM or a clean stop, its owner and its disks. |
| Available memory | 10 GiB | Free memory plus file cache: 6 GiB for the VM, 2 GiB for the process that runs it and 2 GiB left for macOS. |
| Machine state | settled | Critical or unreadable memory pressure, a thermal or performance warning, or swapping while the start is checked refuses it. |

Another pool project normally joins the running VM.

After an upgrade, rollback or interrupted stop, Hack may be unable to
verify a clean stop with the current runtime. It then asks for the full
58 GiB even if both disks exist. The words “first pool start” describe
the space check. Hack can still reuse the existing disks once the check
passes. Free the space in the message and keep the VM files and receipts
in place.

A refused start says which number fell short, and starts nothing:

```text
Native start refused (admission_rejected): the native VM was not started. Free disk is 55.7 GiB. The first pool start needs 58 GiB free (42 GiB for the VM's disks plus a 16 GiB reserve), and later starts with the VM in place need 16 GiB. Free disk space, then run the command again.
```

Before starting the pool, run `"$HOME/.hack-next/bin/hack-next" doctor` and
look for `native start capacity`. Doctor estimates the space needed from the
recorded pool state. The .38 preview calls this the “first native start”.
The launcher checks again before starting the pool. This machine check
does not assess individual Direct VMs.

[Check the selected engine](#check-the-selected-engine) covers standard
v5 builds only. For the [.40 manager and bundle](native/install.md#project-selection-in-newer-builds),
check the engine in the checkout with
`"$HOME/.hack-next/bin/hack-next" config get runtime.engine --json`.
