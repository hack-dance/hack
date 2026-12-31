# The hack-next prerelease channel

Stable v4.3.1 uses Compose only. The Apple Silicon v5 preview includes
[Hack VMM](../versions/v5/install.md#turn-on-the-native-engine-preview).
The separate `hack-next` channel is for testing one prerelease build beside
stable. On Apple Silicon, the .41 manager and bundle support
[project selection](candidate-install.md#project-selection-in-newer-builds).
Explicit engine settings take precedence. Without a setting, new native-format
projects use native and existing Compose data keeps a project on Compose.
Linux candidates use Compose only. The .38 manager needs a
[verified replacement](candidate-install.md#rollback-recovery-and-replacing-the-manager)
before it can install .41.

Installing a candidate leaves your stable `hack` in place. Installation
does not start a VM, migrate project data or install DNS or certificate trust.
Before a Compose run through `hack-next` on the same `~/.hack`, follow
[Stop stable hackd before a Compose run](candidate-install.md#stop-stable-hackd-before-a-compose-run).

## Supported platforms and capabilities

Published prerelease notes link to this section at the prerelease's own tag.
It lists what a prerelease package covers. It does not list every project the
prerelease can run.

### Supported platform

- `darwin-arm64`: the native prerelease archive for Apple Silicon macOS. It also
  runs the Compose backend. This is the platform the release's `prerelease.json`
  records; there it means the native bundle's platform, not the only platform in
  the release (see [release metadata files](#release-metadata-files)).

### Compose-only Linux platforms

Since `5.0.0-next.23`, a release also carries these (`SHA256SUMS-linux` is in
its asset list; `5.0.0-next.22` and earlier have none). Each archive records its own
platform in the `prerelease.json` inside it.

- `linux-x86_64`: the Compose prerelease archive for Linux on x86_64 with glibc.
- `linux-arm64`: the Compose prerelease archive for Linux on arm64 with glibc.

Starting with `5.0.0-next.39`, the Rust executables target glibc 2.34 on
both architectures. The release workflow starts the CLI, lifecycle supervisor
and config compiler on Ubuntu 22.04. Building the CLI requires Zig 0.15.2 for
the embedded guest helpers. Installed CLIs do not require Zig.

The .41 Linux archives include the Rust CLI (`hack-cli`), the bundled Bun
compatibility executable (`hack-cli-compat`), the launcher, the config compiler
and its schemas, the lifecycle supervisor, the install guide, checksums and
provenance. The companion handles commands the Rust CLI still delegates.
You do not need to install Bun. A Linux archive has no
native executor, guest relay, storage witness, provider pins or MCP bundle, and
its executables are not code signed. On Linux `hack-next` runs Compose by default;
`HACK_RUNTIME_BACKEND=native` refuses, and `hack-next native setup` reports
`E_UNSUPPORTED_PLATFORM`. See
[Linux: Compose-only prereleases](candidate-install.md#linux-the-compose-only-candidate).

For a reinstall, match the installer tag to the version in the archive's
`prerelease.json`. In the .41 Linux archives, the bundled README points to
the previous installer. Use the [install guide](candidate-install.md) to
choose the intended tag. The Linux builder now pins the README's download
and manager examples to the archive version and keeps older recovery notes.

### Unsupported platforms and surfaces

- Intel (x86_64) macOS. The installer refuses before it changes a channel.
- The native backend on Linux, Linux on other architectures, musl-based Linux
  such as Alpine, and Windows. The Linux guest relay in the macOS bundle runs
  inside the native VM; it is not a Linux host package.
- Homebrew installation of a prerelease. Prerelease tags never update the
  stable Homebrew formula.
- Remote, gateway, node and dispatch workflows, and the retained macOS app.
- Retired hosted account, team and dashboard flows, Hack Tickets, and the built-in
  GitHub and Linear integrations.

### Candidate capability limits

The [native backend reference](native-candidate.md) qualifies a bounded subset.
These limits still apply to a packaged prerelease:

- Changing the environment overlay, profiles or target of a retained native graph,
  and pruning dependency caches. See
  [frontend integration status](native-candidate.md#frontend-integration-status).
- Installers that modify source files in the writable development source mode. See
  [explicit writable development source](native-candidate.md#explicit-writable-development-source).
- Named users or groups for private environment delivery. They refuse instead of
  running as root. See the private delivery notes at the end of
  [explicit cleanup after a dead foreground owner](native-candidate.md#explicit-cleanup-after-a-dead-foreground-owner).
- Local registries without an explicit opt-in, registries signed by a private
  certificate authority, mutable tags passed directly to `fetch-image`, images over
  the configured image budget, and images without a Linux ARM64 variant. See
  [registry image acquisition without Docker](native-candidate.md#registry-image-acquisition-without-docker).
- Copied or relocated native pools. See
  [manual upgrade and rollback](native-candidate.md#manual-candidate-upgrade-and-rollback).
- Downgrading onto newer state: an older prerelease that refuses state written by
  a newer one is not a rollback. See [manual upgrade and rollback](native-candidate.md#manual-candidate-upgrade-and-rollback).

### Known issues

- **Large command output through next.29.** Earlier prereleases could close a
  native exec or attach stream while output was still queued. For an affected
  bundle, write the output in the container and retrieve it with `docker cp`.
  Current releases use Hack's `hack-vmm` engine backed by a patched `libkrun`
  that drains the queue before closing. Each managed `hack-next` version gets
  its own native home. For a manual bundle reusing an older home, setup or start
  offers the update after download consent. An idle pool can stop for the
  update. A live project, pending recovery or open session blocks it. See the
  [provider patch and measurements](../../packages/runtime-core/provider-patches/README.md).
- **Large shared checkouts.** When shared folders exceed 100,000 entries in
  total, the default native setup disables file-change notifications. Edits can
  take up to five seconds to appear and guest file watchers miss them. Keep
  installed dependencies off the shared checkout if you need hot reload.
  See [shared-source limits](../native/limits.md#other-limits).
- **Concurrent projects.** Published ports and routes share the pool's bridge
  sockets. If other runs hold the slots a second project needs, startup
  returns `bridge_capacity_exhausted` before running hooks or pulling images.
  This check reserves no slots. Graph start or append can still refuse if
  another run takes them first. See [shared pool capacity](../reference/native-compose-commands.md#shared-pool-socket-capacity).
- **Lost owner during shutdown.** If the owner dies during a stop
  and its provider VM stays alive, the ended-boot recovery cannot retire that
  run. Preserve the state for diagnosis. See [native recovery](native-candidate.md).
- **Removing directories on shared source.** Bulk removal in the guest can
  leave entries behind with “Directory not empty”. Retry or remove the affected
  directory from the host. See [shared-source limits](../native/limits.md#other-limits).

## Versions and artifacts

Candidate versions have the form `BASE-next.N`, where `BASE` is the next
unreleased stable v5 line and `N` is a positive integer without leading zeros.
The current line is `5.0.0`, so candidates are `5.0.0-next.N` with the Git tag
`v5.0.0-next.N`. Each version is immutable: a failed or superseded release gets a
new number rather than replacing its tag or assets.

Semantic versioning orders `5.0.0-next.N` below `5.0.0`. After a stable release
ships, the line moves to the next unreleased version, for example `5.1.0-next.1`,
so candidates keep sorting above stable. `PRERELEASE_BASE` in
`scripts/prerelease-plan.ts` names the line, and a reviewed change on `next` moves
it. Planning refuses a version on any other line. Publication also refuses when
the line's stable tag or release exists, or when the latest stable release is at
or above the line.

The installer accepts any `5.MINOR.PATCH-next.N` version and orders versions by
line, then by number, so an upgrade from `5.0.0-next.N` to `5.1.0-next.1` is an
increase. Older managers, including those in every release through
`5.0.0-next.11`, accept only `5.0.0-next.N`. A channel created by one of them
cannot install a later line through its retained manager; use a fresh `--root`
with a newer installer.

The native archive is named `hack-BASE-next.N-darwin-arm64-native.tar.gz`, for
example `hack-5.0.0-next.12-darwin-arm64-native.tar.gz`. It
contains the complete frontend, executor, guest relay, storage root witness and its
byte manifest, config compiler and schemas, shared MCP bundle, launcher, provider
pins, guide, checksums and `prerelease.json` provenance. The compiled frontend
reports the prerelease version. The provenance records the exact source commit and
platform; filenames alone do not establish either.

The Linux archives are named `hack-BASE-next.N-linux-x86_64-compose.tar.gz` and
`hack-BASE-next.N-linux-arm64-compose.tar.gz`, with the managers
`hack-next-manager-linux-x86_64` and `hack-next-manager-linux-arm64`. Their
checksums are in a separate release asset, `SHA256SUMS-linux`: the two archives,
then the two managers. They are not in `SHA256SUMS`, because every published
macOS manager reads that file expecting exactly its own archive line and refuses
any other, which would stop `hack-next --manager upgrade` on existing installs.
`SHA256SUMS`, `INSTALLER-SHA256SUMS` and the release's `prerelease.json` keep the
shape of a macOS-only release. One installer, `hack-next-install.sh`, serves every
platform: it carries the digest of each platform's manager and picks by `uname`.
`scripts/build-compose-candidate.sh` builds a Linux bundle on its own
architecture, and packaging accepts exactly the files and order it checksums.

### Release metadata files

A release with Linux assets includes two release metadata files. Each CLI
archive also contains its own metadata file. Releases after `5.0.0-next.41`
include [the Native source archive](../../packages/runtime-core/provider-patches/firmware/README.md)
as a separate download, `hack-native-sources.tar`. This keeps the installer
archive and the checksum format compatible with older managers.

| Asset | What it says | Who reads it |
| --- | --- | --- |
| `prerelease.json` | The version, tag and source revision, and `"platform": "darwin-arm64"`. That field is the native bundle's platform, kept for published managers. It does not mean the release holds only that platform. | Every manager, macOS and Linux, when it installs or upgrades from the release. It checks the tag against the source revision. |
| `prerelease-platforms.json` (releases after `5.0.0-next.24`) | Every platform in the release: for each, the backends it runs and the names of its archive, its manager and the checksum file that lists the archive. | People and tools that want to know what a release holds. No manager reads it. |
| The `prerelease.json` inside each archive | That archive's own platform, with the same version, tag and source revision. | The manager, after it has verified the archive, and packaging. |

The release's `prerelease.json` cannot list the platforms itself. Every published
manager requires exactly its five keys and exactly `darwin-arm64` as the platform,
and refuses the release otherwise, which would stop `hack-next --manager upgrade`
on every existing install. Managers fetch the assets they ask for by name and
skip the rest, so a separate file is safe.

`prerelease-platforms.json` looks like this:

```json
{
  "schema": "hack.prerelease-platforms/v1",
  "version": "5.0.0-next.25",
  "tag": "v5.0.0-next.25",
  "source_revision": "<40-character commit>",
  "platforms": [
    {
      "platform": "darwin-arm64",
      "backends": [
        "native",
        "compose"
      ],
      "archive": "hack-5.0.0-next.25-darwin-arm64-native.tar.gz",
      "manager": "hack-next-manager-darwin-arm64",
      "checksums": "SHA256SUMS"
    },
    {
      "platform": "linux-x86_64",
      "backends": [
        "compose"
      ],
      "archive": "hack-5.0.0-next.25-linux-x86_64-compose.tar.gz",
      "manager": "hack-next-manager-linux-x86_64",
      "checksums": "SHA256SUMS-linux"
    },
    {
      "platform": "linux-arm64",
      "backends": [
        "compose"
      ],
      "archive": "hack-5.0.0-next.25-linux-arm64-compose.tar.gz",
      "manager": "hack-next-manager-linux-arm64",
      "checksums": "SHA256SUMS-linux"
    }
  ]
}
```

The set is checked against this file twice on the way to a release: when the
macOS job packages it, and again after approval, before the tag is created.
A prepare-only run stops after packaging. Publication reserves the tag with an
exclusive create and creates a draft for that tag. Only the process that received
confirmation of the tag creation may continue. If that response is lost and the
tag exists, even at the approved SHA, the workflow stops for inspection.

The workflow uploads the missing files to the draft. Before making it public,
and again on read-back, it compares the asset names, sizes and SHA-256 digests
with the local release set. The run shares five five-second waits across draft discovery, asset settling and
post-publication read-back. A size or digest mismatch, including an empty
`starter` asset left by a failed upload, stops publication and names the file.

After a timeout or GitHub 5xx, the workflow backs off and checks the tag, the
release by tag, and the authenticated release list when the tag lookup finds
nothing. A marker in the release notes identifies this invocation's draft if the
create response was lost. If the first lookup misses it, the workflow waits and
checks again before retrying creation. The workflow verifies the tag ref's
target SHA, the release tag, title,
prerelease flag and assets before accepting a published release. Each write stage
allows up to four attempts within the publish command's 20-minute deadline. If verification or publication fails, inspect the
tag and any draft. Use a new version for a fresh run.

![Prerelease publication from tag reservation through draft recovery and verified read-back](prerelease-publication.svg)

Diagram [source](prerelease-publication.mmd); rendered with Pele 1.9.0.

Packaging writes it, and both packaging and publication refuse a set it does not
describe: it must list exactly the platforms that have an archive or a manager in
the set, with those asset names, each present; and each archive's own
`prerelease.json` must name its platform, the planned version and the planned
source revision. It carries no digests; the checksum files stay the one place for
those.

Packaging accepts exactly the files and order that `scripts/build-native-candidate.sh`
checksums for a versioned build, with fixed modes for the storage witness (`0500`),
its manifest and schemas (`0600`), and the config compiler (`0755`). The witness
manifest must match the witness bytes and the planned source revision.

Verify the archive checksum and every bundled file before running the prerelease.
For the .41 Apple Silicon archive, the release workflow signs the Rust CLI,
Bun companion, native executor, config compiler, lifecycle supervisor, VMM,
image store and both libkrun libraries with Developer ID. It requires Apple to
accept the notarization submission for all nine files before packaging.

The standalone macOS manager has an ad-hoc signature. The manager checks
the integrity of bundle signatures but does not authenticate the publisher.
Use the installer from the pinned official GitHub release. It verifies the
manager digest before running it.
For release qualification, `scripts/check-installed-prerelease-vmm.ts` compares
the installed files with the archive and checks the Developer ID signatures
and the Apple submission result retained by the same build.

## Prepare and publish

Preparation and publication are separate operations. Preparation validates the
version and source, builds the complete native package, and retains reviewable
artifacts without creating a Git tag or release.

First freeze merges to `next` at the intended release head and obtain full CI:

```sh
gh workflow run ci.yml --ref next -f full=true
```

Wait for that exact SHA's full run to succeed. Ordinary `next` pushes can select a
subset and defer Intel compiler checks; even a green full unit selection is not a
release certificate. Every prerelease needs an explicit full dispatch. Its
`test` fan-in must execute `selection_mode=full` and `ci_evidence=release-full`,
and every shard and compiler host must succeed. Both plan and publish recheck
that evidence, the latest attempt and the selected run's required-check identities.
Cancelled runs never qualify. If only scoped evidence exists, the plan refuses
before building and prints this full-dispatch command. If a newer scoped push
run at the same SHA is running, failed or cancelled, wait for it to succeed or
rerun it with `gh run rerun RUN_ID` (the refusal names the run). An older full run
cannot supersede it. A new full dispatch can supersede it once the dispatch
succeeds; only successful scoped runs can be ignored in favor of older full evidence.
Manual full runs have a
separate concurrency group, so a new `next` push cannot cancel one; moving the
head still invalidates its release eligibility.

Review the **Linux first-run advisory** at the release SHA. It runs on `next`
pushes and changes to the covered PR paths. Once the workflow is on the default
branch, GitHub also starts it after a successful full `CI` dispatch on `next`,
using that dispatch's SHA. Its report is separate from required CI and
prerelease verification. Use `bun scripts/list-release-only-scripts.ts` to
list literal release script entry points that no other workflow invokes.

After full CI succeeds, dispatch the existing `Release`
workflow on that branch with an explicit version and its full commit SHA:

```sh
gh workflow run release.yml --ref next \
  -f channel=prerelease \
  -f prerelease_version=5.0.0-next.1 \
  -f source_revision=FULL_NEXT_COMMIT_SHA \
  -f publish_prerelease=false
```

Use the intended candidate's actual SHA in place of `FULL_NEXT_COMMIT_SHA` and an
unused version number. Download the `v5-prerelease-VERSION` Actions artifact from
that run to review the archive, provenance and checksum. The reusable candidate
workflow resolves from the same commit as its caller; no new default-branch
workflow registration is needed for this entry point.

When the previous published version is `5.0.0-next.38`, its manager rejects
the new `hack-cli-compat` executable. The release owner can accept the
[manager replacement step](candidate-install.md#rollback-recovery-and-replacing-the-manager)
by adding `-f accept_compat_manager_step=true` to the dispatch. The option
defaults to false. Use the same choice for preparation and publication.
The generated notes explain how to verify the replacement for each platform.

A local versioned build uses the same native bundle builder and requires a clean,
committed source checkout:

```sh
mise exec -- scripts/build-native-candidate.sh /absolute/new/candidate-bundle \
  --version=5.0.0-next.1
```

This builds software and provenance only; it does not reserve the version number,
create a tag, or publish a release.

On Linux x86_64 or arm64, use the pinned Bun, Rust and Zig 0.15.2 in a clean,
committed checkout. The wrapper links against the release glibc version even
when your host has a newer one.

```sh
bash scripts/setup-linux-release.sh scripts/build-compose-candidate.sh /absolute/new/compose-bundle \
  --version=5.0.0-next.1
```

The workflow's `build-linux` job runs it on `ubuntu-latest` and `ubuntu-24.04-arm`,
checks that the bundle starts its own `hackd`, packages the archive and that
architecture's manager, installs them through the installer into a clean home
without `sudo`, and runs `scripts/linux-first-run-check.ts` through the installed
`hack-next`. The macOS job then verifies both architectures' files, lists them in
`SHA256SUMS-linux` and renders the one installer.

On Linux and macOS, the release check starts `hackd` twice through `hack-v5`
in separate temporary homes. The first run sets the `hack-next` marker that
the channel manager supplies. The second uses the launcher's default marker.
Both runs verify that the process uses the bundle's `hack-cli` and that the
CLI and daemon report the release version. A `hack-cli-compat` process fails
this check even if it reports the same version.

Before anything is published, the build job also checks that an existing channel
can take the new prerelease. It installs the previous published prerelease into a fresh
root with that release's own standalone manager, then upgrades it to the new prerelease
with the documented `hack-next --manager upgrade` command, which runs the retained
older manager. By default, a failed upgrade fails the job. Release assets can be replaced after
publication, so the gate runs the previous release only when its manager digest is
a reviewed predecessor in `scripts/installer/channel.ts` and both its manager and
archive digests are pinned for that release in `scripts/check-prerelease-upgrade.ts`.
Add them for each release when it publishes. The managers run without the workflow token, and the job fails if the
packaged candidate changed while the gate ran. After a refusal, the job tries
`upgrade-manager` and repeats the upgrade. The dispatch option sets
`HACK_PRERELEASE_ACCEPT_MANAGER_STEP=1` only for these upgrade checks. It
accepts only the exact next.38 diagnostic naming `hack-cli-compat` on that
platform. A failed manager replacement, a failed second attempt or any other
original error still fails the release.

The Linux jobs run the same gate for their platform, with pins in
`PUBLISHED_LINUX_RELEASES` in the same file. Those reviewed pins, not a release's
asset list, decide which leg runs. While no Linux release is pinned and the
previous release has no Linux assets, there is no Linux install to upgrade. The
gate says so, and instead installs the prerelease into a fresh channel, deselects
it, selects it, rolls back and uninstalls it. Once a Linux release is pinned, the
previous release must be pinned for the platform and still have its Linux assets;
the gate then upgrades that install with its retained manager. It fails, and never
falls back to the fresh install, when a pinned release's Linux manager asset is
missing, when the previous release has no pin although Linux releases are pinned,
or when the previous release has Linux assets but no pin. Add both platforms' pins
and both Linux manager digests to `REVIEWED_PREDECESSORS` when a release with
Linux assets publishes.

The packaging job and the publish job each verify the Linux files themselves: the
installer's own extraction checks every member of each archive against the
archive's inner `SHA256SUMS`, the metadata must name the planned version, source
revision and platform, and each manager must pass a structural check: a complete
ELF64 executable header for its architecture, a program-header table inside the
file and at least one loadable segment. These checks establish that the set is
consistent and installable. They are not authentication: they do not show that a
file is the one the Linux job built.

Publication requires an explicit publish request for the exact protected `next`
commit, successful checks for that commit, and approval through a configured
`v5-prerelease` GitHub environment. An environment without required reviewers is
not an approval gate. Publication refuses missing protection or approval, changed
source, failed checks, and an existing tag or release.

To request publication after reviewing the prerelease, dispatch the same command
with `publish_prerelease=true`. The workflow checks protection and exact-head CI
before scheduling review, then checks the head, checks, human approval and tag
absence again before publication. Only the first attempt of a workflow run can
publish. If publication fails after creating a tag, preserve it for inspection
and use a new version; do not force-push or overwrite it.

After publication, the read-only `site-pin` job compares the v5 docs on `next`
with the published tag and commit. If it reports a stale pin, update the
[site manifest and installer examples](../../site/prerelease-pinning.md).
The release is already public. Do not publish it again.

The verifier reads classic check requirements from the branch's protection
summary and combines them with effective ruleset requirements. These reads use
the workflow's existing repository read permissions. Missing policy metadata or
failed API reads refuse publication; no administrative token is required.

Candidate releases are marked as GitHub prereleases and excluded from “latest.”
They never update the stable Homebrew formula. The stable release workflow rejects
prerelease tags; stable semantic releases continue to use `main`.

The branch dispatch and same-commit workflow selection follow GitHub's
[manual dispatch](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/manually-run-a-workflow)
and [reusable workflow](https://docs.github.com/en/actions/how-tos/reuse-automations/reuse-workflows)
contracts. The Linux bundles build on `ubuntu-latest` and `ubuntu-24.04-arm`, and
the release set is packaged on the Apple Silicon `macos-15` runner; application
VM tests remain on a separately qualified native host.

### Recover container images after a preview ships

If a runtime image job fails after the CLI ships, check the published
preview tag, its commit and the current Docker Hub and GHCR tags. Leave
the CLI release and its assets in place. From protected `next`, ask the
Release workflow to build just the images. For example, for preview .41
the following command runs without publishing.

```sh
gh workflow run release.yml --ref next \
  -f channel=prerelease-images \
  -f prerelease_version=5.0.0-next.41 \
  -f source_revision=9741d95ad89b8b364ad282d29f845211018fbbb5 \
  -f publish_prerelease=false
```

Recovery accepts only the latest published preview. Use its version and
full commit SHA. The workflow compares the tag, release and checksum of
`prerelease.json` before building. AMD64 and ARM64 runners each build
and smoke-test the full and slim images. Each new build uses its versioned
GHCR tag so BuildKit records the platform image digest in the provenance
statement. The publisher combines the tested images and their provenance
without recompiling under emulation. Assembly warns if a build record
doesn't identify its platform image. Older archives can still be recovered
unchanged. Check any warnings before promoting a release.

Running the image workflow directly only verifies the build. Publishing
requires the Release workflow.

After checking the dry run, repeat the command with
`-f image_source_run=<dry-run-id>` and `-f publish_prerelease=true`.
Use the numeric run ID from the Actions URL. Obtain a new
`v5-prerelease` environment review for this dispatch.

If publication stops after writing a tag, use the run ID that produced
those images for `image_source_run` on both the dry run and the fresh
publish dispatch. Rebuilding can change the creation time and digest.
Use a completed Release run on `next` with both native checks passing
on its first and only attempt. The workflow retains both OCI archives
for 14 days, verifies their checksums and repeats the native smoke tests
against the requested version and commit. If either archive is missing
or expired, stop and inspect the registry state. Never replace an
existing version tag with a different build.

The job verifies the versioned tags at each configured registry
before moving `next` or `next-slim`. It stops on an existing version with
a different digest. Registry writes are separate operations. If any write
fails, inspect each tag and its digest before deciding how to proceed.
Verify both architectures and pull the versioned image from each registry
before directing users to it.

## Install, upgrade and return to stable

Use the [candidate installer guide](candidate-install.md) for the explicit
version-pinned installation commands and lifecycle controls. The installer keeps
candidate bundles and homes separate from stable `hack` and `~/.hack`; it does not
change shell configuration or silently select a candidate.

Bundles from `5.0.0-next.3` onward add the storage root witness and its manifest.
A channel created by the `5.0.0-next.1` or `5.0.0-next.2` installer keeps that
release's `manager.py`, which refuses the new layout by design rather than
selecting files it cannot verify. Before upgrading such a channel, stop its
runtimes, download and review the newer tag's installer, run its `upgrade-manager`
against the existing root, then run `upgrade`. See
[upgrade, roll back and return to stable](candidate-install.md#upgrade-roll-back-and-return-to-stable).
A fresh `--root` does not need this step.

Channels created by the `5.0.0-next.3`, `next.4` or `next.5` installer share one
manager. It accepts at most 17 archive members, the exact size of the layout those
releases ship, and no file names beyond it. Later installers use a fixed 64-member
ceiling, but every member must still be a reviewed name in a complete group. A
later bundle that adds a file therefore needs the same `upgrade-manager` step
first. Upgrading with that newer installer against such a channel also refuses
until you run it, and leaves the channel unchanged.

Bundles from `5.0.0-next.18` onward add the lifecycle supervisor executable
(`hack-lifecycle-supervisor`). A channel installed by `5.0.0-next.17` or earlier
keeps that release's compiled manager, which refuses the new member: `upgrade`
fails with "Foreign, duplicate or traversing archive entry." and leaves the channel
unchanged. The `5.0.0-next.18` standalone manager cannot take such a channel over
either, because no compiled predecessor was listed before it. Upgrade a channel
a compiled manager installed (`next.6` to `next.17`) to `5.0.0-next.19` or later
instead: run that release's standalone manager with `upgrade-manager` against the
existing root, then `upgrade`. The takeover refuses a channel layout it cannot
validate, such as one from the `next.1` to `next.5` Python installer; use a fresh
`--root` for those. Managers
from `5.0.0-next.19` onward name an unknown file and give that step when they
refuse. A fresh `--root` does not need it.

Compiled-manager downloads share one total deadline and an inactivity limit. Connection
interruptions and HTTP 502/503/504 receive up to three fresh attempts with bounded
backoff. Checksums, signatures, URL/size refusals and uncertain cancellation never
retry. There is no persistent byte-range resume: a rerun starts from byte zero.
A refused installation preserves the selection, retained bundles and homes.
The installer removes its stage; a later install under the exclusive manager lock
also reclaims abandoned stages with the expected private ownership and name.
Unsafe entries refuse before reclamation.

An upgrade retains the previous bundle and home. With the manager shipped in
`5.0.0-next.38`, let candidate commands finish and stop affected native projects
and their runtime before upgrading. [Managers with online upgrades](candidate-install.md#managers-with-online-upgrades)
can install a bundle and switch new launches while existing commands keep
running on their original versions. Check `hack-next --manager status` for
the selected version and running processes.

With the .41 manager and a matching Rust bundle, `hack-next up` runs in
the launcher's process. A single Ctrl-C asks Compose to stop gracefully.
A second Ctrl-C can force shutdown. Wait for the command to exit and check
`hack-next ps` before starting the project again. Older managers can forward
a terminal interrupt twice. Upgrade the manager as well as the bundle.

Even with online upgrades, `select`, `rollback`, `stable` and `uninstall --apply`
require launchers to exit and affected native runtimes to be idle. If a check
times out or ownership is uncertain, keep the current selection and inspect
the reported problem before retrying.

Rollback selects a retained, verified candidate installation. With shared-home
support, each upgrade keeps the original native and CLI homes on macOS. Keep
the version directory that owns them. An older version with its own home uses
that home again. Rollback cannot undo data changes. The `stable` operation
deselects the prerelease and keeps all its bundles and homes. Run your
existing stable `hack` directly.

### Uninstall without deleting candidate data

`hack-next --manager uninstall` previews removal without changing files or stopping
applications. `hack-next --manager uninstall --apply` requires every retained
version to confirm quiescence. It moves the complete channel, including its homes,
to a private sibling and prints a rollback manifest. Stable Hack, its home and your
shell PATH are unchanged. No candidate data is deleted.

Uninstalling does not stop Hack's global containers. If you ran `global install`
through `hack-next`, run `hack-next global down` before `uninstall --apply`;
afterwards the launcher is gone, and the proxy and logging containers would keep
running until you stop them with Docker.

To undo it, run the retained `manager` executable with the original `--root` and
`uninstall --rollback-manifest /path/to/manifest`. Rollback checks the retained
channel identity and refuses to replace an occupied original path. Keep the
manifest and retained directory together until you choose to dispose of them.

For stable CLI installations, `bun run uninstall:local` from a checkout removes
only `$HOME/.hack/bin/hack`; it can be repeated and retains user data. See
[Update](../versions/v5/install.md#update) for the stable updater.

Before accepting a candidate for a project, verify normal start, status, logs,
exec, run, restart and retaining shutdown, then exercise its browser sign-in,
data-backed pages and assets. Record the bundle version and source commit with
the result. Unit tests, hosted CI and a responding health endpoint do not replace
that application check.

### Lifecycle supervisor packaging

New release archives include `hack-lifecycle-supervisor` beside the CLI. The
standard and slim installers install it with executable mode 0755; Homebrew keeps
it beside `libexec/hack`. Source installs prepare it with
`bun run build:lifecycle-supervisor` (Rust 1.97.1, locked dependencies).
The slim runtime image includes the same sibling executable.

Stable archives build it for macOS arm64/x86_64 and Linux arm64/x86_64. The
.41 Apple Silicon prerelease includes the supervisor in the signed and notarized
set. The Compose-only Linux prereleases carry it unsigned. Bundle checksums
cover the supervisor on both platforms. Retained managers accept older bundles
without this helper. Packaging leaves the lifecycle runner default unchanged.

Self-upgrades stage the helper before publishing the CLI, retain its previous
bytes and SHA-256 in the backup, and restore it if publication fails.
Before publishing anything, a self-upgrade asks the staged CLI which helper
handshake it requires and refuses the release, leaving the installation
unchanged, if the staged helper is missing or answers differently. Releases
whose CLI predates the helper are still accepted. Keep the
helper with its matching CLI when moving an installation.
