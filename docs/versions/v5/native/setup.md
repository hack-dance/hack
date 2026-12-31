# Prepare the native runtime

The native backend is an Apple Silicon preview using bundled **Hack VMM**
(`hack-vmm`). Published stable (`v4.3.1`) uses Docker Compose. The .41 candidate
(`"$HOME/.hack-next/bin/hack-next"`) checks the project on Apple Silicon.
Existing Compose data keeps that project on Compose by default. You can
select Compose explicitly with `HACK_RUNTIME_BACKEND=compose`. Stop stable
`hackd` first if the two versions share `~/.hack`. Linux uses
Compose only. A standard v5 build with
[automatic selection](../install.md#check-the-selected-engine) can choose
native for a new project on an eligible Mac. Run `hack native setup` with that
same build to prepare its own runtime. A managed candidate uses a different
home. Existing Compose data stays with Compose.

Native setup and real-VM acceptance remain **under verification**:
setup success does not prove that a VM or your application works. Use a
disposable project and synthetic data. Read [the limits](limits.md) first.

```sh
"$HOME/.hack-next/bin/hack-next" native setup
# Noninteractive runs require explicit download consent:
"$HOME/.hack-next/bin/hack-next" native setup --accept-downloads --json
```

Use the same launcher for setup and project commands. The examples below
use `hack native setup` as shorthand for the v5 command above. In a shell,
set `CANDIDATE="$HOME/.hack-next/bin/hack-next"` for examples that use
`"$CANDIDATE"`. The [stable v4 installation](../install.md) runs Compose.

Apple Silicon release and candidate builds automatically assemble and verify the
standalone `hack-vmm` provider archive (`scripts/prepare-vmm-provider-archive.ts`),
building `libkrun.dylib` from the immutable pinned `libkrun` commit and committed
vsock drain patch in `packages/runtime-core/provider-patches/hack-vmm.json`
(`--package libkrun --features blk --features net`) and combining it with the
freshly built `hack-vm-agent` plus the SHA-256-pinned `libkrunfw.5.dylib`
(ABI 5; retained as a pinned binary until a reproducible `libkrunfw` source
pipeline exists) and pinned guest inputs (`agent-rootfs/`,
`storage-template.ext4.zst`, `overlay-template.ext4.zst`). The build then
stages `libkrun.dylib`, `libkrunfw.5.dylib`, `storage-template.ext4.zst`,
`overlay-template.ext4.zst`, and `agent-rootfs.tar.gz` as flat regular files
beside `hack-vmm` (`assets/native/` in stable bundles and the top-level bundle
directory in `hack-next` prereleases). Release workflows sign and notarize the
`libkrun`/`libkrunfw` dylibs alongside `hack-vmm` and `hack-image-store`;
`hack native setup` and `hack native up` unpack `agent-rootfs.tar.gz` atomically
into `.hack-local/providers/hack-vmm/agent-rootfs`. Local builds can still
override the staged archive explicitly with `HACK_VMM_PROVIDER_ARCHIVE` and
`HACK_VMM_PROVIDER_SHA256`, pass a local git mirror via
`HACK_VMM_LIBKRUN_REPOSITORY`, or pass a pre-verified local base archive via
`HACK_VMM_PROVIDER_SOURCE_ARCHIVE`.

Setup lists the pinned files, exact compressed sizes, source hosts, hashes and
destinations before asking once for consent. It verifies the bundled VM provider and downloads and verifies the engine,
guest network tools, [image builder](#the-image-builder) and Caddy.
It prepares the first three in staging and publishes them together, then adds
the image builder and Caddy, and ends with the development-profile probe.
For the shared pool, noninteractive `up` refuses until setup is complete.
Interactive `up` can offer the same consent and continue after success.
In preview .41, [Direct VM projects](limits.md#direct-vm-projects) can skip
pool preparation. They still need source access and the configured HTTPS
frontend for routes. If a native-format project is already running in a
Direct VM, `hack up -d` and `hack up --json` can verify it without
downloading the pool. This check cannot start a stopped project or repair
an incomplete installation.
Setup needs no administrator password or keychain access and ignores proxy
settings; use the offline form below on networks that require a proxy.

For scripts, run `hack native setup --accept-downloads --json`; JSON
never prompts and passes the setup result through unchanged. A noninteractive run
needing preparation refuses with `E_INTERACTIVE_REQUIRED` without that consent.
A complete matching installation is verified and reused without prompting or
downloading. An incomplete, changed or differently pinned provider directory is
preserved and refused; do not delete its state to force setup to proceed.

After verified provider setup, Hack removes its two recorded provider downloads.
It keeps the archives needed for repair, caller-supplied offline inputs, and
older downloads whose ownership it cannot prove.

Interrupted downloads can be resumed or restarted by rerunning setup. A
`setup_pin_unavailable` refusal means a pinned URL returned 404 or 410; use the
exact offline inputs or a reviewed newer release. Setup does not upgrade a
home's provider pin in place.

## HTTPS routes and source sharing

Online setup with download consent installs Caddy for Apple Silicon alongside
the provider. Setup verifies the release archive and the extracted executable.
Native Compose-file projects use it on port 18443 unless their machine settings
or environment select a different HTTPS frontend. Offline setup keeps its
existing input set. Run `native setup --accept-downloads` to add Caddy later.

For a [Direct VM project](limits.md#direct-vm-projects), Hack verifies HTTPS
routes against the Direct VM hostname authority. The shared pool can stay
stopped. A repeated `hack up` (including `hack up -d`) or `hack restart`
uses the project's existing HTTPS lease. Hack checks the port and owner
before sending the request and probes each route over TLS before reporting
readiness. Run `hack down` before adding the first route or changing
the port or Caddy settings. A detached start checks for new routes on
active services even if the running VM has no HTTPS listener.
If a probe fails after a restart, check `hack ps` and `hack logs` before
retrying. The services may already have restarted.

Run setup from a project in a terminal to grant its directory to the VM.
Setup asks separately before creating the first machine settings file. A source
share includes ignored files. In .41, setup offers this only to a project with a
Compose file.

After .41, the first `hack up` in a terminal asks the same question for a
Compose or native-format project that can use a Direct VM. It asks before it
starts anything, and the default answer is no. A yes saves the grant for this
checkout. With `--json`, with `--no-interactive` or without a terminal, `up`
never asks and prints how to grant access. It also never asks when
`HACK_NATIVE_SHARED_SOURCE` is set or the project already has machine settings.

To run several granted checkouts together in the shared pool, prepare their folders before the next
boot. Once the first project has created the development pool, run ordinary
`down` in each running project to keep its data. Then, for each additional root:

```sh
"$CANDIDATE" native prepare-share --path "$PROJECT_B"
"$CANDIDATE" native prepare-share --path "$PROJECT_C"
```

The first missing folder stops the pool if it is running and idle. Subsequent
folders are added while it is stopped. Preparing a folder starts no services or
hooks. A folder already in the share set can be prepared again while its peers
are running. Start the prepared projects in any order with `up -d`; they can
use the same boot. Adding an unprepared folder while a peer runs still requires
a stop. If the two projects need more bridge sockets than the
pool has free, stop a project using those sockets with `down`. Stopping a
project releases its slots. It cannot increase the total number of sockets the
pool was created with. A project that exceeds that total needs fewer routes or
published ports, or a fresh native home with its own volumes.

## The image builder

### Direct VM builds

On a release with the isolated builder, `native setup --accept-downloads`
can fetch the pinned Linux arm64 BuildKit archive, Caddy and missing
Buildx. This applies even if the home is already ready. A provider upgrade
also lists the provider archive. To reuse a ready installation without
adding tools, omit `--accept-downloads`. Starting a project never downloads
the builder. The host can still fetch base images under the image policy.

For a manually installed bundle, first prepare the home using the
[offline inputs](#offline-inputs). Then use the matching runtime to verify
and stage the exact BuildKit archive named in its `provider-pins.json`.
Set `NATIVE_ASSETS` to the bundle's `assets/native` directory, `NATIVE_HOME`
to this same private home and `ARCHIVE` to the absolute archive path.

```sh
"$NATIVE_ASSETS/hack-native" --candidate-root "$NATIVE_HOME" \
  runtime prepare-oci-builder --archive "$ARCHIVE" --json
```

The setup flag `--builder` and the JSON field `builder` refer only to
Buildx. See [Direct VM build limits](limits.md#local-dockerfile-builds)
for the supported Dockerfile inputs.

### Shared pool builds

In the shared pool, native `up` builds a Compose `build:` service with a pinned build client, the
image builder. Setup installs it with the rest of the runtime. It is in the list
you consent to, and the JSON result reports it in `builder`: `installed`,
`reused`, `not_prepared` or `changed`.

A home that an earlier build set up is complete without the image builder, so
setup leaves it as it is. Plain `native setup` still succeeds there, downloads
nothing and prints one line saying that the image builder is not installed. To
add it, give the download consent:

```sh
"$HOME/.hack-next/bin/hack-next" native setup --accept-downloads
```

On a matching home this adds missing tools and leaves the provider,
engine and network tools in place. For offline Buildx setup, use
`--builder` as shown below.

Until Buildx is installed, a shared pool project that builds an image
is refused with "the image builder is not installed
in this native home" and the command above. `hack doctor` on the native backend
reports the same thing first, as a `native image builder` warning, for a project
with a `build:` service, unless `HACK_NATIVE_BUILDS=0` turns native builds off.
Doctor only reports it: `doctor --fix` downloads nothing.

If the image builder in a home no longer matches the pinned release, setup still
succeeds and reports `builder: "changed"`. It prints one warning and leaves the
builder exactly as it is, with or without `--accept-downloads` or `--builder`:
setup never deletes or overwrites it. Image builds are refused until you replace
it. The warning names the two paths to remove, relative to the native home (the
builder's directory `.hack-local/providers/buildx-<version>-darwin-arm64` and its
record `.hack-local/providers/buildx.json`). Remove them, then run
`native setup --accept-downloads`.

## Offline inputs

Supply both inputs from the matching pinned release (`hack-vmm`, `libkrun`, `libkrunfw.5.dylib`, and its guest rootfs and disk templates ship directly inside both `hack-next` prerelease bundles and stable native bundles):

```sh
"$HOME/.hack-next/bin/hack-next" native setup \
  --engine-archive /absolute/docker.tgz \
  --network-tools-directory /absolute/network-tools
```

To prepare the image builder too, add the pinned `buildx` release file that
`provider-pins.json` names:

```sh
"$HOME/.hack-next/bin/hack-next" native setup \
  --engine-archive /absolute/docker.tgz \
  --network-tools-directory /absolute/network-tools \
  --builder /absolute/docker-buildx
```

Without `--builder`, offline setup still succeeds and reports
`builder: "not_prepared"`. To add the image builder to a home that is already set
up, run the command with `--builder`; the other inputs are not read again.
`--builder` is accepted only together with them.

Do not combine offline inputs with `--accept-downloads`. The network-tools
directory must contain the four pinned Alpine packages. Setup verifies the same
sizes and hashes and never falls back to downloading missing offline inputs. See
the [complete setup contract](full-reference.md#manual-candidate-upgrade-and-rollback)
for filenames and recovery details.

## Manual homes

Users of a manual bundle (see the [preview channel guide](../../guides/candidate-install.md)) run the adjacent `hack-v5 native setup`. Its default home is
`$HACK_HOME/native-runtime` or `~/.hack/native-runtime`; an absolute
`HACK_NATIVE_HOME` overrides that default. Managed `hack-next` instead keeps its
receipt-owned home and refuses a differing override.

To move a manual home, stop its projects and runtime with the old home and
matching executor, preserve that home for retained data, then select a fresh
absolute `HACK_NATIVE_HOME` and run `hack-v5 native setup` again. Setup does not
move receipts, disks or project data. Keep each home with its matching executor.

## Older setup-only homes

If an older `hack-next` home ran setup before the `hack native setup` frontend
command existed and never started a project, finish setup, run `up` then `down`
with that same launcher, and confirm its runtime is `stopped` before upgrading
or uninstalling. Older executors cannot prove setup-only quiescence; do not
delete receipts to bypass a refusal. See the
[upgrade and recovery reference](full-reference.md#manual-candidate-upgrade-and-rollback).

After preparation, continue with [Check before starting](start.md#check-before-starting).
Setup success is not proof that the project starts, retains data or switches
back to Compose correctly.
