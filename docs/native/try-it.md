# Try the native backend (beta)

This page takes one project to the native backend (Hack VMM on Apple Silicon
macOS) and back. You need an Apple Silicon Mac. Read
[what works and known limits](limits.md) first, and use a project you can afford
to break.

Linux developers can separately exercise the owned v5.1 KVM runtime using the
[Linux development runbook](linux-kvm.md). That component path is not yet the
installed native CLI workflow described here.

Published stable Hack (`v4.3.1`, installed as `hack`) runs Docker Compose only.
The candidate installer leaves stable `hack` in place. Before running the
candidate on Compose, stop stable `hackd`. The native preview uses the
opt-in `hack-next` v5 candidate channel (`v5.0.0-next.40`).

## 1. Install the candidate

The native preview ships through the separate `hack-next` channel. Each
`hack-next` release has a fixed tag, `v5.0.0-next.N`. Download the installer, read
it, then run it:

```sh
curl --fail --location --proto '=https' --proto-redir '=https' --tlsv1.2 \
  https://github.com/hack-dance/hack/releases/download/v5.0.0-next.40/hack-next-install.sh \
  --output hack-next-install.sh
less hack-next-install.sh
sh hack-next-install.sh
"$HOME/.hack-next/bin/hack-next" --version
```

Everything goes into `~/.hack-next`. The installer does not edit your PATH, start a
virtual machine, or change DNS or certificate trust. For details, see
[Install the native preview](../guides/candidate-install.md).

## 2. Prepare the runtime

The shared pool and local image builds need setup. An eligible Direct VM
project with prebuilt images can skip pool setup. Review source access and
HTTPS routing before you start. For setup, use the same launcher as the project.

```sh
"$HOME/.hack-next/bin/hack-next" native setup
```

When setup is required, noninteractive `up` refuses until you complete it.
Interactive `up` can ask for download consent and continue after setup. See the
[first-use guide](../versions/v5/native/setup.md) for default homes and scripts.

A `hack-next` install keeps each version in its own folder. The paths below
support the manual alternatives. Set `V` to your installed version:

```sh
V=5.0.0-next.40   # the version you installed; `hack-next --manager status` shows it
NATIVE="$HOME/.hack-next/versions/$V/bundle/hack-native"
NATIVE_HOME=$("$HOME/.hack-next/bin/hack-next" --manager status | jq -r '.native_home // empty')
# Older managers keep private homes per version.
NATIVE_HOME=${NATIVE_HOME:-"$HOME/.hack-next/versions/$V/native-home"}
```

```sh
"$NATIVE" --candidate-root "$NATIVE_HOME" runtime setup
```

Setup lists each file, its exact compressed byte length, source host, pinned SHA-256 and
destination, then asks once. It verifies the bundled Hack VMM (`hack-vmm`, `libkrun`,
`libkrunfw.5.dylib`, guest rootfs, and disk templates) and downloads the engine, guest
packages and image builder, verifies every hash before preparation, and ends with the development
profile probe. It needs no administrator password or keychain access. Rerun after
an interrupted download to resume or restart safely. A complete matching install
is verified before consent and reused without prompting, downloading or preparing again.

For scripts, use `hack-next native setup --accept-downloads`; with the
executor directly, use `runtime setup --no-interactive --accept-downloads`. Without
`--accept-downloads`, a noninteractive run needing preparation fails with
`E_INTERACTIVE_REQUIRED`. Complete matching installs need no flag.
Add `--json` for per-file `downloaded`, `resumed`, `reused` or `offline` outcomes and exact
`size_bytes`, `downloaded_bytes` and `reused_bytes` counts, alongside `status`,
`builder` and `probe`. Offline inputs report zero downloaded bytes. A verified complete
installation reports `status: "reused"` and an empty `files` list: no archive was read.
`builder` is `not_prepared` for a home that an earlier build set up without the
image builder; rerun setup with `--accept-downloads` to add it, which downloads
that one file ([the image builder](../versions/v5/native/setup.md#the-image-builder)).
`builder` is `changed`, still with exit 0, when the builder in the home does not
match the pinned release; setup leaves it alone and says what to remove.
Connections time out after 15 seconds, each read after 60 seconds, and each file
has a 30-minute overall deadline including redirects. A `setup_pin_unavailable`
error means upstream returned 404 or 410; update Hack or use offline archives.
Setup ignores proxy settings; networks requiring a proxy need the offline form.

### Offline setup

Download the exact archives named in `provider-pins.json`, which sits beside
`hack-native` in the bundle. Then download four packages from the Alpine **v3.24** `main`
repository for `aarch64`, with exactly these names: `iptables-1.8.13-r0.apk`,
`libmnl-1.0.5-r2.apk`, `libnftnl-1.3.1-r0.apk` and `libxtables-1.8.13-r0.apk`.

The same file name in another Alpine release has different bytes and is refused. The
current hashes are in `provider-pins.json` and the table under
[network tool packages](../guides/native-candidate.md#network-tool-packages).

Put them in a folder under your home folder, not under `/tmp`: Hack refuses a path
that passes through a symbolic link, and `/tmp` is one on macOS. Hack also refuses
the packages unless the folder and files are private to you, which is not how a
download leaves them:

```sh
chmod 700 /absolute/private/pinned-apks
chmod 600 /absolute/private/pinned-apks/*.apk
```

With all inputs already on disk, setup can run without any network access:

```sh
"$NATIVE" --candidate-root "$NATIVE_HOME" runtime setup \
  --engine-archive /absolute/docker-archive.tgz \
  --network-tools-directory /absolute/private/pinned-apks
```

The individual manual commands also keep working:

```sh
"$NATIVE" --candidate-root "$NATIVE_HOME" runtime prepare-engine --archive /absolute/docker-archive.tgz
"$NATIVE" --candidate-root "$NATIVE_HOME" runtime prepare-network-tools --directory /absolute/private/pinned-apks
"$NATIVE" --candidate-root "$NATIVE_HOME" runtime probe --profile development --json
```

Pass `--profile development` to `runtime probe`. Without it the probe checks a
stricter research profile and can report "not admitted" on a Mac that runs projects
fine. The [native reference](../guides/native-candidate.md#manual-candidate-upgrade-and-rollback) explains
each command.

## 3. Check the project

For a project with a native-format `.hack/hack.config.json`, run
`"$HOME/.hack-next/bin/hack-next" config validate` in the project directory.
On Apple Silicon, check a Compose project against the Native runtime with
this read-only command. The override applies only to this check. It lets you
inspect compatibility even when automatic selection cannot establish who
owns existing resources. It leaves the project's engine and data unchanged.

```sh
HACK_RUNTIME_BACKEND=native "$HOME/.hack-next/bin/hack-next" doctor --native-preflight --path /absolute/project --json
```

Stable Hack (`v4.3.1`) uses Docker Compose. With the .40 manager and
bundle, run `"$HOME/.hack-next/bin/hack-next" config get runtime.engine --json`
in the checkout. On Apple Silicon, eligible new projects use native by
default. Existing Compose data keeps the project on Compose. Stop stable
`hackd` before using the candidate on Compose because they share `~/.hack`.
Linux candidates use Compose only. Project file format (native-format
`.hack/hack.config.json` with `schema_version` vs Compose
`.hack/docker-compose.yml`) and `runtime.engine` (`compose` vs `native`) are
separate choices; do not run `hack config set runtime.engine native` with
stable `v4.3.1`. If a Compose project uses a Compose
feature that native does not support, `doctor` names it. Starting the project would
refuse with `E_NATIVE_PROJECT_UNSUPPORTED` and change nothing. Both print the
command that runs it on Compose instead, with the full `hack-next` path. See
[Compose features that stay on Compose](limits.md#compose-features-that-stay-on-compose).

## 4. Run it

```sh
"$HOME/.hack-next/bin/hack-next" up --path /absolute/project
```

Native `up` runs in the foreground and holds the project until you stop it. Add
`-d` (`--detach`) to return once every container has started while health checks and
routes finish warming; add `--wait` (`hack-next up --wait --path /absolute/project`)
when a script or hook must wait until every service is ready and every route answers.
From a second terminal, or after `up -d`:

```sh
"$HOME/.hack-next/bin/hack-next" ps --path /absolute/project
"$HOME/.hack-next/bin/hack-next" logs api --no-follow --path /absolute/project
"$HOME/.hack-next/bin/hack-next" down --path /absolute/project
```

Use the same launcher to stop the project from another terminal. A second
Ctrl-C during foreground `up` requests a forced stop. If cleanup is uncertain,
repeat the `down` command above. Add `--recover` only if Hack says the owner is
gone. Keep the receipts and follow the recovery instructions.

Then check the application itself: sign in, load a page that reads data, restart,
and confirm the data is still there. A green status alone does not prove the
application works.

## 5. Switch back to Compose

You have two ways back.

**Use stable Hack.** If the project already runs on v4.3.1 with a Compose
file, run `hack up` with that CLI. A native-format project created by v5
needs a v5 CLI on either engine.

**Run `hack-next` on Compose.** This shares your regular Hack home by default.
[Stop stable hackd first](../guides/candidate-install.md#stop-stable-hackd-before-a-compose-run).
Do not run stable `hack` and `hack-next` against the same home at once.
Keep the same override for all candidate commands, including `down`.

```sh
HACK_RUNTIME_BACKEND=compose "$HOME/.hack-next/bin/hack-next" up --path /absolute/project
```

Data does not move between backends. A database you filled on native is not in your
Compose volumes, and the other way round.

## Remove it

Stable Hack never depended on the candidate. To upgrade, roll back or stop using
`hack-next`, see
[Upgrade, roll back and return to stable](../guides/candidate-install.md#upgrade-roll-back-and-return-to-stable).
