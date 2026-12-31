# Provider patches and `hack-vmm` provider archive

Hack's native runtime uses Hack's `hack-vmm` engine (backed by patched `libkrun`,
`libkrunfw`, `hack-vm-agent`, and `hack-image-store`) as its sole VM backend.
The provider build recipe lives in [`hack-vmm.json`](hack-vmm.json)
(`schema: "hack.vmm-provider-build/v1"`) and is assembled deterministically by
[`scripts/build-vmm-provider-archive.ts`](../../../scripts/build-vmm-provider-archive.ts).

The resulting archive (`hack-vmm-provider-0.1.0-darwin-arm64.tar.gz`, top-level
directory `hack-vmm-provider-0.1.0-darwin-arm64`, release tag
`provider-hack-vmm-0.1.0`) contains only:

- `lib/libkrun.dylib` (built from `smol-machines/libkrun` commit `477593c9e2cc4aaac3effa228244aaf4ab6f6970` plus the patches in this directory, `--package libkrun --features blk --features net`)
- `lib/libkrunfw.5.dylib` (ABI 5, see [Firmware provenance](#firmware-provenance))
- `lib/libkrunfw.dylib` (symlink to `libkrunfw.5.dylib`)
- `bin/hack-vm-agent` (static `aarch64-unknown-linux-musl` binary from `packages/hack-vm-agent`)
- `checksums.txt`
- Optional guest inputs when prepared for release/candidate bundles: `agent-rootfs/`, `storage-template.ext4.zst`, `overlay-template.ext4.zst`

## Patches

### `libkrun/0001-vsock-unix-drain-queued-guest-output-before-shutdown.patch`

When the guest shuts down the send half of a vsock connection that the host side
proxies to a Unix socket, `libkrun`'s `UnixProxy::shutdown`
(`src/devices/src/virtio/vsock/unix.rs`) shut the host socket's write half at once,
even while guest output was still queued in `tx_buf` because the host peer read
slower than the guest wrote. The next flush then failed, the proxy reset, and the
host saw end-of-file early with no error. Because the native pool's engine socket
uses this proxy, a host `docker exec` or `hack run` could lose the tail of large
output (6 to 25 percent of 1 MB runs, and every run with a slow reader).

The patch defers the host write shutdown until `flush_tx` has sent the queued
bytes, mirroring what `libkrun` already does for the TSI stream proxy (commit
`c9f04ad`). It adds unit tests for a send-half and a full shutdown with queued
output and for a shutdown with nothing queued.

Measured on an Apple Silicon Mac against the pool's engine socket:

| Case | Unpatched `libkrun` | With the patch |
| --- | --- | --- |
| `docker exec`, 1.2 and 1.35 MB, 100 runs each | 6/100 and 10/100 short | 0/600 |
| `docker exec -i`, 1.2 MB | 7/50 short | 0/150 |
| `docker exec`, 10 MB | 6/20 short | 0/60 |
| slow reader, `docker exec` and `docker run --rm` | 20/20 short each | 0/40 each |

Drop the patch from `hack-vmm.json` once the pinned `libkrun` commit includes an
equivalent upstream fix.

## Building

Full source build on Apple Silicon macOS:

```sh
bun scripts/build-vmm-provider-archive.ts \
  --libkrunfw /absolute/path/to/libkrunfw.5.dylib \
  --out /new/private/directory
```

Offline staged-inputs assembly (macOS or Linux):

```sh
bun scripts/build-vmm-provider-archive.ts \
  --libkrun /absolute/path/to/libkrun.dylib \
  --libkrunfw /absolute/path/to/libkrunfw.5.dylib \
  --agent /absolute/path/to/hack-vm-agent \
  --out /new/private/directory
```

Standalone archive verification:

```sh
bun scripts/build-vmm-provider-archive.ts \
  --verify /absolute/path/to/hack-vmm-provider-0.1.0-darwin-arm64.tar.gz
```

The Apple Silicon library keeps the linker's symbol table layout. Stripping
the linked library can remove alignment padding when the indirect symbol
count is odd. Affected libraries can pass signature verification and still
fail to load on macOS 27. Use the staged `hack-vmm inspect-abi --libkrun PATH`
probe to verify both loading and firmware resolution. The embedded Linux
init binary keeps its existing strip settings.

In source build mode, `scripts/build-vmm-provider-archive.ts` fetches `libkrun` at
the commit pinned in [`hack-vmm.json`](hack-vmm.json)
(`477593c9e2cc4aaac3effa228244aaf4ab6f6970`), verifies every listed patch is a
regular non-symlink file and applies it, verifies the pinned Rust toolchain and
its `aarch64-unknown-linux-musl` stdlib and bundled `ld.lld` (required by
`libkrun`'s embedded `init-blob`), builds `--package libkrun` with `--locked`
and features `blk`, `net` (default `init-blob`; `hack-vmm` does not use `gpu` or
`input`), sets the install name `@rpath/libkrun.dylib`, ad-hoc signs the library,
checks `otool -D`/`otool -L` (allowing only `@rpath/`, `@loader_path/`,
`/usr/lib/`, and `/System/Library/` links), verifies all required and expected
`krun_*` ABI exports via `nm -gU`, confirms the built library references
`libkrunfw.5.dylib` and embeds zero host paths, checks `libkrunfw.5.dylib`
signature and `krunfw_get_kernel` export up front before compiling `libkrun`,
and builds or stages the static `aarch64-unknown-linux-musl` `hack-vm-agent`
binary. It packages entries
deterministically (sorted paths, normalized ownership and fixed `mtime`, no
extended attributes, deterministic gzip) and verifies the resulting archive
against `checksums.txt`, expected entries, and `forbidden_entries`.

`scripts/prepare-vmm-provider-archive.ts` checks the SHA-256 of the base
archive (`provider-smolvm-1.35.4-hack.1`) and the pinned firmware and disk
templates. It uses the base guest and templates for both builds. It builds
`libkrun.dylib` from the pinned source and committed patch. Pass `--libkrun-repository` (or `HACK_VMM_LIBKRUN_REPOSITORY`)
for an offline git mirror and `--source-archive` (or
`HACK_VMM_PROVIDER_SOURCE_ARCHIVE`) for a local copy of the pinned base archive.

On macOS the linker omits the debug map with `-Wl,-S`. Otherwise the map
can record absolute paths to Rust libraries even in a release build.
Keep `-Cstrip=none` because stripping the linked library can break the
alignment that the macOS loader requires. The host path check still runs
on the finished library.

## Firmware provenance

For a release, the [firmware build](firmware/README.md) cross-compiles the
ARM64 kernel on Linux. The Mac job checks the generated C and build config,
then builds `libkrunfw.5.dylib` (ABI 5, exporting `krunfw_get_kernel`).
Set `HACK_VMM_FIRMWARE_DIR` to the directory with `kernel.c` and
`kernel.config` when reproducing this path. An input failure stops the
build. The provider records `source_build` and the kernel payload digest.
The release checks this digest again in the distributed archive.

Local development builds without that directory can use the original
binary in `hack-vmm.json`. Its `pinned_binary` record captures the
upstream reference and member digest. The original binary (including
the one used in the .41 preview) has different kernel bytes. Neither
the release recipe nor these new checks establish its source correspondence.

The build record also identifies `libkrun` as `source_build` and the
previously compiled `hack-vm-agent` as `staged_input`. The standalone
archive builder can compile the agent itself and record `source_build`.

Two clean builds with the same inputs produce the same SHA-256. The inputs are the
`libkrun` commit, patches, `libkrunfw.5.dylib`, `hack-vm-agent`, Rust toolchain,
and Xcode version (`toolchain.xcode` in `hack-vmm.json`). To reproduce a published
digest locally, select the pinned Xcode via `DEVELOPER_DIR`.

## Changing the build

1. Add or update a patch under `libkrun/` and list it in [`hack-vmm.json`](hack-vmm.json);
   bump `version`, `directory`, `asset`, and `release_tag` together.
2. Build and verify the archive twice from clean with `scripts/build-vmm-provider-archive.ts`
   using the pinned toolchain and confirm identical SHA-256 digests.
3. Update the pinned digest and byte size in [`provider-pins.json`](../provider-pins.json)
   and the embedded pin constants in `packages/runtime-core`.
4. Qualify the updated archive on an Apple Silicon Mac (see the
   [runtime README](../README.md)) before publishing the release asset under the
   `provider-hack-vmm-*` prerelease tag namespace.

## Native notices and source downloads

The stable Apple Silicon archive and the retained preview VMM bundle carry
`THIRD-PARTY-NOTICES.txt` beside `LICENSE`. The separate release asset
`hack-native-sources.tar` includes those notices, the provider recipe and
libkrun patch, public source archives, Alpine build recipes with patches,
distfiles and license texts. The preview installer keeps its fixed payload
and single-archive checksum format. Docker, Caddy, BuildKit, Buildx and
the network tools in `provider-pins.json` are separate downloads.

The notices preserve the guest's historical `blkid` package label, identify
the [subsequent Alpine correction](https://github.com/alpinelinux/aports/commit/4ef340e38d3a885262fa916eb8ff18737663704b)
and point to the command header and the separate library license in the
included util-linux sources. Review those records before distribution.

For the pinned provider, read-only `debugfs` listings of `/` and
`/lost+found` on sparse copies of both ext4 templates showed only an
empty `lost+found`. Inode 12 is the ext4 orphan file. The storage and
overlay images are logically 20 GiB and 10 GiB respectively. Repeat this
inspection when either template digest changes.

To check a new pin, set `HACK_VMM_FIRMWARE_DIR` as above. Use a
scratch copy of the matching staged VMM bundle and run
`bun scripts/native-release-sources.ts <bundle> <output-directory>`.
The script reads the guest APK database and matches each origin to the
aports revision recorded by apk. For Alpine 3.24.4, 68 packages map to
26 recipes. Check every external distfile against its APKBUILD SHA-512
before changing `native-sources.lock`. Each row stores SHA-256, archive
filename, URL and an optional upstream notice member. Inspect the generated
notices and unpack the source tar into an empty directory. Run
`shasum -a 256 -c SHA256SUMS` there. Review both output digests in
`scripts/native-release-sources.ts` independently of the generated manifest.
