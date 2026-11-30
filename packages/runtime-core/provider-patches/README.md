# Provider patches

Hack's native runtime runs a Hack build of the pinned SmolVM release instead of the
official archive. The build is the official `smolvm-1.35.4-darwin-arm64.tar.gz` with one
file rebuilt: `lib/libkrun.dylib`, compiled from the libkrun commit that SmolVM 1.35.4
ships (`477593c9e2cc4aaac3effa228244aaf4ab6f6970` in
[smol-machines/libkrun](https://github.com/smol-machines/libkrun), the `libkrun`
submodule of SmolVM `v1.35.4`) plus the patches in this directory. `checksums.txt` gets the
rebuilt library's new hash. Every other file, `smolvm-bin` and its signature included, is
the upstream file byte for byte. The version is recorded as `1.35.4-hack.1`; the archive
keeps the upstream directory name `smolvm-1.35.4-darwin-arm64`.

## Patches

### `libkrun/0001-vsock-unix-drain-queued-guest-output-before-shutdown.patch`

HACK-2766. When the guest shuts down the send half of a vsock connection that the host side
proxies to a Unix socket, libkrun's `UnixProxy::shutdown`
(`src/devices/src/virtio/vsock/unix.rs`) shut the host socket's write half at once, even
while guest output was still queued in `tx_buf` because the host peer read slower than the
guest wrote. The next flush then failed, the proxy reset, and the host saw end-of-file early
with no error. The native pool's Docker socket is such a proxy, so a host `docker exec` or
`hack run` lost the tail of large output: 6 to 25 percent of 1 MB runs, and every run with
a slow reader.

The patch defers the host write shutdown until `flush_tx` has sent the queued bytes. It
mirrors what libkrun already does for the TSI stream proxy (commit `c9f04ad`). It adds unit
tests for a send-half and a full shutdown with queued output and for a shutdown with
nothing queued.

Measured on an Apple Silicon Mac with the stock host `docker` CLI against the pool's
Docker socket:

| Case | SmolVM 1.35.4 | With the patch |
| --- | --- | --- |
| `docker exec`, 1.2 and 1.35 MB, 100 runs each | 6/100 and 10/100 short | 0/600 |
| `docker exec -i`, 1.2 MB | 7/50 short | 0/150 |
| `docker exec`, 10 MB | 6/20 short | 0/60 |
| slow reader, `docker exec` and `docker run --rm` | 20/20 short each | 0/40 each |

The upstream report is pending; nothing has been filed with smol-machines yet. Drop the patch
from the recipe once a SmolVM release ships an equivalent fix, and pin that release instead.

## Building

```sh
bun scripts/build-provider-archive.ts --out /new/private/directory --check
```

The script downloads the upstream archive and checks it against `smolvm.upstream` in
[`provider-pins.json`](../provider-pins.json), fetches libkrun at the pinned commit, applies the
patches listed in [`smolvm.json`](smolvm.json), builds the library with the pinned Rust
toolchain and the features in the recipe (`blk`, `net`, `input`; Hack does not use the GPU
device), sets upstream's install name `@rpath/libkrun.dylib`, ad-hoc signs it (as upstream
does: nothing in the archive carries a Developer ID signature, and `smolvm-bin` holds the
`disable-library-validation` and `hypervisor` entitlements), and checks that it exports every
`krun_*` symbol the upstream library exports. It then writes the archive deterministically:
entries sorted by path, owner `root:root`, every mtime set to the newest upstream mtime, no
extended attributes, and gzip without a name or timestamp. Build paths are remapped, so the
library holds no path of the build host. Finally it reads the archive back, requires that
only `lib/libkrun.dylib` and `checksums.txt` differ from upstream, extracts it and verifies
the signature of `smolvm-bin`. `--check` fails unless the digest and size equal
`smolvm.archive_sha256` and `smolvm.size_bytes`.

Two clean builds with the same inputs give the same SHA-256. The inputs are the upstream
archive, the libkrun commit, the patches, the Rust version and the Xcode version: Apple's
linker and SDK are part of the output, so a build with another Xcode gives another digest.
The recipe pins the Xcode the publishing workflow uses (`toolchain.xcode`); to reproduce the
pinned digest locally, build with that Xcode selected (`DEVELOPER_DIR`).

## Publishing

[`.github/workflows/provider-archive.yml`](../../../.github/workflows/provider-archive.yml)
builds the archive twice from clean on a macOS arm64 runner and requires both builds and the
pin to agree. On a pull request that changes the recipe it stops there. A
`workflow_dispatch` with `publish: true` from `next` or `main` then creates the GitHub
prerelease named by `release_tag` in this repository with the archive as its asset, and
checks that the release is a prerelease, is not the latest release, and that the pinned URL
serves the pinned bytes. It is idempotent: an existing release must already serve the same
archive.

Provider releases use the `provider-smolvm-*` tag namespace, are prereleases and are never
marked latest, so they cannot become a Hack release or update: `hack update` and the stable
update check read GitHub's latest release, which excludes prereleases; the next-channel
update check and the prerelease planner accept only `vX.Y.Z` and `vX.Y.Z-next.N` tags; and
the release workflows run only for `v*` tags.

## Upgrading an existing native home

![An existing home moves from the official 1.35.4 to 1.35.4-hack.1 through native setup](_diagrams/home-upgrade.svg)

<details><summary>Chart source</summary>

[`_diagrams/home-upgrade.mmd`](_diagrams/home-upgrade.mmd), rendered with Pele 1.9.0 (light theme); `home-upgrade.png` is the 2x render.

</details>

A home prepared with the official 1.35.4 archive records `version: 1.35.4` and the upstream
digest. This build lists that pin as its in-place predecessor (`artifact::Predecessor`).
`runtime setup inspect` reports `upgrade_available`, and `hack up` or `hack native setup`
asks for download consent as for a first setup. Setup then downloads only this archive,
stops the native pool if it still runs the official build and no project uses it, and
replaces the prepared SmolVM tree in place after checking that its guest inputs (agent root
filesystem and disk templates) are unchanged. The engine, guest packages, image builder,
runtime state, disks and volumes are kept. A pool with a running project is left running and
the upgrade refuses (`provider_upgrade_requires_stopped_runtime`); `hack down` in each
project, then `runtime down --json`, which this build can do for a pool the official build
started, and setup again.

## Changing the build

1. Add or change a patch here and list it in `smolvm.json`; bump `version` (`-hack.N`),
   `asset` and `release_tag` together.
2. Build twice with the pinned Xcode, or open the pull request and read the digest from the
   `Provider archive` check, and set `smolvm.archive_sha256`, `smolvm.size_bytes`,
   `smolvm.version` and `smolvm.url` in `provider-pins.json` and `ARCHIVE_SHA256` and
   `VERSION` in `src/provider/artifact.rs`.
3. Add the previous Hack build to `SMOLVM.upgrades_from` when only host-side files changed,
   so existing homes upgrade in place.
4. Qualify it on an Apple Silicon Mac (see "How a provider pin bump is qualified" in the
   [runtime README](../README.md)), merge, then dispatch the workflow with `publish: true`.
