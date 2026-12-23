# `hack-image-store`

Shared host content-addressed OCI + **dual 4 KiB / 16 KiB EROFS** layer store, deterministic `containerd 2.2+` / `crun` OCI 1.1 mount planner, `ContainerRuntime` lifecycle seam, and `hack-image-store` CLI for Hack's native VM runtime.

## Goals

1. **Dual 4 KiB (`blkszbits = 12`) & 16 KiB (`blkszbits = 14`) EROFS alignment**: Linux's in-kernel `erofs` driver requires `block_size <= PAGE_SIZE`. Supporting both 4 KiB blocks (for Hack's current Linux `6.18.60 aarch64` guest kernel with `PAGESIZE = 4096`) and 16 KiB blocks (for Wave 3's custom 16 KiB Apple Silicon guest kernel, matching macOS host pages 1:1) lets one host store serve both guest generations cleanly without collisions.
2. **Single-pass streaming ingestion**: Decompress and hash each OCI layer stream **once** while streaming payloads straight into block-aligned EROFS blocks on disk—zero temporary tar files, zero double decompression, and `O(inodes)` memory usage.
3. **Deterministic, content-addressed deduplication per `(diff_id, block_size)`**: Identical uncompressed OCI layers (`diff_id`) produce byte-for-byte identical `.erofs` blobs per block size (independent of gzip, zstd, or plain tar encoding), shared across images and workspaces with crash-safe reference counting and GC.
4. **Deterministic `containerd 2.2+` + `crun` planning (`ContainerdErofsPlan`)**: Translates a `PreparedImage` and `ContainerSpec` into read-only `virtio-blk` attachments (or fscache mounts), guest EROFS mounts, topmost-first `overlayfs` mount specs, and least-privilege non-root OCI 1.1 `config.json` bundles for `crun`, enforcing kernel page-size compatibility before VM boot.

---

## 1. Dual 4 KiB / 16 KiB EROFS v1 Layout (`src/erofs.rs`)

`hack-image-store` implements a pure-Rust, Linux-kernel-compliant EROFS v1 builder, reader, and verifier (`EROFS_SUPER_MAGIC_V1 = 0xE0F5E1E2`, `EROFS_FEATURE_COMPAT_SB_CHKSUM`) parameterized by `ErofsBlockSize`:

| Variant | `blkszbits` | Block Size | Guest Kernel Compatibility (`block_size <= PAGE_SIZE`) |
|---|---|---|---|
| `ErofsBlockSize::Kib4` (`"4k"`) | `12` | `4,096` bytes | 4 KiB guests (Linux `6.18.60`) **and** 16 KiB guests |
| `ErofsBlockSize::Kib16` (`"16k"`, default) | `14` | `16,384` bytes | 16 KiB guests (Wave 3 Apple Silicon custom kernel) |

```text
Block 0 (bytes 0..block_size; 4096 or 16384):
  0..1024            Zero padding
  1024..1152         struct erofs_super_block (128 bytes, little-endian)
                       - magic            = 0xE0F5E1E2
                       - checksum         = crc32c(~0, block0[1024..block_size]) (checksum field zeroed)
                       - feature_compat   = EROFS_FEATURE_COMPAT_SB_CHKSUM (0x1)
                       - blkszbits        = 12 (4 KiB) or 14 (16 KiB)
                       - root_nid         = 1 (slot 0 reserved so no inode ever has nid == 0)
                       - inos             = exact count of reachable inodes
                       - build_time       = 0 (fixed epoch for determinism)
                       - blocks           = total blocks (file_len == blocks * block_size)
                       - meta_blkaddr     = start block of inode metadata area
                       - xattr_blkaddr    = 0 (inline xattrs only)
                       - uuid             = deterministic RFC 4122 v5 UUID derived from diff_id
  1152..block_size   Zero padding

Blocks 1 .. dir_start_blk:
  Regular file and symlink payloads (`EROFS_INODE_FLAT_PLAIN`), strictly block-aligned
  and streamed directly from the tar archive using a fixed 64 KiB buffer.

Blocks dir_start_blk .. meta_blkaddr:
  Directory blocks containing packed 12-byte `struct erofs_dirent` headers followed by
  lexicographically sorted entry names (including `.` and `..`), compatible with Linux
  EROFS binary search (`erofs_namei`).

Blocks meta_blkaddr .. total_blocks:
  32-byte slot-aligned inode metadata area:
    - Compact inodes (32B) when size <= u32::MAX, uid/gid/nlink <= u16::MAX, mtime == 0.
    - Extended inodes (64B) automatically selected when any field exceeds compact range.
    - Inline xattrs appended immediately after the inode, never straddling a block boundary.
```

### OCI Whiteouts for OverlayFS

By default (`WhiteoutMode::OverlayFs`), OCI layer whiteout conventions are mapped directly to Linux overlayfs native representations:

| OCI Tar Entry | EROFS Representation |
|---|---|
| `.wh.<name>` | Character device (`S_IFCHR`, `rdev = 0`, `EROFS_FT_CHRDEV`) named `<name>` |
| `.wh..wh..opq` | Inline xattr `trusted.overlay.opaque = "y"` (`EROFS_XATTR_INDEX_TRUSTED = 4`) on parent directory |

`WhiteoutMode::PreserveOci` is also available when raw `.wh.*` files must be kept verbatim.

### Untrusted Input Hardening & Verification

- `sanitize_tar_path` rejects `..` parent traversal, leading `/` absolute paths, NUL bytes, non-UTF-8 paths, component lengths `> 255` bytes, excessive path depth/length, and excessive entry counts or unpacked payload budgets (`ErofsBuildLimits`).
- `verify_erofs_header` and `verify_erofs_header_with_block_size` perform an O(1) block-0 check (magic, `blkszbits` in `{12, 14}`, CRC32C checksum over `1024..block_size`, exact block-size alignment, block bounds) used on deduplication hits and runtime handoff.
- `verify_erofs_image` performs full filesystem integrity verification: superblock CRC32C, root inode, cycle-free directory traversal, lexicographical dirent sorting, `.`/`..` linkage, inode/dirent type matching, inline xattr decoding, and exact `inos` count verification.

---

## 2. Single-Pass Streaming Store & Schema v2 (`src/store.rs`, `src/index.rs`)

Shared host directory layout under `$HACK_STATE_ROOT/shared/erofs/`:

```text
$HACK_STATE_ROOT/shared/erofs/
├── blobs/
│   └── sha256/
│       ├── <diff_id_hex>.4k.erofs    # immutable 4 KiB-aligned EROFS blob (mode 0o444)
│       └── <diff_id_hex>.16k.erofs   # immutable 16 KiB-aligned EROFS blob (mode 0o444)
├── tmp/                              # staging directory for in-flight single-pass builds
└── index.json                        # schema v2 manifest keyed by "<diff_id>@<4k|16k>"
```

- **Schema v2 & v1 backward compatibility**: Index records are keyed by `"<diff_id>@4k"` and `"<diff_id>@16k"` so the same OCI layer can coexist as both 4 KiB and 16 KiB blobs with independent refcounts and GC. Existing v1 `index.json` files (keyed by bare `"sha256:<hex>"` with legacy `<hex>.erofs` blobs) are loaded and migrated transparently on open while preserving legacy blob filenames.
- **Fast-path deduplication**: When `expected_diff_id` is provided and an indexed blob for `(diff_id, block_size)` already exists and passes `verify_erofs_header_with_block_size`, `ingest_layer_stream` pins `owner_ref` and returns `deduplicated = true` **without reading a single byte** from the input stream.
- **Read-only inspection**: `ErofsLayerStore::inspect_root(&Path)` inspects store state without creating directories or modifying disk.
- **Crash-safe commit points**: Temp-file + `sync_all()` + `0o444` + atomic `rename()` + parent dir `fsync`, with RAII temp cleanup on failure and index-before-unlink ordering during `gc_unreferenced()`.

---

## 3. `ContainerdErofsPlan` & `crun` OCI 1.1 Planner (`src/containerd.rs`)

`ContainerdErofsPlan::plan` and `ContainerdErofsPlan::plan_verified` translate a `PreparedImage` (base-to-top EROFS layers) + `ContainerId` + `ContainerSpec` + `ContainerdPlanOptions` into a deterministic host + guest execution plan:

1. **`virtio_blk_attachments` (`VirtioBlkAttachment`)**: Read-only disk entries (`erofs-0`, `erofs-1`, ...) mapping host `.erofs` paths to guest `/dev/vd*` devices (reserving `/dev/vda` for writable guest storage by default) matching `hack-vmm`'s `DiskSpec` contract. Empty in `ErofsMountMode::Fscache`.
2. **`guest_erofs_mounts` (`GuestErofsMount`)**: Read-only `mount -t erofs -o ro ... /run/hack-erofs/<layer_id>` instructions (or `-o ro,fsid=<id>` in `Fscache` mode) using colon-free `<layer_id>` paths.
3. **`overlayfs_mount` (`OverlayfsMountSpec`)**: Linux `overlayfs` mount with `lowerdirs` ordered **topmost-first** (exact reverse of base-to-top OCI layer order) and writable `upperdir`/`workdir`/`merged` under `/storage/overlay/<container_id>`.
4. **`oci_spec` (`OciRuntimeSpec`)**: Validated OCI Runtime Spec `1.1.0` `config.json` for `crun` with non-root least-privilege defaults (`uid = 1000`, `gid = 1000`, `noNewPrivileges = true`, empty capability sets, bounded `RLIMIT_NOFILE`/`RLIMIT_NPROC`, standard Linux pseudo-FS + user bind mounts, masked/readonly kernel paths, and cgroup v2 CPU/memory limits).
5. **Kernel page-size safety gate**: `plan_verified` reads each on-disk EROFS header and rejects 16 KiB layers when targeting `ContainerdPlanOptions::guest_4k()`, while allowing both 4 KiB and 16 KiB layers for `ContainerdPlanOptions::guest_16k()`.

---

## 4. 4× Parallel OCI Manifest Ingestion (`src/oci_manifest.rs`)

`ingest_oci_layout(&ErofsLayerStore, &Path, OciIngestOptions)` reads a standard OCI Image Layout (`index.json` + `blobs/sha256/<digest>`) supporting both OCI Image Manifest v1 (`application/vnd.oci.image.manifest.v1+json`) and Docker V2 Schema 2 (`application/vnd.docker.distribution.manifest.v2+json`), plus OCI Image Config JSON:

- **Strict validation**: Verifies manifest and config SHA-256 digests and sizes, layer count ceilings (`MAX_OCI_LAYERS = 32`), and every layer's compressed digest and uncompressed `rootfs.diff_ids` entry fail-closed.
- **4× parallel worker pool (`MAX_LAYER_CONCURRENCY = 4`)**: Parallelizes gzip/zstd/plain decompression, dual-stream hashing, and 4 KiB / 16 KiB EROFS blob staging across up to 4 threads while serializing only the final atomic blob rename and `index.json` commit—preserving exact deterministic OCI base-to-top layer order.
- **Extracted container defaults**: Returns `IngestedOciImage` containing `PreparedImage`, `ImageLayerSpec`, and `OciImageDefaults` (`env`, `cmd`, `entrypoint`, `working_dir`, `user`, `exposed_ports`, `labels`).

For a Direct VM build, `ingest-oci-archive --expected-config <digest> --manifest <digest> --squash`
checks the image config and the selected leaf manifest against the worker's
export before storing a layer or updating an image reference. The checked
config digest also names the image in the store. A mismatched export leaves
an earlier import under that name intact.

`inspect --store <dir> --direct-image <config_digest> --json` checks whether
the Linux arm64 image has a 4 KiB index entry, launch defaults and a single
squashed disk of the recorded length. It returns `{"present":false}` on a
cache miss without creating a store. A malformed index or a mismatched disk
length is an error. The runtime still verifies the disk hash and launch
defaults against its private import receipt before starting a VM.

---

## 5. `ContainerdErofsRuntime` & `GuestRuntimeTransport` (`src/containerd_runtime.rs`)

`ContainerdErofsRuntime<T: GuestRuntimeTransport>` implements `ContainerRuntime` (`RuntimeKind::ContainerdErofs`), bridging `ErofsLayerStore` + `ContainerdErofsPlan` + an injectable `GuestRuntimeTransport` (`mount_erofs_layers`, `setup_overlay`, `create_crun_container`, `start_crun_container`, `stop_crun_container`, `remove_crun_container`, `inspect_crun_container`, `exec_crun_container`, `stats_crun_container`, `teardown_overlay`, `run_buildkit`) so Wave 4b can plug in `hack-vm-agent` v2 or `containerd 2.2+` gRPC directly:

- `prepare_image`: verifies every on-disk EROFS layer header against `plan_options.guest_page_size` (rejecting 16 KiB blobs on 4 KiB guests) and pins store references.
- `create_container`: pins per-container refs, builds a verified `ContainerdErofsPlan`, and submits mounts, overlayfs setup, and `crun create` with automatic rollback on transport error.
- `remove_container` & `release_image`: tears down `crun` + `overlayfs` and releases store references cleanly so `ErofsLayerStore::gc_unreferenced()` reclaims unused blobs.
- Ships with deterministic `InMemoryGuestTransport` for contract and lifecycle testing.

---

## 6. `hack-image-store` CLI (`src/main.rs`)

Zero-extra-dependency CLI binary for host-side layer ingestion, parallel OCI layout ingestion, verification, store inspection, and GC:

```bash
# Ingest a single gzip/zstd/plain OCI layer tar as a 4 KiB or 16 KiB EROFS blob
hack-image-store ingest --tar layer.tar.gz --store ~/.hack/shared/erofs --block-size 4k --ref img:demo --json

# Ingest a multi-layer OCI image layout in parallel (4x workers) into the EROFS store
hack-image-store ingest-oci --layout ./oci-layout --store ~/.hack/shared/erofs --block-size 16k --ref img:app --json

# Full structural verification (header CRC32C, block alignment, tree, dirents, xattrs, inodes)
hack-image-store verify --image ~/.hack/shared/erofs/blobs/sha256/<hex>.4k.erofs --json

# Read-only store inspection (never creates directories or modifies index.json)
hack-image-store inspect --store ~/.hack/shared/erofs --json

# Reclaim unreferenced layers, orphan blobs, and stale staging files
hack-image-store gc --store ~/.hack/shared/erofs --json
```

Exit codes: `0` on success, `1` on runtime/store/verification error, `2` on CLI usage error.

---

## Guest Kernel Requirements

See [`KERNEL_REQUIREMENTS.md`](./KERNEL_REQUIREMENTS.md) for the verified Linux 6.18+ ARM64 16 KiB guest kernel configuration (`CONFIG_ARM64_16K_PAGES=y`, `CONFIG_EROFS_FS=y`, `CONFIG_EROFS_FS_XATTR=y`, `CONFIG_OVERLAY_FS=y`, `CONFIG_VIRTIO_BALLOON=y`, `CONFIG_PAGE_REPORTING=y`, `CONFIG_PSI=y`, `CONFIG_VIRTIO_FS=y`, `CONFIG_VIRTIO_VSOCKETS=y`, `CONFIG_BINFMT_MISC=y`) and real-VM mount proof findings.

---

## Verification

```bash
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps
```
