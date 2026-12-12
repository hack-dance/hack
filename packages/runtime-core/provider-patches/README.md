# Provider patches and `hack-vmm` provider archive

Hack's native runtime uses Hack's `hack-vmm` engine (backed by patched `libkrun`,
`libkrunfw`, `hack-vm-agent`, and `hack-image-store`) as its sole VM backend.
The provider build recipe lives in [`hack-vmm.json`](hack-vmm.json)
(`schema: "hack.vmm-provider-build/v1"`) and is assembled deterministically by
[`scripts/build-vmm-provider-archive.ts`](../../../scripts/build-vmm-provider-archive.ts).

The resulting archive (`hack-vmm-provider-0.1.0-darwin-arm64.tar.gz`, top-level
directory `hack-vmm-provider-0.1.0-darwin-arm64`, release tag
`provider-hack-vmm-0.1.0`) contains only:

- `lib/libkrun.dylib` (built from the pinned `libkrun` commit plus the patches in this directory)
- `lib/libkrunfw.5.dylib`
- `lib/libkrunfw.dylib` (symlink to `libkrunfw.5.dylib`)
- `bin/hack-vm-agent` (static `aarch64-unknown-linux-musl` binary from `packages/hack-vm-agent`)
- `checksums.txt`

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

In source build mode, `scripts/build-vmm-provider-archive.ts` fetches `libkrun` at
the commit pinned in [`hack-vmm.json`](hack-vmm.json), applies every listed patch,
builds `libkrun.dylib` with the pinned Rust toolchain and features (`blk`, `net`,
`input`), sets the install name `@rpath/libkrun.dylib`, ad-hoc signs the library,
and builds or stages the static `aarch64-unknown-linux-musl` `hack-vm-agent`
binary. It packages entries deterministically (sorted paths, normalized ownership
and fixed `mtime`, no extended attributes, deterministic gzip) and verifies the
resulting archive against `checksums.txt`, expected entries, and `forbidden_entries`.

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
