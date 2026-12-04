# `hack-image-store`

Shared host content-addressed OCI + **16 KiB-aligned EROFS** layer store and the typed `ContainerRuntime` lifecycle seam for Hack's native VM runtime.

## Goals

1. **1:1 Apple Silicon page alignment (`blkszbits = 14`, 16,384-byte blocks)**: Every regular file, directory block, and inode metadata block in an EROFS image is aligned to 16 KiB boundaries matching macOS / Apple Silicon host pages 1:1, eliminating 4 KiB→16 KiB read-modify-write amplification and enabling direct host page-cache sharing across guest VMs.
2. **Single-pass streaming ingestion**: Decompress and hash each OCI layer stream **once** while streaming payloads straight into 16 KiB-aligned EROFS blocks on disk—zero temporary tar files, zero double decompression, and `O(inodes)` memory usage.
3. **Deterministic, content-addressed deduplication**: Identical uncompressed OCI layers (`diff_id`) produce byte-for-byte identical `.erofs` blobs (independent of whether the upstream layer arrived as gzip, zstd, or plain tar), shared across images and workspaces with crash-safe reference counting and GC.
4. **Runtime decoupling seam (`ContainerRuntime`)**: Isolates container lifecycle operations from Docker Engine HTTP so Wave 4b can adopt `containerd 2.2+` (`erofs` snapshotter + `crun` + on-demand `buildkitd`) without altering upstream orchestration or layer storage.

---

## 1. 16 KiB-Aligned EROFS v1 Layout (`src/erofs.rs`)

`hack-image-store` implements a pure-Rust, Linux-kernel-compliant EROFS v1 builder and verifier (`EROFS_SUPER_MAGIC_V1 = 0xE0F5E1E2`, `blkszbits = 14`, `EROFS_FEATURE_COMPAT_SB_CHKSUM`):

```text
Block 0 (bytes 0..16384):
  0..1024      Zero padding
  1024..1152   struct erofs_super_block (128 bytes, little-endian)
                 - magic            = 0xE0F5E1E2
                 - checksum         = crc32c(~0, block0[1024..16384]) (checksum field zeroed)
                 - feature_compat   = EROFS_FEATURE_COMPAT_SB_CHKSUM (0x1)
                 - blkszbits        = 14 (16,384 bytes)
                 - root_nid         = 1 (slot 0 reserved so no inode ever has nid == 0)
                 - inos             = exact count of reachable inodes
                 - build_time       = 0 (fixed epoch for determinism)
                 - blocks           = total 16 KiB blocks (file_len == blocks * 16384)
                 - meta_blkaddr     = start block of inode metadata area
                 - xattr_blkaddr    = 0 (inline xattrs only)
                 - uuid             = deterministic RFC 4122 v5 UUID derived from diff_id
  1152..16384  Zero padding

Blocks 1 .. dir_start_blk:
  Regular file and symlink payloads (`EROFS_INODE_FLAT_PLAIN`), strictly 16 KiB
  block-aligned and streamed directly from the tar archive using a fixed 64 KiB buffer.

Blocks dir_start_blk .. meta_blkaddr:
  Directory blocks containing packed 12-byte `struct erofs_dirent` headers followed by
  lexicographically sorted entry names (including `.` and `..`), compatible with Linux
  EROFS binary search (`erofs_namei`).

Blocks meta_blkaddr .. total_blocks:
  32-byte slot-aligned inode metadata area:
    - Compact inodes (32B) when size <= u32::MAX, uid/gid/nlink <= u16::MAX, mtime == 0.
    - Extended inodes (64B) automatically selected when any field exceeds compact range.
    - Inline xattrs appended immediately after the inode, never straddling a 16 KiB block boundary.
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
- `verify_erofs_header` performs an O(1) 16 KiB block-0 check (magic, `blkszbits == 14`, CRC32C checksum, exact 16 KiB size alignment, block bounds) used on deduplication hits and runtime handoff.
- `verify_erofs_image` performs full filesystem integrity verification: superblock CRC32C, root inode, cycle-free directory traversal, lexicographical dirent sorting, `.`/`..` linkage, inode/dirent type matching, inline xattr decoding, and exact `inos` count verification.

---

## 2. Single-Pass Streaming Ingestion (`src/store.rs`, `src/index.rs`)

Shared host directory layout under `$HACK_STATE_ROOT/shared/erofs/`:

```text
$HACK_STATE_ROOT/shared/erofs/
├── blobs/
│   └── sha256/
│       └── <diff_id_hex>.erofs    # immutable 16 KiB-aligned EROFS blob (mode 0o444)
├── tmp/                           # staging directory for in-flight single-pass builds
└── index.json                     # versioned, atomically published manifest + refcounts
```

### Streaming Pipeline

```text
compressed OCI stream (gzip / zstd / plain tar)
  │
  ├─► HashingReader (computes compressed_digest SHA-256 on the fly)
  │     └─► BufReader (peeks 4B magic for LayerCompression::Auto)
  │           └─► MultiGzDecoder / MultiZstdDecoder / Plain
  │                 └─► HashingReader (computes uncompressed diff_id SHA-256 on the fly)
  │                       └─► tar::Archive ──► ErofsStreamWriter ──► tmp/ingest-*.erofs.tmp
```

- **Fast-path deduplication**: When `expected_diff_id` is provided and an indexed blob already exists and passes `verify_erofs_header`, `ingest_layer_stream` pins `owner_ref` and returns `deduplicated = true` **without reading a single byte** from the input stream.
- **Cross-codec deduplication**: Gzip and Zstandard encodings of the same OCI layer hash to the exact same `diff_id` and share one immutable `.erofs` blob.
- **Crash-safe commit points**:
  1. Blob staging file is written, hashed, `sync_all()`'d, marked read-only (`0o444`), atomically `rename()`'d to `blobs/sha256/<diff_id_hex>.erofs`, and the parent directory is `fsync`'d. An RAII guard removes the staging file on any error.
  2. `index.json` is written to a sibling temp file, `sync_all()`'d, atomically `rename()`'d over `index.json`, and the parent directory is `fsync`'d.
  3. During `gc_unreferenced()`, unreferenced records (`refs.is_empty()`) are removed from `index.json` and persisted **before** unlinking their `.erofs` blobs. Orphan unindexed blobs and stale `tmp/` staging files from prior crashes are also swept.

---

## 3. `ContainerRuntime` Seam & Wave 4b Integration Path (`src/runtime.rs`)

`ContainerRuntime` defines the typed lifecycle contract decoupling container execution from Docker Engine HTTP:

- `runtime_kind() -> RuntimeKind` (`Dockerd` | `ContainerdErofs`)
- `prepare_image(&self, spec: &ImageLayerSpec) -> Result<PreparedImage, RuntimeError>`
- `create_container` / `start_container` / `stop_container` / `remove_container`
- `inspect_container` / `exec_container` / `container_stats`
- `build_image(&self, spec: &BuildSpec) -> Result<ImageDigest, RuntimeError>`

### Transitioning from `dockerd` to `containerd 2.2+` + `crun`

1. **Host side (Wave 4-A, this crate)**: Pulls OCI layers once into `$HACK_STATE_ROOT/shared/erofs/blobs/sha256/<diff_id>.erofs` as immutable 16 KiB-aligned EROFS images shared across all Hack VMs via read-only `virtio-blk` / `virtio-fs` attachment.
2. **Guest side (Wave 4-B)**:
   - `containerd 2.2+` runs with the native **`erofs` snapshotter**, mounting pre-built 16 KiB EROFS lower layers directly without untarring layers into a per-VM writable root disk.
   - **`crun`** executes OCI containers directly with minimal memory overhead compared to `runc` + `dockerd`.
   - **`buildkitd`** starts strictly on demand when `ContainerRuntime::build_image` is invoked and exits when idle, keeping steady-state guest RAM overhead near zero.
3. **Contract verification**: `MockContainerRuntime` validates real on-disk EROFS headers during `prepare_image` and enforces full container state-machine invariants in unit and integration tests.

---

## Verification

```bash
cargo test -- --nocapture
cargo clippy --all-targets -- -D warnings
```
