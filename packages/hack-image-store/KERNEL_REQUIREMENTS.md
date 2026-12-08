# Guest Kernel Requirements (Linux 6.18+ ARM64 16 KiB)

This document specifies the verified Linux **6.18+ `aarch64`** guest kernel configuration required for Wave 3/4 of Hack's native Apple Silicon VM runtime (`hack-image-store` + `hack-vmm` + `containerd 2.2+` / `crun`).

---

## 1. Required Kconfig Matrix

| Kconfig Option | Required Value | Subsystem | Purpose in Wave 3/4 |
|---|---|---|---|
| `CONFIG_ARM64_16K_PAGES` | `y` | Memory / MMU | 1:1 page-size alignment with Apple Silicon macOS host (16 KiB). Eliminates 4:1 guest/host buddy fragmentation, reduces page-table depth and TLB pressure, and enables direct mounting of 16 KiB-aligned EROFS (`blkszbits = 14`) layers. |
| `CONFIG_EROFS_FS` | `y` | Rootfs / Image Store | Native Linux kernel read-only EROFS v1 driver mounting immutable shared host `.erofs` layer blobs directly via read-only `virtio-blk` or fscache without tar unpacking. |
| **`CONFIG_EROFS_FS_XATTR`** | **`y`** | **Rootfs / OverlayFS** | **Mandatory for OCI opaque directories.** Enables reading inline `trusted.overlay.opaque="y"` (`EROFS_XATTR_INDEX_TRUSTED = 4`) xattrs emitted by `hack-image-store` for `.wh..wh..opq` markers. |
| `CONFIG_OVERLAY_FS` | `y` | Container Rootfs | Stacks topmost-first read-only EROFS lowerdirs beneath a per-container writable `upperdir`/`workdir` on guest storage (`/storage/overlay/<container_id>`). |
| `CONFIG_VIRTIO_BALLOON` | `y` | Memory Reclamation | Virtio memory balloon driver enabling dynamic host memory reclamation from idle/warm-pool VMs. |
| `CONFIG_PAGE_REPORTING` | `y` | Memory Reclamation | Free-page reporting (`VIRTIO_BALLOON_F_REPORTING`) so freed guest 16 KiB pages are returned promptly to macOS without explicit balloon inflation pauses. |
| `CONFIG_PSI` | `y` | Memory / CPU Control | Pressure Stall Information (`/proc/pressure/{memory,cpu,io}`) consumed by the guest agent and host supervisor to drive proactive ballooning and admission control. |
| `CONFIG_VIRTIO_FS` | `y` | Host Workspace Mounts | High-throughput `virtio-fs` mounts for host project workspaces with DAX/page-cache coherence. |
| `CONFIG_VIRTIO_VSOCKETS` | `y` | Control Plane | Low-latency `AF_VSOCK` guest-host control channel for `hack-vm-agent` v2 (`vsock` RPCs, lifecycle control, exec streams, and fs-notify). |
| `CONFIG_BINFMT_MISC` | `y` | Cross-Arch Emulation | Registers Rosetta / QEMU user-mode handlers for transparent `linux/amd64` container execution inside `aarch64` guests. |

### Supporting Baseline Options

To keep `crun`, `containerd 2.2+`, and read-only `virtio-blk` EROFS attachments working out of the box, the guest kernel must also retain standard container/virtio fundamentals:

- `CONFIG_VIRTIO_BLK=y` — attaches shared host `.erofs` blobs as read-only `/dev/vd*` devices (`erofs-0`, `erofs-1`, ...).
- `CONFIG_CGROUPS=y`, `CONFIG_MEMCG=y`, `CONFIG_CGROUP_PIDS=y`, `CONFIG_CGROUP_CPUACCT=y`, `CONFIG_BLK_CGROUP=y` — cgroup v2 CPU, memory, and PID accounting (`ContainerRuntime::container_stats` and OCI `linux.resources`).
- `CONFIG_NAMESPACES=y`, `CONFIG_PID_NS=y`, `CONFIG_NET_NS=y`, `CONFIG_IPC_NS=y`, `CONFIG_UTS_NS=y`, `CONFIG_USER_NS=y` — OCI 1.1 container namespace isolation for `crun`.
- `CONFIG_EROFS_FS_ONDEMAND=y` *(optional)* — required only when using `ErofsMountMode::Fscache` (`-o ro,fsid=...`) instead of `ErofsMountMode::VirtioBlk`.

---

## 2. Real-VM Proof Findings (`Linux 6.18.60 aarch64`)

Live mounting tests of `hack-image-store`-generated EROFS v1 blobs inside a real Linux `6.18.60 aarch64` microVM (backed by SmolVM's bundled `libkrunfw.5.dylib`) established two hard kernel invariants that shape Wave 3/4:

### Finding A: `CONFIG_EROFS_FS_XATTR=y` Is Missing in Stock `libkrunfw.5.dylib`

- **Observed behavior on stock `libkrunfw.5.dylib` (Linux 6.18.60)**:
  - Pure-Rust EROFS v1 images built by `hack-image-store` (superblock magic `0xE0F5E1E2`, Castagnoli CRC32C checksum, flat-plain payloads, sorted dirents) **mounted cleanly** via `mount -t erofs -o ro`.
  - Stacking those EROFS layers beneath `overlayfs` **passed OCI file whiteout deletion** cleanly: `.wh.<name>` entries mapped to character devices (`S_IFCHR`, `rdev = 0:0`, `EROFS_FT_CHRDEV`) hid lower-layer files as expected.
  - However, SmolVM's prebuilt `libkrunfw.5.dylib` compiles `erofs` **without `CONFIG_EROFS_FS_XATTR`**. Because inline extended attributes are disabled in that stock kernel build, `overlayfs` cannot read the `trusted.overlay.opaque="y"` inline xattr required to honor `.wh..wh..opq` opaque directory whiteouts.
- **Wave 3/4 requirement**:
  - Hack's custom Linux 6.18+ ARM64 kernel **must enable `CONFIG_EROFS_FS_XATTR=y`** alongside `CONFIG_EROFS_FS=y` and `CONFIG_OVERLAY_FS=y` so both char `0:0` file whiteouts and `trusted.overlay.opaque="y"` opaque directories work end-to-end with zero tar extraction.

### Finding B: Page-Size Alignment (`CONFIG_ARM64_16K_PAGES=y`) & `block_size <= PAGE_SIZE`

- Linux's in-kernel `erofs` driver enforces `erofs_block_size <= PAGE_SIZE` at mount time:
  - A **4 KiB guest kernel** (`CONFIG_ARM64_4K_PAGES=y`, `getconf PAGESIZE == 4096`, as shipped in stock `libkrunfw.5.dylib`) can mount **only 4 KiB EROFS** (`blkszbits = 12`) and rejects 16 KiB EROFS (`blkszbits = 14`).
  - A **16 KiB guest kernel** (`CONFIG_ARM64_16K_PAGES=y`, `getconf PAGESIZE == 16384`) aligns 1:1 with macOS Apple Silicon host pages—eliminating 4:1 buddy fragmentation—and mounts **both** 16 KiB (`blkszbits = 14`, preferred) and 4 KiB (`blkszbits = 12`) EROFS blobs cleanly.
- `hack-image-store` enforces this invariant fail-closed before VM boot via:
  - `ErofsBlockSize::is_compatible_with_guest_page_size(guest_page_size)`
  - `ContainerdErofsPlan::plan_verified` (rejecting 16 KiB layers when `ContainerdPlanOptions::guest_4k()` is active)
  - `ContainerdErofsRuntime::prepare_image` (verifying every layer's on-disk EROFS superblock against `plan_options.guest_page_size` before pinning store refs)

---

## 3. Recommended Kconfig Fragment (`hack-arm64-16k.fragment`)

Apply on top of Linux `6.18+` `arch/arm64/configs/defconfig`:

```kconfig
# 1:1 Apple Silicon host page alignment (eliminates 4:1 buddy fragmentation)
CONFIG_ARM64_16K_PAGES=y

# EROFS v1 + inline xattrs for OCI overlayfs opaque directories (trusted.overlay.opaque="y")
CONFIG_EROFS_FS=y
CONFIG_EROFS_FS_XATTR=y
CONFIG_OVERLAY_FS=y

# Dynamic memory reclamation + pressure stall signals
CONFIG_VIRTIO_BALLOON=y
CONFIG_PAGE_REPORTING=y
CONFIG_PSI=y

# Virtio transport, workspace sharing, and cross-architecture container execution
CONFIG_VIRTIO_BLK=y
CONFIG_VIRTIO_FS=y
CONFIG_VIRTIO_VSOCKETS=y
CONFIG_BINFMT_MISC=y

# Container isolation & cgroup v2 stats for crun / containerd 2.2+
CONFIG_CGROUPS=y
CONFIG_MEMCG=y
CONFIG_CGROUP_PIDS=y
CONFIG_CGROUP_CPUACCT=y
CONFIG_BLK_CGROUP=y
CONFIG_NAMESPACES=y
CONFIG_PID_NS=y
CONFIG_NET_NS=y
CONFIG_IPC_NS=y
CONFIG_UTS_NS=y
CONFIG_USER_NS=y
```

---

## 4. Guest Kernel Qualification Checklist

When qualifying a newly built Wave 3/4 guest kernel image, verify all five gates inside the booted guest:

1. **Page size**: `getconf PAGESIZE` prints `16384`.
2. **Filesystems**: `/proc/filesystems` lists `erofs`, `overlay`, `virtiofs`, and `binfmt_misc`.
3. **EROFS xattrs + opaque whiteout**:
   - Mount two `hack-image-store`-built 16 KiB EROFS layers (lower with `dir/a.txt`, upper with `dir/.wh..wh..opq` + `dir/b.txt`) under `overlayfs` (`lowerdir=/run/hack-erofs/upper:/run/hack-erofs/lower,...`).
   - Confirm `getfattr -n trusted.overlay.opaque /run/hack-erofs/upper/dir` returns `"y"`.
   - Confirm `merged/dir` contains `b.txt` and **does not** expose `a.txt`.
   - Confirm `.wh.<file>` char `0:0` whiteout hides deleted files from lower layers.
4. **Memory pressure & ballooning**: `/proc/pressure/memory` is readable and virtio-balloon free-page reporting negotiates cleanly with the VMM.
5. **Vsock control plane**: `AF_VSOCK` listener binds and accepts framed RPC connections from the host VMM.
