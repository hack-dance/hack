//! Pure-Rust 4 KiB / 16 KiB-aligned EROFS v1 image builder, reader, and verifier.
//!
//! Produces deterministic, Linux-kernel-compliant EROFS images supporting both:
//! - **4 KiB (`blkszbits = 12`, 4,096-byte blocks)**: compatible with 4 KiB-page Linux
//!   guest kernels (such as Hack's current Linux 6.18.60 aarch64 guest kernel).
//! - **16 KiB (`blkszbits = 14`, 16,384-byte blocks)**: matches Apple Silicon host pages
//!   and 16 KiB-page Linux arm64 guest kernels 1:1.
//!
//! Linux `erofs` requires `block_size <= PAGE_SIZE`, so a 4 KiB guest kernel mounts
//! 4 KiB EROFS images while a 16 KiB guest kernel can mount both 4 KiB and 16 KiB images.
//!
//! Single-pass streaming layout (`B = 4096` or `16384`):
//!
//! ```text
//! ┌──────────────────────────┐ Block 0 (B bytes)
//! │ 0..1024   : zero pad     │
//! │ 1024..1152: superblock   │  magic=0xE0F5E1E2, blkszbits=12|14, CRC32C checksum
//! │ 1152..B   : zero pad     │
//! ├──────────────────────────┤ Blocks 1 .. dir_start_blk
//! │ Regular file & symlink   │  FLAT_PLAIN, strictly B-byte block-aligned;
//! │ payloads (streamed)      │  streamed directly from tar without buffering
//! ├──────────────────────────┤ Blocks dir_start_blk .. meta_blkaddr
//! │ Directory blocks         │  sorted `erofs_dirent` headers + packed names
//! ├──────────────────────────┤ Blocks meta_blkaddr .. total_blocks
//! │ Inode metadata area      │  32B compact / 64B extended inodes + inline xattrs
//! └──────────────────────────┘
//! ```
//!
//! Regular file bytes stream directly from the tar reader into block-aligned disk
//! blocks using a fixed 64 KiB I/O buffer so memory usage scales with inode count
//! rather than layer byte size.

use crate::error::StoreError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// EROFS v1 superblock magic (`EROFS_SUPER_MAGIC_V1`).
pub const EROFS_SUPER_MAGIC_V1: u32 = 0xE0F5_E1E2;
/// Byte offset of `struct erofs_super_block` inside block 0.
pub const EROFS_SUPER_OFFSET: usize = 1024;
/// On-disk size of `struct erofs_super_block`.
pub const EROFS_SUPER_SIZE: usize = 128;
/// Log2 of the 4 KiB EROFS block size (`1 << 12 = 4096`).
pub const EROFS_BLKSZBITS_4K: u8 = 12;
/// 4 KiB block size compatible with 4 KiB-page Linux guest kernels.
pub const EROFS_BLOCK_SIZE_4K: usize = 1 << EROFS_BLKSZBITS_4K;
/// Log2 of the 16 KiB EROFS block size (`1 << 14 = 16384`).
pub const EROFS_BLKSZBITS_16K: u8 = 14;
/// 16 KiB block size matching Apple Silicon host page size 1:1.
pub const EROFS_BLOCK_SIZE_16K: usize = 1 << EROFS_BLKSZBITS_16K;
/// Default 16 KiB block size constant retained for backwards compatibility.
pub const EROFS_BLOCK_SIZE: usize = EROFS_BLOCK_SIZE_16K;
/// Compatible feature flag enabling superblock CRC32C verification.
pub const EROFS_FEATURE_COMPAT_SB_CHKSUM: u32 = 0x0000_0001;
/// Inode slot size in bytes (`1 << EROFS_ISLOTBITS`, `EROFS_ISLOTBITS = 5`).
pub const EROFS_ISLOT_SIZE: usize = 32;
/// On-disk size of `struct erofs_dirent`.
pub const EROFS_DIRENT_SIZE: usize = 12;

/// Supported EROFS filesystem block sizes.
///
/// Linux's in-kernel `erofs` driver requires `block_size <= PAGE_SIZE`:
/// - [`Self::Kib4`] (`blkszbits = 12`, 4,096 bytes) works on both 4 KiB and 16 KiB guest kernels.
/// - [`Self::Kib16`] (`blkszbits = 14`, 16,384 bytes, default) aligns 1:1 with Apple Silicon
///   host pages and 16 KiB-page Linux arm64 guest kernels.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum ErofsBlockSize {
    /// 4 KiB blocks (`blkszbits = 12`, 4,096 bytes).
    #[serde(rename = "4k")]
    Kib4,
    /// 16 KiB blocks (`blkszbits = 14`, 16,384 bytes).
    #[default]
    #[serde(rename = "16k")]
    Kib16,
}

impl ErofsBlockSize {
    /// Return the superblock `blkszbits` exponent (`12` for 4 KiB, `14` for 16 KiB).
    pub const fn blkszbits(self) -> u8 {
        match self {
            Self::Kib4 => EROFS_BLKSZBITS_4K,
            Self::Kib16 => EROFS_BLKSZBITS_16K,
        }
    }

    /// Return the block size in bytes (`4096` for 4 KiB, `16384` for 16 KiB).
    pub const fn bytes(self) -> usize {
        match self {
            Self::Kib4 => EROFS_BLOCK_SIZE_4K,
            Self::Kib16 => EROFS_BLOCK_SIZE_16K,
        }
    }

    /// Return the block size in bytes as `u32`.
    pub const fn bytes_u32(self) -> u32 {
        self.bytes() as u32
    }

    /// Return the block size in bytes as `u64`.
    pub const fn bytes_u64(self) -> u64 {
        self.bytes() as u64
    }

    /// Short canonical identifier used in index keys, blob filenames, and CLI flags (`"4k"` or `"16k"`).
    pub const fn label(self) -> &'static str {
        match self {
            Self::Kib4 => "4k",
            Self::Kib16 => "16k",
        }
    }

    /// Human-readable block size string (`"4 KiB"` or `"16 KiB"`).
    pub const fn human_label(self) -> &'static str {
        match self {
            Self::Kib4 => "4 KiB",
            Self::Kib16 => "16 KiB",
        }
    }

    /// Parse from an EROFS superblock `blkszbits` value.
    pub const fn from_blkszbits(blkszbits: u8) -> Option<Self> {
        match blkszbits {
            EROFS_BLKSZBITS_4K => Some(Self::Kib4),
            EROFS_BLKSZBITS_16K => Some(Self::Kib16),
            _ => None,
        }
    }

    /// Parse from an exact byte block size (`4096` or `16384`).
    pub const fn from_bytes(bytes: u32) -> Option<Self> {
        match bytes {
            4096 => Some(Self::Kib4),
            16384 => Some(Self::Kib16),
            _ => None,
        }
    }

    /// Check whether an EROFS image with this block size can be mounted on a guest kernel
    /// with page size `guest_page_size` (Linux `erofs` requires `block_size <= PAGE_SIZE`).
    pub const fn is_compatible_with_guest_page_size(self, guest_page_size: Self) -> bool {
        self.bytes() <= guest_page_size.bytes()
    }
}

impl fmt::Display for ErofsBlockSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

impl FromStr for ErofsBlockSize {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "4k" | "4kib" | "4096" => Ok(Self::Kib4),
            "16k" | "16kib" | "16384" => Ok(Self::Kib16),
            other => Err(format!(
                "invalid EROFS block size '{other}': expected '4k' or '16k'"
            )),
        }
    }
}

/// Format a 128-bit EROFS volume UUID as a canonical lowercase RFC 4122 string.
pub fn format_erofs_uuid(uuid: &[u8; 16]) -> String {
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        uuid[0],
        uuid[1],
        uuid[2],
        uuid[3],
        uuid[4],
        uuid[5],
        uuid[6],
        uuid[7],
        uuid[8],
        uuid[9],
        uuid[10],
        uuid[11],
        uuid[12],
        uuid[13],
        uuid[14],
        uuid[15]
    )
}

const EROFS_INODE_LAYOUT_COMPACT: u16 = 0;
const EROFS_INODE_LAYOUT_EXTENDED: u16 = 1;
const EROFS_INODE_FLAT_PLAIN: u16 = 0;
const EROFS_INODE_FLAT_INLINE: u16 = 2;

const EROFS_FT_REG_FILE: u8 = 1;
const EROFS_FT_DIR: u8 = 2;
const EROFS_FT_CHRDEV: u8 = 3;
const EROFS_FT_BLKDEV: u8 = 4;
const EROFS_FT_FIFO: u8 = 5;
const EROFS_FT_SOCK: u8 = 6;
const EROFS_FT_SYMLINK: u8 = 7;

const S_IFMT: u16 = 0o170000;
const S_IFIFO: u16 = 0o010000;
const S_IFCHR: u16 = 0o020000;
const S_IFDIR: u16 = 0o040000;
const S_IFBLK: u16 = 0o060000;
const S_IFREG: u16 = 0o100000;
const S_IFLNK: u16 = 0o120000;
const S_IFSOCK: u16 = 0o140000;

/// Linux `EROFS_XATTR_INDEX_TRUSTED` prefix index (`"trusted."`).
const EROFS_XATTR_INDEX_TRUSTED: u8 = 4;
/// Overlayfs opaque directory xattr suffix (combined with `"trusted."`).
const OVERLAY_OPAQUE_SUFFIX: &[u8] = b"overlay.opaque";
const OVERLAY_OPAQUE_VALUE: &[u8] = b"y";
/// Size of `struct erofs_xattr_ibody_header`.
const EROFS_XATTR_IBODY_HDR_SIZE: usize = 12;
/// `i_xattr_icount` for a single `trusted.overlay.opaque = "y"` inline xattr:
/// header (12B) + entry hdr (4B) + align4(14 + 1 = 15 -> 16B) = 32B -> 1 + (20 / 4) = 6.
const OPAQUE_XATTR_ICOUNT: u16 = 6;
const OPAQUE_XATTR_BYTES: usize = 32;

const MAX_COMPONENT_LEN: usize = 255;
const STREAM_COPY_BUF_SIZE: usize = 256 * 1024;
const EROFS_WRITE_BUF_SIZE: usize = 256 * 1024;
static ZERO_BLOCK: [u8; EROFS_BLOCK_SIZE_16K] = [0u8; EROFS_BLOCK_SIZE_16K];

/// Castagnoli CRC32C lookup table (reflected polynomial `0x82F63B78`).
const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut j = 0;
        while j < 8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
            j += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Compute uninverted Castagnoli CRC32C matching Linux kernel `crc32c(seed, data, len)`
/// and `erofs-utils`'s `erofs_crc32c`.
///
/// For EROFS superblock verification, pass `seed = 0xFFFF_FFFF` (`~0u32`) over
/// `block0[EROFS_SUPER_OFFSET..EROFS_BLOCK_SIZE]` with the `checksum` field zeroed.
pub fn erofs_crc32c(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32C_TABLE[idx];
    }
    crc
}

/// Default maximum byte length of a single tar PAX/GNU extension record (64 KiB).
pub const DEFAULT_MAX_TAR_EXTENSION_BYTES: usize = 64 * 1024;
/// Default maximum decoded tar stream length in bytes (8.5 GiB).
pub const DEFAULT_MAX_DECODED_TAR_BYTES: u64 = 8 * 1024 * 1024 * 1024 + 512 * 1024 * 1024;
/// Default maximum total EROFS output image size in bytes (16 GiB).
pub const DEFAULT_MAX_EROFS_OUTPUT_BYTES: u64 = 16 * 1024 * 1024 * 1024;

/// Default maximum file payload bytes allocated by [`read_erofs_file`] (64 MiB).
pub const DEFAULT_MAX_READ_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Default maximum directory entries decoded per directory by EROFS readers/verifiers.
pub const DEFAULT_MAX_READ_DIR_ENTRIES: usize = 200_000;
/// Default maximum raw directory byte length decoded per directory (64 MiB).
pub const DEFAULT_MAX_READ_DIR_BYTES: u64 = 64 * 1024 * 1024;
/// Default maximum total reachable inodes traversed by [`verify_erofs_image`].
pub const DEFAULT_MAX_VERIFY_INODES: u64 = 200_001;
/// Default maximum directory nesting depth traversed by [`verify_erofs_image`].
pub const DEFAULT_MAX_VERIFY_DIR_DEPTH: usize = 128;
/// Default maximum inline xattr buffer size allocated per inode (64 KiB).
pub const DEFAULT_MAX_INLINE_XATTR_BYTES: usize = 64 * 1024;

/// Resource ceilings enforced while ingesting untrusted OCI layer archives or trees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErofsBuildLimits {
    /// Maximum total entries / generated non-root inodes (including implicit parent
    /// directories and resolved whiteouts) per layer.
    pub max_entries: u64,
    /// Maximum byte size of a single regular file.
    pub max_file_bytes: u64,
    /// Maximum cumulative unpacked payload bytes (regular files and symlink targets) across the layer.
    pub max_total_unpacked_bytes: u64,
    /// Maximum raw path length in bytes.
    pub max_path_bytes: usize,
    /// Maximum directory nesting depth.
    pub max_path_depth: usize,
    /// Maximum symlink target length in bytes.
    pub max_symlink_bytes: usize,
    /// Maximum byte size of any single PAX (`x`/`g`) or GNU (`L`/`K`) tar extension record.
    pub max_extension_bytes: usize,
    /// Maximum total decoded tar stream bytes read before rejecting the archive.
    pub max_decoded_tar_bytes: u64,
    /// Maximum total EROFS output bytes written (including block padding, directories, and metadata).
    pub max_output_bytes: u64,
}

impl ErofsBuildLimits {
    /// Compute the effective decoded tar stream byte ceiling bounded by both
    /// [`Self::max_decoded_tar_bytes`] and a tight framing upper bound derived from
    /// [`Self::max_total_unpacked_bytes`], [`Self::max_entries`], and [`Self::max_extension_bytes`].
    pub fn effective_decoded_tar_bytes(&self) -> u64 {
        let per_entry_framing = self.max_entries.saturating_mul(4096);
        let extension_headroom = (self.max_extension_bytes as u64).saturating_mul(2);
        let derived = self
            .max_total_unpacked_bytes
            .saturating_add(per_entry_framing)
            .saturating_add(extension_headroom)
            .saturating_add(64 * 1024);
        self.max_decoded_tar_bytes.min(derived)
    }
}

impl Default for ErofsBuildLimits {
    fn default() -> Self {
        Self {
            max_entries: 200_000,
            max_file_bytes: 4 * 1024 * 1024 * 1024,
            max_total_unpacked_bytes: 8 * 1024 * 1024 * 1024,
            max_path_bytes: 4096,
            max_path_depth: 128,
            max_symlink_bytes: 4096,
            max_extension_bytes: DEFAULT_MAX_TAR_EXTENSION_BYTES,
            max_decoded_tar_bytes: DEFAULT_MAX_DECODED_TAR_BYTES,
            max_output_bytes: DEFAULT_MAX_EROFS_OUTPUT_BYTES,
        }
    }
}

/// Explicit memory and traversal ceilings enforced when reading or verifying an EROFS image,
/// independent of the image's on-disk or superblock-declared byte length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErofsReadLimits {
    /// Maximum file or symlink payload bytes that [`read_erofs_file_with_limits`] will allocate.
    pub max_file_bytes: u64,
    /// Maximum directory entries decoded from a single directory.
    pub max_dir_entries: usize,
    /// Maximum raw directory byte size decoded from a single directory.
    pub max_dir_bytes: u64,
    /// Maximum reachable inodes traversed during [`verify_erofs_image_with_limits`].
    pub max_verify_inodes: u64,
    /// Maximum directory nesting depth traversed during [`verify_erofs_image_with_limits`].
    pub max_dir_depth: usize,
    /// Maximum inline xattr body bytes allocated per inode.
    pub max_inline_xattr_bytes: usize,
}

impl Default for ErofsReadLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_MAX_READ_FILE_BYTES,
            max_dir_entries: DEFAULT_MAX_READ_DIR_ENTRIES,
            max_dir_bytes: DEFAULT_MAX_READ_DIR_BYTES,
            max_verify_inodes: DEFAULT_MAX_VERIFY_INODES,
            max_dir_depth: DEFAULT_MAX_VERIFY_DIR_DEPTH,
            max_inline_xattr_bytes: DEFAULT_MAX_INLINE_XATTR_BYTES,
        }
    }
}

/// How OCI whiteout markers (`.wh.<name>` and `.wh..wh..opq`) are represented in EROFS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WhiteoutMode {
    /// Map `.wh.<name>` to an overlayfs 0/0 character device (`S_IFCHR`, `rdev = 0`)
    /// and `.wh..wh..opq` to the `trusted.overlay.opaque = "y"` directory inline xattr.
    #[default]
    OverlayFs,
    /// Preserve `.wh.*` entries verbatim as regular zero-byte files.
    PreserveOci,
}

/// Configuration options for EROFS image construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErofsBuildOptions {
    /// Filesystem block size (`4 KiB` or `16 KiB`; defaults to [`ErofsBlockSize::Kib16`]).
    pub block_size: ErofsBlockSize,
    /// Safety bounds against archive bombs and path traversal.
    pub limits: ErofsBuildLimits,
    /// Whiteout encoding mode.
    pub whiteout_mode: WhiteoutMode,
    /// Optional volume label written to the 16-byte superblock `volume_name` field.
    pub volume_name: String,
    /// Optional deterministic seed (typically the OCI `diff_id`) used to derive the
    /// 128-bit superblock UUID.
    pub deterministic_uuid_seed: Option<Vec<u8>>,
}

impl Default for ErofsBuildOptions {
    fn default() -> Self {
        Self {
            block_size: ErofsBlockSize::default(),
            limits: ErofsBuildLimits::default(),
            whiteout_mode: WhiteoutMode::OverlayFs,
            volume_name: "hack-erofs".to_owned(),
            deterministic_uuid_seed: None,
        }
    }
}

/// Build statistics returned after finalizing an EROFS image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErofsBuildReport {
    /// Configured EROFS block size (`4k` or `16k`).
    pub block_size: ErofsBlockSize,
    /// Total blocks in the generated EROFS image.
    pub blocks: u32,
    /// Total byte length (`blocks * block_size.bytes()`).
    pub image_bytes: u64,
    /// Total unpacked payload bytes streamed from the layer.
    pub unpacked_bytes: u64,
    /// Total reachable inodes written to the image (including root).
    pub inos: u64,
    /// Root inode slot identifier (`root_nid`, always >= 1).
    pub root_nid: u16,
    /// Block address where the inode metadata area begins.
    pub meta_blkaddr: u32,
    /// Superblock CRC32C checksum.
    pub checksum: u32,
    /// Deterministic 128-bit volume UUID.
    pub uuid: [u8; 16],
}

/// Fast O(1) header check summary returned by [`verify_erofs_header`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErofsHeaderInfo {
    /// Filesystem block size in bytes (`4096` or `16384`).
    pub block_size: u32,
    /// Total blocks declared in superblock.
    pub blocks: u32,
    /// Exact on-disk file size in bytes.
    pub image_bytes: u64,
    /// Total inodes declared in superblock.
    pub inos: u64,
    /// Root directory `nid`.
    pub root_nid: u16,
    /// Start block of metadata area.
    pub meta_blkaddr: u32,
    /// Start block of shared xattr area (0 when only inline xattrs are used).
    pub xattr_blkaddr: u32,
    /// Compatible feature bitmask.
    pub feature_compat: u32,
    /// Verified CRC32C superblock checksum.
    pub checksum: u32,
    /// 128-bit volume UUID.
    pub uuid: [u8; 16],
}

impl ErofsHeaderInfo {
    /// Return the strongly typed [`ErofsBlockSize`] corresponding to [`Self::block_size`].
    pub const fn block_size_enum(&self) -> Option<ErofsBlockSize> {
        ErofsBlockSize::from_bytes(self.block_size)
    }
}

/// Full structural verification summary returned by [`verify_erofs_image`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErofsSummary {
    /// Filesystem block size in bytes (`4096` or `16384`).
    pub block_size: u32,
    /// Total blocks in the image.
    pub blocks: u32,
    /// Exact on-disk image size in bytes (`blocks * block_size`).
    pub image_bytes: u64,
    /// Total verified inodes in the filesystem.
    pub inos: u64,
    /// Root directory `nid`.
    pub root_nid: u16,
    /// Start block of metadata area.
    pub meta_blkaddr: u32,
    /// Start block of shared xattr area.
    pub xattr_blkaddr: u32,
    /// Compatible feature bitmask.
    pub feature_compat: u32,
    /// Verified superblock CRC32C checksum.
    pub checksum: u32,
    /// 128-bit volume UUID.
    pub uuid: [u8; 16],
    /// Count of regular file inodes.
    pub regular_files: u64,
    /// Count of directory inodes (including root).
    pub directories: u64,
    /// Count of symlink inodes.
    pub symlinks: u64,
    /// Count of overlayfs whiteout inodes (`S_IFCHR` with `rdev == 0`).
    pub whiteouts: u64,
    /// Count of directories carrying `trusted.overlay.opaque = "y"`.
    pub opaque_dirs: u64,
    /// Sum of `i_size` across all regular file inodes.
    pub total_file_bytes: u64,
}

impl ErofsSummary {
    /// Return the strongly typed [`ErofsBlockSize`] corresponding to [`Self::block_size`].
    pub const fn block_size_enum(&self) -> Option<ErofsBlockSize> {
        ErofsBlockSize::from_bytes(self.block_size)
    }
}

/// Directory entry metadata returned by [`list_erofs_dir`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErofsDirEntry {
    /// Entry filename.
    pub name: String,
    /// Target inode `nid`.
    pub nid: u64,
    /// EROFS `file_type` (`EROFS_FT_*`).
    pub file_type: u8,
}

/// Sanitize a raw tar entry path into normalized relative path components.
///
/// Rejects NUL bytes, leading `/` (absolute paths), `..` parent traversal segments,
/// component lengths above 255 bytes, and excessive total path length or depth.
pub fn sanitize_tar_path(raw: &str, limits: &ErofsBuildLimits) -> Result<Vec<String>, StoreError> {
    let slices = sanitize_tar_path_slices(raw, limits)?;
    Ok(slices.into_iter().map(str::to_owned).collect())
}

fn sanitize_tar_path_slices<'a>(
    raw: &'a str,
    limits: &ErofsBuildLimits,
) -> Result<Vec<&'a str>, StoreError> {
    if raw.len() > limits.max_path_bytes {
        return Err(StoreError::LimitExceeded {
            limit: "max_path_bytes",
            max: limits.max_path_bytes as u64,
            actual: raw.len() as u64,
        });
    }
    if raw.contains('\0') {
        return Err(StoreError::UnsafeTarPath {
            raw_path: raw.to_owned(),
            reason: "path contains NUL byte".to_owned(),
        });
    }
    if raw.starts_with('/') {
        return Err(StoreError::UnsafeTarPath {
            raw_path: raw.to_owned(),
            reason: "absolute paths are forbidden".to_owned(),
        });
    }

    let mut components = Vec::new();
    for segment in raw.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(StoreError::UnsafeTarPath {
                raw_path: raw.to_owned(),
                reason: "parent directory traversal ('..') is forbidden".to_owned(),
            });
        }
        if segment.len() > MAX_COMPONENT_LEN {
            return Err(StoreError::UnsafeTarPath {
                raw_path: raw.to_owned(),
                reason: format!("path component exceeds {MAX_COMPONENT_LEN} bytes"),
            });
        }
        components.push(segment);
        if components.len() > limits.max_path_depth {
            return Err(StoreError::LimitExceeded {
                limit: "max_path_depth",
                max: limits.max_path_depth as u64,
                actual: components.len() as u64,
            });
        }
    }

    Ok(components)
}

#[derive(Debug, Clone)]
struct Node {
    mode: u16,
    uid: u32,
    gid: u32,
    mtime: u64,
    kind: NodeKind,
}

#[derive(Debug, Clone)]
enum NodeKind {
    Dir {
        children: BTreeMap<String, usize>,
        whiteouts: BTreeSet<String>,
        opaque: bool,
        raw_blkaddr: u32,
        size: u64,
    },
    RegFile {
        raw_blkaddr: u32,
        size: u64,
    },
    Symlink {
        raw_blkaddr: u32,
        size: u64,
    },
    Device {
        rdev: u32,
    },
    Fifo,
}

impl Node {
    fn new_dir(mode_perm: u16, uid: u32, gid: u32) -> Self {
        Self {
            mode: S_IFDIR | (mode_perm & 0o7777),
            uid,
            gid,
            mtime: 0,
            kind: NodeKind::Dir {
                children: BTreeMap::new(),
                whiteouts: BTreeSet::new(),
                opaque: false,
                raw_blkaddr: 0,
                size: 0,
            },
        }
    }

    fn is_dir(&self) -> bool {
        matches!(self.kind, NodeKind::Dir { .. })
    }

    fn has_opaque_xattr(&self) -> bool {
        matches!(self.kind, NodeKind::Dir { opaque: true, .. })
    }

    fn size(&self) -> u64 {
        match &self.kind {
            NodeKind::Dir { size, .. }
            | NodeKind::RegFile { size, .. }
            | NodeKind::Symlink { size, .. } => *size,
            NodeKind::Device { .. } | NodeKind::Fifo => 0,
        }
    }

    fn file_type(&self) -> u8 {
        match self.mode & S_IFMT {
            S_IFREG => EROFS_FT_REG_FILE,
            S_IFDIR => EROFS_FT_DIR,
            S_IFCHR => EROFS_FT_CHRDEV,
            S_IFBLK => EROFS_FT_BLKDEV,
            S_IFIFO => EROFS_FT_FIFO,
            S_IFSOCK => EROFS_FT_SOCK,
            S_IFLNK => EROFS_FT_SYMLINK,
            _ => EROFS_FT_REG_FILE,
        }
    }

    fn needs_extended_inode(&self, nlink: u32) -> bool {
        self.size() > u64::from(u32::MAX)
            || self.uid > u32::from(u16::MAX)
            || self.gid > u32::from(u16::MAX)
            || nlink > u32::from(u16::MAX)
            || self.mtime != 0
    }

    fn metadata_slots(&self, nlink: u32) -> u64 {
        let base_slots = if self.needs_extended_inode(nlink) {
            2u64
        } else {
            1u64
        };
        let xattr_slots = if self.has_opaque_xattr() {
            (OPAQUE_XATTR_BYTES / EROFS_ISLOT_SIZE) as u64
        } else {
            0u64
        };
        base_slots + xattr_slots
    }
}

/// Bounded pass-through reader that stops decompression/parsing immediately once
/// cumulative decoded bytes exceed `max_bytes`.
pub(crate) struct BoundedStreamReader<R> {
    inner: R,
    bytes_read: u64,
    max_bytes: u64,
    limit_breached: Arc<AtomicU64>,
}

impl<R: Read> BoundedStreamReader<R> {
    pub(crate) fn new(inner: R, max_bytes: u64) -> (Self, Arc<AtomicU64>) {
        let limit_breached = Arc::new(AtomicU64::new(0));
        (
            Self {
                inner,
                bytes_read: 0,
                max_bytes,
                limit_breached: Arc::clone(&limit_breached),
            },
            limit_breached,
        )
    }
}

impl<R: Read> Read for BoundedStreamReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let remaining = self.max_bytes.saturating_sub(self.bytes_read);
        let max_read = if remaining == 0 {
            1
        } else {
            remaining.saturating_add(1).min(buf.len() as u64) as usize
        };
        let n = self.inner.read(&mut buf[..max_read])?;
        if n == 0 {
            return Ok(0);
        }
        self.bytes_read = self.bytes_read.saturating_add(n as u64);
        if self.bytes_read > self.max_bytes {
            self.limit_breached
                .store(self.bytes_read, Ordering::Release);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "decoded tar stream exceeded max_decoded_tar_bytes ({} > {})",
                    self.bytes_read, self.max_bytes
                ),
            ));
        }
        Ok(n)
    }
}

#[derive(Debug, Default, Clone)]
struct PaxOverrides {
    path: Option<Vec<u8>>,
    linkpath: Option<Vec<u8>>,
    size: Option<u64>,
    uid: Option<u32>,
    gid: Option<u32>,
}

fn parse_pax_records(data: &[u8], out: &mut PaxOverrides) -> Result<(), StoreError> {
    let mut cursor = 0usize;
    while cursor < data.len() {
        let rest = &data[cursor..];
        let Some(space_rel) = rest.iter().position(|&b| b == b' ') else {
            return Err(StoreError::Decompression {
                codec: "tar",
                detail: "malformed PAX extension record: missing length delimiter".to_owned(),
            });
        };
        let len_str =
            std::str::from_utf8(&rest[..space_rel]).map_err(|_| StoreError::Decompression {
                codec: "tar",
                detail: "malformed PAX extension record: non-UTF-8 length".to_owned(),
            })?;
        let rec_len: usize = len_str.parse().map_err(|_| StoreError::Decompression {
            codec: "tar",
            detail: format!("malformed PAX extension record length '{len_str}'"),
        })?;
        if rec_len <= space_rel + 1 || rec_len > rest.len() {
            return Err(StoreError::Decompression {
                codec: "tar",
                detail: format!(
                    "malformed PAX extension record length {rec_len} (remaining={})",
                    rest.len()
                ),
            });
        }
        let record = &rest[..rec_len];
        if record.last() != Some(&b'\n') {
            return Err(StoreError::Decompression {
                codec: "tar",
                detail: "malformed PAX extension record: missing trailing newline".to_owned(),
            });
        }
        let body = &record[space_rel + 1..rec_len - 1];
        let Some(eq_pos) = body.iter().position(|&b| b == b'=') else {
            return Err(StoreError::Decompression {
                codec: "tar",
                detail: "malformed PAX extension record: missing '='".to_owned(),
            });
        };
        let key = &body[..eq_pos];
        let val = &body[eq_pos + 1..];
        match key {
            b"path" => out.path = Some(val.to_vec()),
            b"linkpath" => out.linkpath = Some(val.to_vec()),
            b"size" => {
                if let Ok(s) = std::str::from_utf8(val)
                    && let Ok(parsed) = s.parse::<u64>()
                {
                    out.size = Some(parsed);
                }
            }
            b"uid" => {
                if let Ok(s) = std::str::from_utf8(val)
                    && let Ok(parsed) = s.parse::<u64>()
                {
                    out.uid = Some(u32::try_from(parsed).unwrap_or(0));
                }
            }
            b"gid" => {
                if let Ok(s) = std::str::from_utf8(val)
                    && let Ok(parsed) = s.parse::<u64>()
                {
                    out.gid = Some(u32::try_from(parsed).unwrap_or(0));
                }
            }
            _ => {}
        }
        cursor += rec_len;
    }
    Ok(())
}

/// Streaming single-pass EROFS v1 image writer.
///
/// Writes regular file and symlink payloads directly to block-aligned blocks of the
/// target [`File`] via a 256 KiB [`BufWriter`] as entries arrive, then resolves deferred
/// OCI whiteout markers against the complete same-layer tree and emits directory blocks,
/// inode metadata, and the CRC32C-verified superblock in [`Self::finish`].
pub struct ErofsStreamWriter {
    writer: BufWriter<File>,
    options: ErofsBuildOptions,
    nodes: Vec<Node>,
    next_blk: u32,
    entries_seen: u64,
    unpacked_bytes: u64,
    copy_buf: Vec<u8>,
}

impl ErofsStreamWriter {
    /// Initialize a new streaming writer backed by `file`.
    ///
    /// Truncates/rewinds `file` and reserves block 0 (`options.block_size.bytes()`) for the superblock.
    pub fn new(mut file: File, options: ErofsBuildOptions) -> Result<Self, StoreError> {
        let block_size = options.block_size.bytes();
        let block_size_u64 = options.block_size.bytes_u64();
        if block_size_u64 > options.limits.max_output_bytes {
            return Err(StoreError::LimitExceeded {
                limit: "max_output_bytes",
                max: options.limits.max_output_bytes,
                actual: block_size_u64,
            });
        }
        file.set_len(0)
            .map_err(|e| StoreError::io("failed to truncate EROFS output file", None, e))?;
        file.seek(SeekFrom::Start(0))
            .map_err(|e| StoreError::io("failed to seek EROFS output file", None, e))?;
        let mut writer = BufWriter::with_capacity(EROFS_WRITE_BUF_SIZE, file);
        writer
            .write_all(&ZERO_BLOCK[..block_size])
            .map_err(|e| StoreError::io("failed to reserve EROFS superblock", None, e))?;

        Ok(Self {
            writer,
            options,
            nodes: vec![Node::new_dir(0o755, 0, 0)],
            next_blk: 1,
            entries_seen: 0,
            unpacked_bytes: 0,
            copy_buf: vec![0u8; STREAM_COPY_BUF_SIZE],
        })
    }

    /// Stream every entry of a tar archive directly into block-aligned EROFS data blocks.
    ///
    /// Wraps `reader` in a [`BoundedStreamReader`] capped at
    /// [`ErofsBuildLimits::effective_decoded_tar_bytes`] and iterates raw tar headers
    /// so PAX/GNU extensions are validated against [`ErofsBuildLimits::max_extension_bytes`]
    /// before any extension buffer allocation occurs.
    pub fn ingest_tar_archive<R: Read>(&mut self, reader: R) -> Result<(), StoreError> {
        let max_decoded_tar = self.options.limits.effective_decoded_tar_bytes();
        let (bounded_reader, limit_breached) = BoundedStreamReader::new(reader, max_decoded_tar);
        let mut archive = tar::Archive::new(bounded_reader);

        let check_stream_limit = |breached: &AtomicU64| -> Result<(), StoreError> {
            let actual = breached.load(Ordering::Acquire);
            if actual > 0 {
                return Err(StoreError::LimitExceeded {
                    limit: "max_decoded_tar_bytes",
                    max: max_decoded_tar,
                    actual,
                });
            }
            Ok(())
        };

        let entries = archive
            .entries()
            .map_err(|e| {
                if let Err(limit_err) = check_stream_limit(&limit_breached) {
                    return limit_err;
                }
                StoreError::Decompression {
                    codec: "tar",
                    detail: e.to_string(),
                }
            })?
            .raw(true);

        let mut pending_gnu_longname: Option<Vec<u8>> = None;
        let mut pending_gnu_longlink: Option<Vec<u8>> = None;
        let mut pending_pax_local = PaxOverrides::default();
        let mut pax_global = PaxOverrides::default();
        let mut raw_headers_seen: u64 = 0;
        let max_raw_headers = self
            .options
            .limits
            .max_entries
            .saturating_mul(4)
            .saturating_add(16);

        for entry_res in entries {
            let mut entry = entry_res.map_err(|e| {
                if let Err(limit_err) = check_stream_limit(&limit_breached) {
                    return limit_err;
                }
                StoreError::Decompression {
                    codec: "tar",
                    detail: e.to_string(),
                }
            })?;
            check_stream_limit(&limit_breached)?;

            raw_headers_seen = raw_headers_seen.saturating_add(1);
            if raw_headers_seen > max_raw_headers {
                return Err(StoreError::LimitExceeded {
                    limit: "max_entries",
                    max: self.options.limits.max_entries,
                    actual: raw_headers_seen,
                });
            }

            let entry_type = entry.header().entry_type();
            if matches!(
                entry_type,
                tar::EntryType::XHeader
                    | tar::EntryType::XGlobalHeader
                    | tar::EntryType::GNULongName
                    | tar::EntryType::GNULongLink
            ) {
                let ext_size = entry.size();
                let max_ext = self.options.limits.max_extension_bytes as u64;
                if ext_size > max_ext {
                    return Err(StoreError::LimitExceeded {
                        limit: "max_extension_bytes",
                        max: max_ext,
                        actual: ext_size,
                    });
                }
                let mut ext_buf = Vec::with_capacity((ext_size as usize).min(4096));
                (&mut entry)
                    .take(max_ext.saturating_add(1))
                    .read_to_end(&mut ext_buf)
                    .map_err(|e| {
                        if let Err(limit_err) = check_stream_limit(&limit_breached) {
                            return limit_err;
                        }
                        StoreError::Decompression {
                            codec: "tar",
                            detail: format!("failed reading tar extension payload: {e}"),
                        }
                    })?;
                check_stream_limit(&limit_breached)?;
                if ext_buf.len() as u64 > max_ext {
                    return Err(StoreError::LimitExceeded {
                        limit: "max_extension_bytes",
                        max: max_ext,
                        actual: ext_buf.len() as u64,
                    });
                }

                match entry_type {
                    tar::EntryType::GNULongName => {
                        while ext_buf.last() == Some(&0) {
                            ext_buf.pop();
                        }
                        pending_gnu_longname = Some(ext_buf);
                    }
                    tar::EntryType::GNULongLink => {
                        while ext_buf.last() == Some(&0) {
                            ext_buf.pop();
                        }
                        pending_gnu_longlink = Some(ext_buf);
                    }
                    tar::EntryType::XHeader => {
                        parse_pax_records(&ext_buf, &mut pending_pax_local)?;
                    }
                    tar::EntryType::XGlobalHeader => {
                        parse_pax_records(&ext_buf, &mut pax_global)?;
                    }
                    _ => {}
                }
                continue;
            }

            let gnu_longname = pending_gnu_longname.take();
            let gnu_longlink = pending_gnu_longlink.take();
            let pax_local = std::mem::take(&mut pending_pax_local);

            let mode_perm = (entry.header().mode().unwrap_or(0o644) & 0o7777) as u16;
            let uid = pax_local
                .uid
                .or(pax_global.uid)
                .unwrap_or_else(|| u32::try_from(entry.header().uid().unwrap_or(0)).unwrap_or(0));
            let gid = pax_local
                .gid
                .or(pax_global.gid)
                .unwrap_or_else(|| u32::try_from(entry.header().gid().unwrap_or(0)).unwrap_or(0));
            let pax_size = pax_local.size.or(pax_global.size);

            let raw_path_bytes: std::borrow::Cow<'_, [u8]> = if let Some(p) = pax_local.path {
                std::borrow::Cow::Owned(p)
            } else if let Some(p) = gnu_longname {
                std::borrow::Cow::Owned(p)
            } else if let Some(p) = pax_global.path.clone() {
                std::borrow::Cow::Owned(p)
            } else {
                entry.header().path_bytes()
            };

            let raw_path_owned = String::from_utf8(raw_path_bytes.into_owned()).map_err(|e| {
                StoreError::UnsafeTarPath {
                    raw_path: String::from_utf8_lossy(e.as_bytes()).into_owned(),
                    reason: "path is not valid UTF-8".to_owned(),
                }
            })?;

            let (parent_id, name, is_root) = {
                let components = sanitize_tar_path_slices(&raw_path_owned, &self.options.limits)?;

                self.entries_seen = self.entries_seen.saturating_add(1);
                if self.entries_seen > self.options.limits.max_entries {
                    return Err(StoreError::LimitExceeded {
                        limit: "max_entries",
                        max: self.options.limits.max_entries,
                        actual: self.entries_seen,
                    });
                }

                if components.is_empty() {
                    (0usize, String::new(), true)
                } else {
                    let (pid, leaf) = self.ensure_parent_dirs_slices(&components)?;
                    (pid, leaf.to_owned(), false)
                }
            };

            if is_root {
                if entry_type.is_dir()
                    && let Some(root) = self.nodes.first_mut()
                {
                    root.mode = S_IFDIR | mode_perm;
                    root.uid = uid;
                    root.gid = gid;
                }
                continue;
            }

            if self.options.whiteout_mode == WhiteoutMode::OverlayFs {
                if name == ".wh..wh..opq" {
                    if let NodeKind::Dir { opaque, .. } = &mut self.nodes[parent_id].kind {
                        *opaque = true;
                    }
                    continue;
                }
                if let Some(target_name) = name.strip_prefix(".wh.")
                    && !target_name.is_empty()
                    && target_name != "."
                    && target_name != ".."
                {
                    // Record OCI whiteout markers separately and resolve them against the
                    // complete same-layer tree in `finish()`, so a `.wh.<name>` appearing
                    // after a same-layer replacement never erases the same-layer entry.
                    if let NodeKind::Dir { whiteouts, .. } = &mut self.nodes[parent_id].kind {
                        whiteouts.insert(target_name.to_owned());
                    }
                    continue;
                }
            }

            let resolve_link_bytes = || -> Option<Vec<u8>> {
                if let Some(l) = pax_local.linkpath.clone() {
                    Some(l)
                } else if let Some(l) = gnu_longlink.clone() {
                    Some(l)
                } else if let Some(l) = pax_global.linkpath.clone() {
                    Some(l)
                } else {
                    entry.header().link_name_bytes().map(|c| c.into_owned())
                }
            };

            match entry_type {
                tar::EntryType::Directory => {
                    let existing = self.lookup_child(parent_id, &name);
                    if let Some(existing_id) = existing
                        && self.nodes[existing_id].is_dir()
                    {
                        self.nodes[existing_id].mode = S_IFDIR | mode_perm;
                        self.nodes[existing_id].uid = uid;
                        self.nodes[existing_id].gid = gid;
                    } else {
                        let dir_id = self.push_node(Node::new_dir(mode_perm, uid, gid))?;
                        self.insert_child(parent_id, name, dir_id)?;
                    }
                }
                tar::EntryType::Regular | tar::EntryType::Continuous => {
                    let raw_size = entry.size();
                    if let Some(ps) = pax_size {
                        if ps > self.options.limits.max_file_bytes {
                            return Err(StoreError::LimitExceeded {
                                limit: "max_file_bytes",
                                max: self.options.limits.max_file_bytes,
                                actual: ps,
                            });
                        }
                        if ps != raw_size {
                            return Err(StoreError::Decompression {
                                codec: "tar",
                                detail: format!(
                                    "PAX size ({ps}) disagrees with raw tar header size ({raw_size}) for '{raw_path_owned}'"
                                ),
                            });
                        }
                    }
                    let declared_size = raw_size;
                    if declared_size > self.options.limits.max_file_bytes {
                        return Err(StoreError::LimitExceeded {
                            limit: "max_file_bytes",
                            max: self.options.limits.max_file_bytes,
                            actual: declared_size,
                        });
                    }
                    let (raw_blkaddr, actual_size) =
                        match self.stream_payload_blocks(&mut entry, declared_size) {
                            Ok(res) => res,
                            Err(err) => {
                                check_stream_limit(&limit_breached)?;
                                return Err(err);
                            }
                        };
                    let node_id = self.push_node(Node {
                        mode: S_IFREG | mode_perm,
                        uid,
                        gid,
                        mtime: 0,
                        kind: NodeKind::RegFile {
                            raw_blkaddr,
                            size: actual_size,
                        },
                    })?;
                    self.insert_child(parent_id, name, node_id)?;
                }
                tar::EntryType::Symlink => {
                    let target_bytes =
                        resolve_link_bytes().ok_or_else(|| StoreError::UnsafeTarPath {
                            raw_path: raw_path_owned.clone(),
                            reason: "symlink entry missing target".to_owned(),
                        })?;
                    if target_bytes.len() > self.options.limits.max_symlink_bytes {
                        return Err(StoreError::LimitExceeded {
                            limit: "max_symlink_bytes",
                            max: self.options.limits.max_symlink_bytes as u64,
                            actual: target_bytes.len() as u64,
                        });
                    }
                    if target_bytes.contains(&0) {
                        return Err(StoreError::UnsafeTarPath {
                            raw_path: raw_path_owned.clone(),
                            reason: "symlink target contains NUL byte".to_owned(),
                        });
                    }
                    let (raw_blkaddr, size) = self.write_slice_blocks(&target_bytes)?;
                    let node_id = self.push_node(Node {
                        mode: S_IFLNK | 0o777,
                        uid,
                        gid,
                        mtime: 0,
                        kind: NodeKind::Symlink { raw_blkaddr, size },
                    })?;
                    self.insert_child(parent_id, name, node_id)?;
                }
                tar::EntryType::Link => {
                    let link_bytes =
                        resolve_link_bytes().ok_or_else(|| StoreError::UnsafeTarPath {
                            raw_path: raw_path_owned.clone(),
                            reason: "hardlink entry missing target".to_owned(),
                        })?;
                    let link_str =
                        String::from_utf8(link_bytes).map_err(|e| StoreError::UnsafeTarPath {
                            raw_path: String::from_utf8_lossy(e.as_bytes()).into_owned(),
                            reason: "hardlink target is not valid UTF-8".to_owned(),
                        })?;
                    let target_components =
                        sanitize_tar_path_slices(&link_str, &self.options.limits)?;
                    let target_id =
                        self.resolve_path_slices(&target_components)
                            .ok_or_else(|| StoreError::UnsafeTarPath {
                                raw_path: raw_path_owned.clone(),
                                reason: format!(
                                    "hardlink target '{link_str}' does not exist in layer"
                                ),
                            })?;
                    if self.nodes[target_id].is_dir() {
                        return Err(StoreError::UnsafeTarPath {
                            raw_path: raw_path_owned.clone(),
                            reason: "hardlinks to directories are forbidden".to_owned(),
                        });
                    }
                    self.insert_child(parent_id, name, target_id)?;
                }
                tar::EntryType::Char | tar::EntryType::Block => {
                    let major = entry.header().device_major().ok().flatten().unwrap_or(0);
                    let minor = entry.header().device_minor().ok().flatten().unwrap_or(0);
                    let rdev = encode_linux_dev(major, minor);
                    let ifmt = if entry_type == tar::EntryType::Char {
                        S_IFCHR
                    } else {
                        S_IFBLK
                    };
                    let node_id = self.push_node(Node {
                        mode: ifmt | mode_perm,
                        uid,
                        gid,
                        mtime: 0,
                        kind: NodeKind::Device { rdev },
                    })?;
                    self.insert_child(parent_id, name, node_id)?;
                }
                tar::EntryType::Fifo => {
                    let node_id = self.push_node(Node {
                        mode: S_IFIFO | mode_perm,
                        uid,
                        gid,
                        mtime: 0,
                        kind: NodeKind::Fifo,
                    })?;
                    self.insert_child(parent_id, name, node_id)?;
                }
                _ => {
                    // Ignore unknown/vendor extension tar entry types safely.
                }
            }
        }

        check_stream_limit(&limit_breached)?;
        Ok(())
    }

    /// Resolve recorded OCI `.wh.<name>` markers against the complete same-layer tree.
    ///
    /// - If `<name>` exists in the same layer as a directory, mark it opaque
    ///   (`trusted.overlay.opaque = "y"`) so lower-layer contents are hidden while all
    ///   same-layer entries under `<name>` are preserved.
    /// - If `<name>` exists in the same layer as a non-directory entry (file, symlink,
    ///   device, fifo), the same-layer entry automatically shadows any lower-layer entry
    ///   in OverlayFS and is preserved intact.
    /// - Only when `<name>` has no same-layer entry do we emit a 0/0 character device
    ///   whiteout node.
    fn resolve_whiteouts(&mut self) -> Result<(), StoreError> {
        let initial_len = self.nodes.len();
        for dir_id in 0..initial_len {
            let pending = match &mut self.nodes[dir_id].kind {
                NodeKind::Dir { whiteouts, .. } if !whiteouts.is_empty() => {
                    std::mem::take(whiteouts)
                }
                _ => continue,
            };
            for target_name in pending {
                if let Some(existing_id) = self.lookup_child(dir_id, &target_name) {
                    if let NodeKind::Dir { opaque, .. } = &mut self.nodes[existing_id].kind {
                        *opaque = true;
                    }
                    continue;
                }
                let wh_id = self.push_node(Node {
                    mode: S_IFCHR,
                    uid: 0,
                    gid: 0,
                    mtime: 0,
                    kind: NodeKind::Device { rdev: 0 },
                })?;
                self.insert_child(dir_id, target_name, wh_id)?;
            }
        }
        Ok(())
    }

    /// Finalize the EROFS image by resolving whiteouts, writing directory blocks, inode
    /// metadata blocks, and the CRC32C-protected superblock at byte offset 1024.
    ///
    /// `uuid_seed` is hashed into the deterministic 128-bit superblock UUID (if
    /// `options.deterministic_uuid_seed` was not explicitly set).
    pub fn finish(mut self, uuid_seed: &[u8]) -> Result<(File, ErofsBuildReport), StoreError> {
        // Resolve deferred OCI whiteouts against the complete same-layer tree before layout.
        self.resolve_whiteouts()?;

        let seed = self
            .options
            .deterministic_uuid_seed
            .as_deref()
            .unwrap_or(uuid_seed);
        let uuid = derive_erofs_uuid(seed);

        // 1. Collect all reachable nodes in deterministic tree order & compute nlinks
        //    using flat O(1) arrays indexed directly by `node_id`.
        let node_count = self.nodes.len();
        let mut order: Vec<usize> = Vec::with_capacity(node_count);
        let mut visited: Vec<bool> = vec![false; node_count];
        let mut nlinks: Vec<u32> = vec![0; node_count];
        let mut parents: Vec<usize> = vec![0; node_count];
        self.collect_reachable(0, &mut order, &mut visited, &mut nlinks, &mut parents);

        let block_size = self.options.block_size.bytes();
        let blkszbits = self.options.block_size.blkszbits();

        // 2. Assign deterministic EROFS inode slot numbers (`nid >= 1`, starting at slot 1
        //    so slot 0 is reserved zero padding and no inode ever has `nid == 0`).
        //    Also ensure no inode + inline xattr straddles a block boundary.
        let slots_per_block = (block_size / EROFS_ISLOT_SIZE) as u64;
        let mut nids: Vec<u64> = vec![0; node_count];
        let mut next_slot: u64 = 1;
        for &node_id in &order {
            let nlink = nlinks[node_id];
            let slots_needed = self.nodes[node_id].metadata_slots(nlink);
            let slot_in_block = next_slot % slots_per_block;
            if slot_in_block + slots_needed > slots_per_block {
                next_slot += slots_per_block - slot_in_block;
            }
            nids[node_id] = next_slot;
            next_slot += slots_needed;
        }

        let root_nid = u16::try_from(nids[0])
            .map_err(|_| StoreError::invalid_erofs(None, "root_nid exceeded u16 range"))?;

        // 3. Write all directory blocks starting at `self.next_blk` without cloning
        //    child BTreeMaps or re-sorting already byte-sorted entries.
        let mut dir_updates: Vec<(usize, u32, u64)> = Vec::new();
        let mut dir_block_buf = [0u8; EROFS_BLOCK_SIZE_16K];
        let max_output_bytes = self.options.limits.max_output_bytes;
        {
            let nodes = &self.nodes;
            let mut entries: Vec<(&str, u64, u8)> = Vec::new();
            for &node_id in &order {
                let NodeKind::Dir { children, .. } = &nodes[node_id].kind else {
                    continue;
                };

                let self_nid = nids[node_id];
                let parent_nid = nids[parents[node_id]];

                entries.clear();
                entries.reserve(children.len() + 2);
                let mut emitted_dot = false;
                let mut emitted_dotdot = false;
                for (name, &child_id) in children {
                    if !emitted_dot && name.as_bytes() > b"." {
                        entries.push((".", self_nid, EROFS_FT_DIR));
                        emitted_dot = true;
                    }
                    if !emitted_dotdot && name.as_bytes() > b".." {
                        entries.push(("..", parent_nid, EROFS_FT_DIR));
                        emitted_dotdot = true;
                    }
                    entries.push((name.as_str(), nids[child_id], nodes[child_id].file_type()));
                }
                if !emitted_dot {
                    entries.push((".", self_nid, EROFS_FT_DIR));
                }
                if !emitted_dotdot {
                    entries.push(("..", parent_nid, EROFS_FT_DIR));
                }

                let dir_start_blk = self.next_blk;
                let dir_size = write_directory_blocks_buffered(
                    &mut self.writer,
                    &mut self.next_blk,
                    self.options.block_size,
                    max_output_bytes,
                    &entries,
                    &mut dir_block_buf,
                )?;
                dir_updates.push((node_id, dir_start_blk, dir_size));
            }
        }
        for (node_id, dir_start_blk, dir_size) in dir_updates {
            if let NodeKind::Dir {
                raw_blkaddr, size, ..
            } = &mut self.nodes[node_id].kind
            {
                *raw_blkaddr = dir_start_blk;
                *size = dir_size;
            }
        }

        // 4. Stream the inode metadata area one block at a time into `self.writer`
        //    starting at `meta_blkaddr = self.next_blk` (O(1) memory, zero giant Vec alloc).
        let meta_blkaddr = self.next_blk;
        let total_meta_bytes = (next_slot as usize) * EROFS_ISLOT_SIZE;
        let meta_blocks = total_meta_bytes.div_ceil(block_size);
        let meta_blocks_u32 = u32::try_from(meta_blocks)
            .map_err(|_| StoreError::invalid_erofs(None, "metadata block count overflowed u32"))?;
        self.check_additional_blocks(meta_blocks_u32)?;
        let mut meta_block_buf = [0u8; EROFS_BLOCK_SIZE_16K];
        let mut current_meta_block = 0usize;

        for &node_id in &order {
            let nid = nids[node_id];
            let byte_off = (nid as usize) * EROFS_ISLOT_SIZE;
            let target_block = byte_off / block_size;
            while current_meta_block < target_block {
                self.writer
                    .write_all(&meta_block_buf[..block_size])
                    .map_err(|e| {
                        StoreError::io("failed to write EROFS metadata blocks", None, e)
                    })?;
                meta_block_buf[..block_size].fill(0);
                current_meta_block += 1;
            }
            let off_in_block = byte_off % block_size;
            encode_inode(
                &self.nodes[node_id],
                nid,
                nlinks[node_id],
                &mut meta_block_buf[off_in_block..block_size],
            )?;
        }
        while current_meta_block < meta_blocks {
            self.writer
                .write_all(&meta_block_buf[..block_size])
                .map_err(|e| StoreError::io("failed to write EROFS metadata blocks", None, e))?;
            meta_block_buf[..block_size].fill(0);
            current_meta_block += 1;
        }
        self.advance_blocks(meta_blocks_u32)?;

        let total_blocks = self.next_blk;
        let inos = order.len() as u64;

        // 5. Build and write the 128-byte superblock at offset 1024 of block 0, with CRC32C.
        let mut block0_storage = [0u8; EROFS_BLOCK_SIZE_16K];
        let block0 = &mut block0_storage[..block_size];
        let sb = &mut block0[EROFS_SUPER_OFFSET..EROFS_SUPER_OFFSET + EROFS_SUPER_SIZE];
        sb[0..4].copy_from_slice(&EROFS_SUPER_MAGIC_V1.to_le_bytes());
        // checksum at 4..8 stays 0 while computing CRC32C
        sb[8..12].copy_from_slice(&EROFS_FEATURE_COMPAT_SB_CHKSUM.to_le_bytes());
        sb[12] = blkszbits;
        sb[13] = 0; // sb_extslots
        sb[14..16].copy_from_slice(&root_nid.to_le_bytes());
        sb[16..24].copy_from_slice(&inos.to_le_bytes());
        sb[24..32].copy_from_slice(&0u64.to_le_bytes()); // build_time (fixed epoch 0)
        sb[32..36].copy_from_slice(&0u32.to_le_bytes()); // build_time_nsec
        sb[36..40].copy_from_slice(&total_blocks.to_le_bytes());
        sb[40..44].copy_from_slice(&meta_blkaddr.to_le_bytes());
        sb[44..48].copy_from_slice(&0u32.to_le_bytes()); // xattr_blkaddr (inline xattrs only)
        sb[48..64].copy_from_slice(&uuid);
        let vol_bytes = self.options.volume_name.as_bytes();
        let copy_len = vol_bytes.len().min(16);
        sb[64..64 + copy_len].copy_from_slice(&vol_bytes[..copy_len]);
        // feature_incompat (80..84), u1, extra_devices, devt_slotoff, dirblkbits=0, etc. stay 0.

        let checksum = erofs_crc32c(0xFFFF_FFFF, &block0[EROFS_SUPER_OFFSET..block_size]);
        block0[EROFS_SUPER_OFFSET + 4..EROFS_SUPER_OFFSET + 8]
            .copy_from_slice(&checksum.to_le_bytes());

        let mut file = self.writer.into_inner().map_err(|e| {
            StoreError::io("failed to flush EROFS image buffer", None, e.into_error())
        })?;
        file.seek(SeekFrom::Start(0))
            .map_err(|e| StoreError::io("failed to seek to EROFS block 0", None, e))?;
        file.write_all(block0)
            .map_err(|e| StoreError::io("failed to write EROFS superblock", None, e))?;
        file.flush()
            .map_err(|e| StoreError::io("failed to flush EROFS image", None, e))?;

        let report = ErofsBuildReport {
            block_size: self.options.block_size,
            blocks: total_blocks,
            image_bytes: u64::from(total_blocks) * (block_size as u64),
            unpacked_bytes: self.unpacked_bytes,
            inos,
            root_nid,
            meta_blkaddr,
            checksum,
            uuid,
        };
        Ok((file, report))
    }

    fn push_node(&mut self, node: Node) -> Result<usize, StoreError> {
        // Root directory occupies index 0; every pushed node is a generated non-root inode
        // (including implicit parent directories and resolved whiteouts) budgeted against `max_entries`.
        let next_generated = self.nodes.len() as u64;
        if next_generated > self.options.limits.max_entries {
            return Err(StoreError::LimitExceeded {
                limit: "max_entries",
                max: self.options.limits.max_entries,
                actual: next_generated,
            });
        }
        let id = self.nodes.len();
        self.nodes.push(node);
        Ok(id)
    }

    fn lookup_child(&self, parent_id: usize, name: &str) -> Option<usize> {
        match &self.nodes[parent_id].kind {
            NodeKind::Dir { children, .. } => children.get(name).copied(),
            _ => None,
        }
    }

    fn insert_child(
        &mut self,
        parent_id: usize,
        name: String,
        child_id: usize,
    ) -> Result<(), StoreError> {
        match &mut self.nodes[parent_id].kind {
            NodeKind::Dir { children, .. } => {
                children.insert(name, child_id);
                Ok(())
            }
            _ => Err(StoreError::invalid_erofs(
                None,
                "attempted to insert child into non-directory node",
            )),
        }
    }

    fn ensure_parent_dirs_slices<'a>(
        &mut self,
        components: &[&'a str],
    ) -> Result<(usize, &'a str), StoreError> {
        let mut current = 0usize;
        let (&last, parents) = components
            .split_last()
            .ok_or_else(|| StoreError::invalid_erofs(None, "empty path components"))?;

        for &segment in parents {
            let next_id = if let Some(existing) = self.lookup_child(current, segment) {
                if self.nodes[existing].is_dir() {
                    existing
                } else {
                    let dir_id = self.push_node(Node::new_dir(0o755, 0, 0))?;
                    self.insert_child(current, segment.to_owned(), dir_id)?;
                    dir_id
                }
            } else {
                let dir_id = self.push_node(Node::new_dir(0o755, 0, 0))?;
                self.insert_child(current, segment.to_owned(), dir_id)?;
                dir_id
            };
            current = next_id;
        }

        Ok((current, last))
    }

    fn resolve_path_slices(&self, components: &[&str]) -> Option<usize> {
        let mut current = 0usize;
        for &segment in components {
            current = self.lookup_child(current, segment)?;
        }
        Some(current)
    }

    fn stream_payload_blocks<R: Read>(
        &mut self,
        reader: &mut R,
        declared_size: u64,
    ) -> Result<(u32, u64), StoreError> {
        if declared_size == 0 {
            return Ok((0, 0));
        }

        let block_size = self.options.block_size.bytes();
        let block_size_u64 = self.options.block_size.bytes_u64();
        let declared_blocks = u32::try_from(declared_size.div_ceil(block_size_u64))
            .map_err(|_| StoreError::invalid_erofs(None, "file block count overflowed u32"))?;
        self.check_additional_blocks(declared_blocks)?;

        let start_blk = self.next_blk;
        let mut written: u64 = 0;

        loop {
            let n = reader
                .read(&mut self.copy_buf)
                .map_err(|e| StoreError::io("failed reading tar file payload", None, e))?;
            if n == 0 {
                break;
            }
            written = written.saturating_add(n as u64);
            if written > self.options.limits.max_file_bytes {
                return Err(StoreError::LimitExceeded {
                    limit: "max_file_bytes",
                    max: self.options.limits.max_file_bytes,
                    actual: written,
                });
            }
            self.unpacked_bytes = self.unpacked_bytes.saturating_add(n as u64);
            if self.unpacked_bytes > self.options.limits.max_total_unpacked_bytes {
                return Err(StoreError::LimitExceeded {
                    limit: "max_total_unpacked_bytes",
                    max: self.options.limits.max_total_unpacked_bytes,
                    actual: self.unpacked_bytes,
                });
            }
            let running_blocks = u32::try_from(written.div_ceil(block_size_u64))
                .map_err(|_| StoreError::invalid_erofs(None, "file block count overflowed u32"))?;
            self.check_additional_blocks(running_blocks)?;
            self.writer
                .write_all(&self.copy_buf[..n])
                .map_err(|e| StoreError::io("failed writing EROFS file data block", None, e))?;
        }

        if written == 0 {
            return Ok((0, 0));
        }

        let rem = (written as usize) % block_size;
        if rem != 0 {
            let pad = block_size - rem;
            self.writer
                .write_all(&ZERO_BLOCK[..pad])
                .map_err(|e| StoreError::io("failed padding EROFS data block", None, e))?;
        }

        let blocks = written.div_ceil(block_size_u64);
        self.advance_blocks(
            u32::try_from(blocks)
                .map_err(|_| StoreError::invalid_erofs(None, "file block count overflowed u32"))?,
        )?;

        Ok((start_blk, written))
    }

    fn write_slice_blocks(&mut self, bytes: &[u8]) -> Result<(u32, u64), StoreError> {
        let len = bytes.len() as u64;
        if len == 0 {
            return Ok((0, 0));
        }
        self.unpacked_bytes = self.unpacked_bytes.saturating_add(len);
        if self.unpacked_bytes > self.options.limits.max_total_unpacked_bytes {
            return Err(StoreError::LimitExceeded {
                limit: "max_total_unpacked_bytes",
                max: self.options.limits.max_total_unpacked_bytes,
                actual: self.unpacked_bytes,
            });
        }
        let block_size = self.options.block_size.bytes();
        let blocks = u32::try_from(bytes.len().div_ceil(block_size))
            .map_err(|_| StoreError::invalid_erofs(None, "payload block count overflowed u32"))?;
        self.check_additional_blocks(blocks)?;

        let start_blk = self.next_blk;
        self.writer
            .write_all(bytes)
            .map_err(|e| StoreError::io("failed writing EROFS payload block", None, e))?;
        let rem = bytes.len() % block_size;
        if rem != 0 {
            self.writer
                .write_all(&ZERO_BLOCK[..block_size - rem])
                .map_err(|e| StoreError::io("failed padding EROFS payload block", None, e))?;
        }
        self.advance_blocks(blocks)?;
        Ok((start_blk, len))
    }

    fn check_additional_blocks(&self, count: u32) -> Result<(), StoreError> {
        let next_total_blocks = self.next_blk.checked_add(count).ok_or_else(|| {
            StoreError::invalid_erofs(None, "EROFS total block count overflowed u32")
        })?;
        let total_output_bytes =
            u64::from(next_total_blocks).saturating_mul(self.options.block_size.bytes_u64());
        if total_output_bytes > self.options.limits.max_output_bytes {
            return Err(StoreError::LimitExceeded {
                limit: "max_output_bytes",
                max: self.options.limits.max_output_bytes,
                actual: total_output_bytes,
            });
        }
        Ok(())
    }

    fn advance_blocks(&mut self, count: u32) -> Result<(), StoreError> {
        self.check_additional_blocks(count)?;
        self.next_blk = self.next_blk.checked_add(count).ok_or_else(|| {
            StoreError::invalid_erofs(None, "EROFS total block count overflowed u32")
        })?;
        Ok(())
    }

    fn collect_reachable(
        &self,
        node_id: usize,
        order: &mut Vec<usize>,
        visited: &mut [bool],
        nlinks: &mut [u32],
        parents: &mut [usize],
    ) {
        if visited[node_id] {
            // Hardlink to an already-visited non-directory node: just bump nlink.
            nlinks[node_id] = nlinks[node_id].saturating_add(1);
            return;
        }
        visited[node_id] = true;
        order.push(node_id);

        match &self.nodes[node_id].kind {
            NodeKind::Dir { children, .. } => {
                // POSIX directory link count = 2 ("." + parent ref) + direct subdirectories.
                let mut subdir_count = 0u32;
                for &child_id in children.values() {
                    if self.nodes[child_id].is_dir() {
                        subdir_count = subdir_count.saturating_add(1);
                    }
                }
                nlinks[node_id] = 2u32.saturating_add(subdir_count);

                for &child_id in children.values() {
                    if self.nodes[child_id].is_dir() {
                        parents[child_id] = node_id;
                    }
                    self.collect_reachable(child_id, order, visited, nlinks, parents);
                }
            }
            _ => {
                nlinks[node_id] = nlinks[node_id].saturating_add(1);
            }
        }
    }
}

fn write_directory_blocks_buffered<W: Write>(
    writer: &mut W,
    next_blk: &mut u32,
    erofs_block_size: ErofsBlockSize,
    max_output_bytes: u64,
    entries: &[(&str, u64, u8)],
    block_storage: &mut [u8; EROFS_BLOCK_SIZE_16K],
) -> Result<u64, StoreError> {
    let block_size = erofs_block_size.bytes();
    let block_size_u64 = erofs_block_size.bytes_u64();
    let mut start = 0usize;
    let mut num_blocks = 0usize;
    let mut last_used = 0usize;

    while start < entries.len() {
        let mut end = start;
        let mut used = 0usize;
        while end < entries.len() {
            let entry_cost = EROFS_DIRENT_SIZE + entries[end].0.len();
            if used + entry_cost > block_size {
                break;
            }
            used += entry_cost;
            end += 1;
        }
        if end == start {
            return Err(StoreError::invalid_erofs(
                None,
                format!(
                    "single directory entry exceeded {} block size",
                    erofs_block_size.human_label()
                ),
            ));
        }

        let next_total_blocks = next_blk.checked_add(1).ok_or_else(|| {
            StoreError::invalid_erofs(None, "EROFS total block count overflowed u32")
        })?;
        let projected_bytes = u64::from(next_total_blocks).saturating_mul(block_size_u64);
        if projected_bytes > max_output_bytes {
            return Err(StoreError::LimitExceeded {
                limit: "max_output_bytes",
                max: max_output_bytes,
                actual: projected_bytes,
            });
        }

        let chunk = &entries[start..end];
        let block = &mut block_storage[..block_size];
        let mut nameoff = chunk.len() * EROFS_DIRENT_SIZE;
        for (idx, (name, nid, file_type)) in chunk.iter().enumerate() {
            let off = idx * EROFS_DIRENT_SIZE;
            block[off..off + 8].copy_from_slice(&nid.to_le_bytes());
            block[off + 8..off + 10].copy_from_slice(&(nameoff as u16).to_le_bytes());
            block[off + 10] = *file_type;
            block[off + 11] = 0;

            let name_bytes = name.as_bytes();
            block[nameoff..nameoff + name_bytes.len()].copy_from_slice(name_bytes);
            nameoff += name_bytes.len();
        }
        if nameoff < block_size {
            block[nameoff..block_size].fill(0);
        }
        last_used = nameoff;
        writer
            .write_all(block)
            .map_err(|e| StoreError::io("failed writing EROFS directory block", None, e))?;
        *next_blk = next_total_blocks;
        num_blocks += 1;
        start = end;
    }

    let total_size = if num_blocks == 0 {
        0
    } else {
        ((num_blocks - 1) * block_size + last_used) as u64
    };
    Ok(total_size)
}

/// In-memory filesystem tree builder for constructing deterministic 4 KiB / 16 KiB-aligned
/// EROFS images directly without an intermediate tar archive.
#[derive(Debug, Default, Clone)]
pub struct ErofsTreeBuilder {
    entries: BTreeMap<String, TreeEntry>,
}

#[derive(Debug, Clone)]
enum TreeEntry {
    Dir {
        mode: u16,
        uid: u32,
        gid: u32,
        opaque: bool,
    },
    File {
        data: Vec<u8>,
        mode: u16,
        uid: u32,
        gid: u32,
    },
    Symlink {
        target: String,
        uid: u32,
        gid: u32,
    },
    Whiteout,
}

impl ErofsTreeBuilder {
    /// Create a new empty tree builder (root directory `/` is implicit).
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a directory entry with POSIX permission bits and ownership.
    pub fn add_dir(
        &mut self,
        path: &str,
        mode: u16,
        uid: u32,
        gid: u32,
    ) -> Result<&mut Self, StoreError> {
        let key = normalize_tree_key(path)?;
        self.entries.insert(
            key,
            TreeEntry::Dir {
                mode: mode & 0o7777,
                uid,
                gid,
                opaque: false,
            },
        );
        Ok(self)
    }

    /// Mark an existing or new directory as an overlayfs opaque directory
    /// (`trusted.overlay.opaque = "y"`).
    pub fn mark_opaque_dir(&mut self, path: &str) -> Result<&mut Self, StoreError> {
        let key = normalize_tree_key(path)?;
        match self.entries.get_mut(&key) {
            Some(TreeEntry::Dir { opaque, .. }) => {
                *opaque = true;
            }
            _ => {
                self.entries.insert(
                    key,
                    TreeEntry::Dir {
                        mode: 0o755,
                        uid: 0,
                        gid: 0,
                        opaque: true,
                    },
                );
            }
        }
        Ok(self)
    }

    /// Add a regular file entry.
    pub fn add_file(
        &mut self,
        path: &str,
        data: Vec<u8>,
        mode: u16,
        uid: u32,
        gid: u32,
    ) -> Result<&mut Self, StoreError> {
        let key = normalize_tree_key(path)?;
        if key.is_empty() {
            return Err(StoreError::UnsafeTarPath {
                raw_path: path.to_owned(),
                reason: "cannot add regular file at root path".to_owned(),
            });
        }
        self.entries.insert(
            key,
            TreeEntry::File {
                data,
                mode: mode & 0o7777,
                uid,
                gid,
            },
        );
        Ok(self)
    }

    /// Add a symbolic link entry.
    pub fn add_symlink(
        &mut self,
        path: &str,
        target: impl Into<String>,
        uid: u32,
        gid: u32,
    ) -> Result<&mut Self, StoreError> {
        let key = normalize_tree_key(path)?;
        let target = target.into();
        if key.is_empty() {
            return Err(StoreError::UnsafeTarPath {
                raw_path: path.to_owned(),
                reason: "cannot add symlink at root path".to_owned(),
            });
        }
        if target.contains('\0') {
            return Err(StoreError::UnsafeTarPath {
                raw_path: path.to_owned(),
                reason: "symlink target contains NUL byte".to_owned(),
            });
        }
        self.entries
            .insert(key, TreeEntry::Symlink { target, uid, gid });
        Ok(self)
    }

    /// Add an overlayfs whiteout (`S_IFCHR`, `rdev = 0`) at `path`.
    pub fn add_whiteout(&mut self, path: &str) -> Result<&mut Self, StoreError> {
        let key = normalize_tree_key(path)?;
        if key.is_empty() {
            return Err(StoreError::UnsafeTarPath {
                raw_path: path.to_owned(),
                reason: "cannot add whiteout at root path".to_owned(),
            });
        }
        self.entries.insert(key, TreeEntry::Whiteout);
        Ok(self)
    }

    /// Materialize the tree as a deterministic EROFS image at `output_path` using the block
    /// size configured in `options` (`4 KiB` or `16 KiB`).
    pub fn write_to_path(
        &self,
        output_path: &Path,
        options: &ErofsBuildOptions,
    ) -> Result<ErofsBuildReport, StoreError> {
        let file = File::options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(output_path)
            .map_err(|e| {
                StoreError::io(
                    "failed to open EROFS output file",
                    Some(output_path.to_path_buf()),
                    e,
                )
            })?;
        let mut writer = ErofsStreamWriter::new(file, options.clone())?;

        // Emit entries in BTreeMap sorted order for 100% insertion-order-independent determinism.
        let mut seed_hasher = Sha256::new();
        for (path, entry) in &self.entries {
            writer.entries_seen = writer.entries_seen.saturating_add(1);
            if writer.entries_seen > writer.options.limits.max_entries {
                return Err(StoreError::LimitExceeded {
                    limit: "max_entries",
                    max: writer.options.limits.max_entries,
                    actual: writer.entries_seen,
                });
            }
            seed_hasher.update(path.as_bytes());
            seed_hasher.update([0u8]);

            if path.is_empty() {
                if let TreeEntry::Dir {
                    mode,
                    uid,
                    gid,
                    opaque,
                } = entry
                {
                    writer.nodes[0].mode = S_IFDIR | (*mode & 0o7777);
                    writer.nodes[0].uid = *uid;
                    writer.nodes[0].gid = *gid;
                    if let NodeKind::Dir { opaque: op, .. } = &mut writer.nodes[0].kind {
                        *op = *opaque;
                    }
                }
                continue;
            }

            let components = sanitize_tar_path_slices(path, &writer.options.limits)?;
            let (parent_id, leaf) = writer.ensure_parent_dirs_slices(&components)?;
            let name = leaf.to_owned();

            match entry {
                TreeEntry::Dir {
                    mode,
                    uid,
                    gid,
                    opaque,
                } => {
                    seed_hasher.update(b"D");
                    let existing = writer.lookup_child(parent_id, &name);
                    if let Some(existing_id) = existing
                        && writer.nodes[existing_id].is_dir()
                    {
                        writer.nodes[existing_id].mode = S_IFDIR | (*mode & 0o7777);
                        writer.nodes[existing_id].uid = *uid;
                        writer.nodes[existing_id].gid = *gid;
                        if let NodeKind::Dir { opaque: op, .. } =
                            &mut writer.nodes[existing_id].kind
                        {
                            *op = *opaque;
                        }
                    } else {
                        let mut node = Node::new_dir(*mode, *uid, *gid);
                        if let NodeKind::Dir { opaque: op, .. } = &mut node.kind {
                            *op = *opaque;
                        }
                        let id = writer.push_node(node)?;
                        writer.insert_child(parent_id, name, id)?;
                    }
                }
                TreeEntry::File {
                    data,
                    mode,
                    uid,
                    gid,
                } => {
                    if (data.len() as u64) > writer.options.limits.max_file_bytes {
                        return Err(StoreError::LimitExceeded {
                            limit: "max_file_bytes",
                            max: writer.options.limits.max_file_bytes,
                            actual: data.len() as u64,
                        });
                    }
                    seed_hasher.update(b"F");
                    seed_hasher.update(data);
                    let (raw_blkaddr, size) = writer.write_slice_blocks(data)?;
                    let id = writer.push_node(Node {
                        mode: S_IFREG | (*mode & 0o7777),
                        uid: *uid,
                        gid: *gid,
                        mtime: 0,
                        kind: NodeKind::RegFile { raw_blkaddr, size },
                    })?;
                    writer.insert_child(parent_id, name, id)?;
                }
                TreeEntry::Symlink { target, uid, gid } => {
                    if target.len() > writer.options.limits.max_symlink_bytes {
                        return Err(StoreError::LimitExceeded {
                            limit: "max_symlink_bytes",
                            max: writer.options.limits.max_symlink_bytes as u64,
                            actual: target.len() as u64,
                        });
                    }
                    seed_hasher.update(b"L");
                    seed_hasher.update(target.as_bytes());
                    let (raw_blkaddr, size) = writer.write_slice_blocks(target.as_bytes())?;
                    let id = writer.push_node(Node {
                        mode: S_IFLNK | 0o777,
                        uid: *uid,
                        gid: *gid,
                        mtime: 0,
                        kind: NodeKind::Symlink { raw_blkaddr, size },
                    })?;
                    writer.insert_child(parent_id, name, id)?;
                }
                TreeEntry::Whiteout => {
                    seed_hasher.update(b"W");
                    let id = writer.push_node(Node {
                        mode: S_IFCHR,
                        uid: 0,
                        gid: 0,
                        mtime: 0,
                        kind: NodeKind::Device { rdev: 0 },
                    })?;
                    writer.insert_child(parent_id, name, id)?;
                }
            }
        }

        let auto_seed = seed_hasher.finalize();
        let (file, report) = writer.finish(&auto_seed)?;
        file.sync_all().map_err(|e| {
            StoreError::io(
                "failed to sync EROFS image to disk",
                Some(output_path.to_path_buf()),
                e,
            )
        })?;
        Ok(report)
    }
}

/// Build a block-aligned EROFS image directly from an uncompressed tar stream using the
/// block size configured in `options` (`4 KiB` or `16 KiB`).
pub fn build_erofs_from_tar_reader<R: Read>(
    tar_reader: R,
    output_path: &Path,
    options: &ErofsBuildOptions,
) -> Result<ErofsBuildReport, StoreError> {
    let file = File::options()
        .create(true)
        .read(true)
        .write(true)
        .truncate(true)
        .open(output_path)
        .map_err(|e| {
            StoreError::io(
                "failed to open EROFS output file",
                Some(output_path.to_path_buf()),
                e,
            )
        })?;

    let max_decoded_tar = options.limits.effective_decoded_tar_bytes();
    let (bounded, limit_breached) = BoundedStreamReader::new(tar_reader, max_decoded_tar);
    let mut hashing = HashingStreamReader::new(bounded);
    let mut writer = ErofsStreamWriter::new(file, options.clone())?;
    if let Err(err) = writer.ingest_tar_archive(&mut hashing) {
        let actual = limit_breached.load(Ordering::Acquire);
        if actual > 0 {
            return Err(StoreError::LimitExceeded {
                limit: "max_decoded_tar_bytes",
                max: max_decoded_tar,
                actual,
            });
        }
        return Err(err);
    }
    if let Err(err) = hashing.drain_to_eof() {
        let actual = limit_breached.load(Ordering::Acquire);
        if actual > 0 {
            return Err(StoreError::LimitExceeded {
                limit: "max_decoded_tar_bytes",
                max: max_decoded_tar,
                actual,
            });
        }
        return Err(err);
    }
    let diff_id_bytes = hashing.finalize_bytes();
    let (file, report) = writer.finish(&diff_id_bytes)?;
    file.sync_all().map_err(|e| {
        StoreError::io(
            "failed to sync EROFS image to disk",
            Some(output_path.to_path_buf()),
            e,
        )
    })?;
    Ok(report)
}

/// Fast O(1) superblock and alignment check for deduplication hits.
///
/// Reads only block 0 (4 KiB or 16 KiB depending on `blkszbits`) and verifies magic,
/// `blkszbits` (`12` for 4 KiB or `14` for 16 KiB), CRC32C checksum, exact block-size
/// alignment, and `meta_blkaddr`/`root_nid` bounds.
pub fn verify_erofs_header(path: &Path) -> Result<ErofsHeaderInfo, StoreError> {
    let mut file = File::open(path)
        .map_err(|e| StoreError::io("failed to open EROFS image", Some(path.to_path_buf()), e))?;
    let file_len = file
        .metadata()
        .map_err(|e| StoreError::io("failed to stat EROFS image", Some(path.to_path_buf()), e))?
        .len();
    verify_erofs_header_from_file(&mut file, file_len, Some(path))
}

/// Fast O(1) superblock check that also enforces an exact [`ErofsBlockSize`].
pub fn verify_erofs_header_with_block_size(
    path: &Path,
    expected: ErofsBlockSize,
) -> Result<ErofsHeaderInfo, StoreError> {
    let info = verify_erofs_header(path)?;
    if info.block_size != expected.bytes_u32() {
        return Err(StoreError::invalid_erofs(
            Some(path.to_path_buf()),
            format!(
                "unexpected EROFS block size {} bytes, expected {} ({} bytes)",
                info.block_size,
                expected.human_label(),
                expected.bytes()
            ),
        ));
    }
    Ok(info)
}

fn verify_erofs_header_from_file(
    file: &mut File,
    file_len: u64,
    path: Option<&Path>,
) -> Result<ErofsHeaderInfo, StoreError> {
    let path_buf = path.map(Path::to_path_buf);
    if file_len < EROFS_BLOCK_SIZE_4K as u64 {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!("image too small: {file_len} bytes (min {EROFS_BLOCK_SIZE_4K})"),
        ));
    }

    file.seek(SeekFrom::Start(0))
        .map_err(|e| StoreError::io("failed to seek EROFS block 0", path_buf.clone(), e))?;
    let mut block0_storage = [0u8; EROFS_BLOCK_SIZE_16K];
    file.read_exact(&mut block0_storage[..EROFS_BLOCK_SIZE_4K])
        .map_err(|e| StoreError::io("failed to read EROFS block 0", path_buf.clone(), e))?;

    let blkszbits = block0_storage[EROFS_SUPER_OFFSET + 12];
    if let Some(erofs_block_size) = ErofsBlockSize::from_blkszbits(blkszbits) {
        let block_size = erofs_block_size.bytes();
        if block_size > EROFS_BLOCK_SIZE_4K && file_len >= block_size as u64 {
            file.read_exact(&mut block0_storage[EROFS_BLOCK_SIZE_4K..block_size])
                .map_err(|e| {
                    StoreError::io(
                        "failed to read remaining EROFS block 0",
                        path_buf.clone(),
                        e,
                    )
                })?;
        }
    }

    verify_erofs_header_from_block0(&mut block0_storage, file_len, path)
}

/// Validate an EROFS superblock and CRC32C checksum directly from a mutable block-0 slice
/// (at least `block_size` bytes), avoiding extra file opens or heap allocations.
pub(crate) fn verify_erofs_header_from_block0(
    block0_storage: &mut [u8],
    file_len: u64,
    path: Option<&Path>,
) -> Result<ErofsHeaderInfo, StoreError> {
    let path_buf = path.map(Path::to_path_buf);
    if file_len < EROFS_BLOCK_SIZE_4K as u64 || block0_storage.len() < EROFS_BLOCK_SIZE_4K {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!("image too small: {file_len} bytes (min {EROFS_BLOCK_SIZE_4K})"),
        ));
    }

    let sb = &block0_storage[EROFS_SUPER_OFFSET..EROFS_SUPER_OFFSET + EROFS_SUPER_SIZE];
    let magic = read_u32_le(sb, 0);
    if magic != EROFS_SUPER_MAGIC_V1 {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!("unexpected magic 0x{magic:08x}, expected 0x{EROFS_SUPER_MAGIC_V1:08x}"),
        ));
    }

    let stored_checksum = read_u32_le(sb, 4);
    let feature_compat = read_u32_le(sb, 8);
    let blkszbits = sb[12];
    let root_nid = read_u16_le(sb, 14);
    let inos = read_u64_le(sb, 16);
    let blocks = read_u32_le(sb, 36);
    let meta_blkaddr = read_u32_le(sb, 40);
    let xattr_blkaddr = read_u32_le(sb, 44);
    let mut uuid = [0u8; 16];
    uuid.copy_from_slice(&sb[48..64]);

    let Some(erofs_block_size) = ErofsBlockSize::from_blkszbits(blkszbits) else {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!(
                "unexpected blkszbits {blkszbits}, expected {EROFS_BLKSZBITS_4K} (4 KiB) or {EROFS_BLKSZBITS_16K} (16 KiB)"
            ),
        ));
    };
    let block_size = erofs_block_size.bytes();
    let block_size_u64 = erofs_block_size.bytes_u64();

    if file_len < block_size_u64 || block0_storage.len() < block_size {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!(
                "image too small for {}: {file_len} bytes (min {block_size})",
                erofs_block_size.human_label()
            ),
        ));
    }
    if !file_len.is_multiple_of(block_size_u64) {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!(
                "image size {file_len} is not a multiple of {} ({block_size})",
                erofs_block_size.human_label()
            ),
        ));
    }
    if (feature_compat & EROFS_FEATURE_COMPAT_SB_CHKSUM) == 0 {
        return Err(StoreError::invalid_erofs(
            path_buf,
            "missing EROFS_FEATURE_COMPAT_SB_CHKSUM feature bit",
        ));
    }

    // Zero checksum slot in-place to compute CRC32C without allocating a temporary Vec,
    // then restore the original bytes.
    let saved_cksum = [
        block0_storage[EROFS_SUPER_OFFSET + 4],
        block0_storage[EROFS_SUPER_OFFSET + 5],
        block0_storage[EROFS_SUPER_OFFSET + 6],
        block0_storage[EROFS_SUPER_OFFSET + 7],
    ];
    block0_storage[EROFS_SUPER_OFFSET + 4..EROFS_SUPER_OFFSET + 8].fill(0);
    let computed_checksum =
        erofs_crc32c(0xFFFF_FFFF, &block0_storage[EROFS_SUPER_OFFSET..block_size]);
    block0_storage[EROFS_SUPER_OFFSET + 4..EROFS_SUPER_OFFSET + 8].copy_from_slice(&saved_cksum);
    if computed_checksum != stored_checksum {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!(
                "superblock CRC32C mismatch: stored 0x{stored_checksum:08x}, computed 0x{computed_checksum:08x}"
            ),
        ));
    }

    let expected_bytes = u64::from(blocks) * block_size_u64;
    if expected_bytes != file_len {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!(
                "superblock blocks ({blocks} -> {expected_bytes} bytes) does not match file size {file_len}"
            ),
        ));
    }
    if meta_blkaddr == 0 || meta_blkaddr >= blocks {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!("meta_blkaddr {meta_blkaddr} out of range (blocks={blocks})"),
        ));
    }
    if root_nid == 0 {
        return Err(StoreError::invalid_erofs(
            path_buf,
            "root_nid must be non-zero",
        ));
    }
    if inos == 0 {
        return Err(StoreError::invalid_erofs(
            path_buf,
            "superblock inos must be non-zero",
        ));
    }

    Ok(ErofsHeaderInfo {
        block_size: erofs_block_size.bytes_u32(),
        blocks,
        image_bytes: file_len,
        inos,
        root_nid,
        meta_blkaddr,
        xattr_blkaddr,
        feature_compat,
        checksum: stored_checksum,
        uuid,
    })
}

/// Thoroughly verify an EROFS image on disk using [`ErofsReadLimits::default`]: magic,
/// 4 KiB / 16 KiB block size, CRC32C superblock checksum, root inode, every reachable
/// inode, inline xattrs, block bounds, and sorted directory traversal integrity.
pub fn verify_erofs_image(path: &Path) -> Result<ErofsSummary, StoreError> {
    verify_erofs_image_with_limits(path, &ErofsReadLimits::default())
}

/// Thoroughly verify an EROFS image on disk while enforcing explicit [`ErofsReadLimits`]
/// independent of the image's on-disk or declared size.
pub fn verify_erofs_image_with_limits(
    path: &Path,
    limits: &ErofsReadLimits,
) -> Result<ErofsSummary, StoreError> {
    let mut file = File::open(path)
        .map_err(|e| StoreError::io("failed to open EROFS image", Some(path.to_path_buf()), e))?;
    let file_len = file
        .metadata()
        .map_err(|e| StoreError::io("failed to stat EROFS image", Some(path.to_path_buf()), e))?
        .len();
    let header = verify_erofs_header_from_file(&mut file, file_len, Some(path))?;

    if header.inos > limits.max_verify_inodes {
        return Err(StoreError::LimitExceeded {
            limit: "max_verify_inodes",
            max: limits.max_verify_inodes,
            actual: header.inos,
        });
    }

    let root_nid_u64 = u64::from(header.root_nid);
    let root_inode = read_inode(&mut file, &header, root_nid_u64, Some(path), limits)?;
    if (root_inode.mode & S_IFMT) != S_IFDIR {
        return Err(StoreError::invalid_erofs(
            Some(path.to_path_buf()),
            format!("root inode nid={} is not a directory", header.root_nid),
        ));
    }

    let mut visited_inodes: BTreeSet<u64> = BTreeSet::new();
    let mut visited_dirs: BTreeSet<u64> = BTreeSet::new();
    let mut stack: Vec<(u64, u64, usize)> = vec![(root_nid_u64, root_nid_u64, 0)];

    let mut regular_files = 0u64;
    let mut directories = 0u64;
    let mut symlinks = 0u64;
    let mut whiteouts = 0u64;
    let mut opaque_dirs = 0u64;
    let mut total_file_bytes = 0u64;

    while let Some((dir_nid, expected_parent_nid, depth)) = stack.pop() {
        if !visited_dirs.insert(dir_nid) {
            return Err(StoreError::invalid_erofs(
                Some(path.to_path_buf()),
                format!("directory cycle detected at nid={dir_nid}"),
            ));
        }
        let dir_inode = read_inode(&mut file, &header, dir_nid, Some(path), limits)?;
        if (dir_inode.mode & S_IFMT) != S_IFDIR {
            return Err(StoreError::invalid_erofs(
                Some(path.to_path_buf()),
                format!("expected directory at nid={dir_nid}"),
            ));
        }

        if visited_inodes.insert(dir_nid) {
            if visited_inodes.len() as u64 > limits.max_verify_inodes {
                return Err(StoreError::LimitExceeded {
                    limit: "max_verify_inodes",
                    max: limits.max_verify_inodes,
                    actual: visited_inodes.len() as u64,
                });
            }
            directories += 1;
            if dir_inode.is_opaque {
                opaque_dirs += 1;
            }
        }

        let mut saw_dot = false;
        let mut saw_dotdot = false;

        visit_dir_entries(
            &mut file,
            &header,
            &dir_inode,
            Some(path),
            limits,
            |file, name, entry_nid, file_type| {
                if name == "." {
                    if entry_nid != dir_nid || file_type != EROFS_FT_DIR {
                        return Err(StoreError::invalid_erofs(
                            Some(path.to_path_buf()),
                            format!("invalid '.' entry in directory nid={dir_nid}"),
                        ));
                    }
                    saw_dot = true;
                    return Ok(true);
                }
                if name == ".." {
                    if entry_nid != expected_parent_nid || file_type != EROFS_FT_DIR {
                        return Err(StoreError::invalid_erofs(
                            Some(path.to_path_buf()),
                            format!(
                                "invalid '..' entry in directory nid={dir_nid}: expected {expected_parent_nid}, got {entry_nid}"
                            ),
                        ));
                    }
                    saw_dotdot = true;
                    return Ok(true);
                }

                let child_inode = read_inode(file, &header, entry_nid, Some(path), limits)?;
                let expected_ft = mode_to_file_type(child_inode.mode);
                if file_type != expected_ft {
                    return Err(StoreError::invalid_erofs(
                        Some(path.to_path_buf()),
                        format!(
                            "dirent '{name}' file_type {file_type} does not match inode mode 0o{:o}",
                            child_inode.mode
                        ),
                    ));
                }

                match child_inode.mode & S_IFMT {
                    S_IFDIR => {
                        let next_depth = depth + 1;
                        if next_depth > limits.max_dir_depth {
                            return Err(StoreError::LimitExceeded {
                                limit: "max_dir_depth",
                                max: limits.max_dir_depth as u64,
                                actual: next_depth as u64,
                            });
                        }
                        stack.push((entry_nid, dir_nid, next_depth));
                    }
                    S_IFREG => {
                        if visited_inodes.insert(entry_nid) {
                            if visited_inodes.len() as u64 > limits.max_verify_inodes {
                                return Err(StoreError::LimitExceeded {
                                    limit: "max_verify_inodes",
                                    max: limits.max_verify_inodes,
                                    actual: visited_inodes.len() as u64,
                                });
                            }
                            regular_files += 1;
                            total_file_bytes = total_file_bytes.saturating_add(child_inode.size);
                        }
                    }
                    S_IFLNK => {
                        if visited_inodes.insert(entry_nid) {
                            if visited_inodes.len() as u64 > limits.max_verify_inodes {
                                return Err(StoreError::LimitExceeded {
                                    limit: "max_verify_inodes",
                                    max: limits.max_verify_inodes,
                                    actual: visited_inodes.len() as u64,
                                });
                            }
                            symlinks += 1;
                        }
                    }
                    S_IFCHR => {
                        if visited_inodes.insert(entry_nid) {
                            if visited_inodes.len() as u64 > limits.max_verify_inodes {
                                return Err(StoreError::LimitExceeded {
                                    limit: "max_verify_inodes",
                                    max: limits.max_verify_inodes,
                                    actual: visited_inodes.len() as u64,
                                });
                            }
                            if child_inode.raw_blkaddr_or_rdev == 0 {
                                whiteouts += 1;
                            }
                        }
                    }
                    _ => {
                        if visited_inodes.insert(entry_nid)
                            && visited_inodes.len() as u64 > limits.max_verify_inodes
                        {
                            return Err(StoreError::LimitExceeded {
                                limit: "max_verify_inodes",
                                max: limits.max_verify_inodes,
                                actual: visited_inodes.len() as u64,
                            });
                        }
                    }
                }
                Ok(true)
            },
        )?;

        if !saw_dot || !saw_dotdot {
            return Err(StoreError::invalid_erofs(
                Some(path.to_path_buf()),
                format!("directory nid={dir_nid} missing '.' or '..' entry"),
            ));
        }
    }

    if visited_inodes.len() as u64 != header.inos {
        return Err(StoreError::invalid_erofs(
            Some(path.to_path_buf()),
            format!(
                "superblock inos ({}) does not match reachable inode count ({})",
                header.inos,
                visited_inodes.len()
            ),
        ));
    }

    Ok(ErofsSummary {
        block_size: header.block_size,
        blocks: header.blocks,
        image_bytes: header.image_bytes,
        inos: header.inos,
        root_nid: header.root_nid,
        meta_blkaddr: header.meta_blkaddr,
        xattr_blkaddr: header.xattr_blkaddr,
        feature_compat: header.feature_compat,
        checksum: header.checksum,
        uuid: header.uuid,
        regular_files,
        directories,
        symlinks,
        whiteouts,
        opaque_dirs,
        total_file_bytes,
    })
}

/// Read the complete payload bytes of a regular file or symlink target inside an EROFS image
/// using [`ErofsReadLimits::default`].
pub fn read_erofs_file(path: &Path, entry_path: &str) -> Result<Vec<u8>, StoreError> {
    read_erofs_file_with_limits(path, entry_path, &ErofsReadLimits::default())
}

/// Read the complete payload bytes of a regular file or symlink target inside an EROFS image
/// while enforcing explicit [`ErofsReadLimits`].
pub fn read_erofs_file_with_limits(
    path: &Path,
    entry_path: &str,
    limits: &ErofsReadLimits,
) -> Result<Vec<u8>, StoreError> {
    let mut file = File::open(path)
        .map_err(|e| StoreError::io("failed to open EROFS image", Some(path.to_path_buf()), e))?;
    let file_len = file
        .metadata()
        .map_err(|e| StoreError::io("failed to stat EROFS image", Some(path.to_path_buf()), e))?
        .len();
    let header = verify_erofs_header_from_file(&mut file, file_len, Some(path))?;

    let components = sanitize_tar_path(entry_path, &ErofsBuildLimits::default())?;
    if components.len() > limits.max_dir_depth {
        return Err(StoreError::LimitExceeded {
            limit: "max_dir_depth",
            max: limits.max_dir_depth as u64,
            actual: components.len() as u64,
        });
    }
    let target_nid = resolve_erofs_nid(&mut file, &header, &components, Some(path), limits)?
        .ok_or_else(|| StoreError::EntryNotFound {
            entry_path: entry_path.to_owned(),
        })?;
    let inode = read_inode(&mut file, &header, target_nid, Some(path), limits)?;
    if !matches!(inode.mode & S_IFMT, S_IFREG | S_IFLNK) {
        return Err(StoreError::EntryNotFound {
            entry_path: entry_path.to_owned(),
        });
    }
    read_flat_plain_payload(&mut file, &header, &inode, Some(path), limits)
}

/// List sorted directory entries for `dir_path` (use `""` or `"."` for root) inside an EROFS
/// image using [`ErofsReadLimits::default`].
pub fn list_erofs_dir(path: &Path, dir_path: &str) -> Result<Vec<ErofsDirEntry>, StoreError> {
    list_erofs_dir_with_limits(path, dir_path, &ErofsReadLimits::default())
}

/// List sorted directory entries for `dir_path` (use `""` or `"."` for root) inside an EROFS
/// image while enforcing explicit [`ErofsReadLimits`].
pub fn list_erofs_dir_with_limits(
    path: &Path,
    dir_path: &str,
    limits: &ErofsReadLimits,
) -> Result<Vec<ErofsDirEntry>, StoreError> {
    let mut file = File::open(path)
        .map_err(|e| StoreError::io("failed to open EROFS image", Some(path.to_path_buf()), e))?;
    let file_len = file
        .metadata()
        .map_err(|e| StoreError::io("failed to stat EROFS image", Some(path.to_path_buf()), e))?
        .len();
    let header = verify_erofs_header_from_file(&mut file, file_len, Some(path))?;

    let components = sanitize_tar_path(dir_path, &ErofsBuildLimits::default())?;
    if components.len() > limits.max_dir_depth {
        return Err(StoreError::LimitExceeded {
            limit: "max_dir_depth",
            max: limits.max_dir_depth as u64,
            actual: components.len() as u64,
        });
    }
    let dir_nid = resolve_erofs_nid(&mut file, &header, &components, Some(path), limits)?
        .ok_or_else(|| StoreError::EntryNotFound {
            entry_path: dir_path.to_owned(),
        })?;
    let inode = read_inode(&mut file, &header, dir_nid, Some(path), limits)?;
    if (inode.mode & S_IFMT) != S_IFDIR {
        return Err(StoreError::EntryNotFound {
            entry_path: dir_path.to_owned(),
        });
    }
    read_dir_entries(&mut file, &header, &inode, Some(path), limits)
}

#[derive(Debug, Clone)]
struct DecodedInode {
    mode: u16,
    size: u64,
    raw_blkaddr_or_rdev: u32,
    is_opaque: bool,
}

fn encode_inode(node: &Node, nid: u64, nlink: u32, out: &mut [u8]) -> Result<(), StoreError> {
    let xattr_icount = if node.has_opaque_xattr() {
        OPAQUE_XATTR_ICOUNT
    } else {
        0
    };
    let i_u = match &node.kind {
        NodeKind::Dir { raw_blkaddr, .. }
        | NodeKind::RegFile { raw_blkaddr, .. }
        | NodeKind::Symlink { raw_blkaddr, .. } => *raw_blkaddr,
        NodeKind::Device { rdev } => *rdev,
        NodeKind::Fifo => 0,
    };
    let i_ino = u32::try_from(nid).unwrap_or(u32::MAX);
    let extended = node.needs_extended_inode(nlink);

    let xattr_offset = if extended {
        if out.len() < 64 {
            return Err(StoreError::invalid_erofs(
                None,
                "metadata buffer too small for extended inode",
            ));
        }
        let i_format = EROFS_INODE_LAYOUT_EXTENDED | (EROFS_INODE_FLAT_PLAIN << 1);
        out[0..2].copy_from_slice(&i_format.to_le_bytes());
        out[2..4].copy_from_slice(&xattr_icount.to_le_bytes());
        out[4..6].copy_from_slice(&node.mode.to_le_bytes());
        out[6..8].copy_from_slice(&0u16.to_le_bytes());
        out[8..16].copy_from_slice(&node.size().to_le_bytes());
        out[16..20].copy_from_slice(&i_u.to_le_bytes());
        out[20..24].copy_from_slice(&i_ino.to_le_bytes());
        out[24..28].copy_from_slice(&node.uid.to_le_bytes());
        out[28..32].copy_from_slice(&node.gid.to_le_bytes());
        out[32..40].copy_from_slice(&node.mtime.to_le_bytes());
        out[40..44].copy_from_slice(&0u32.to_le_bytes());
        out[44..48].copy_from_slice(&nlink.to_le_bytes());
        64usize
    } else {
        if out.len() < 32 {
            return Err(StoreError::invalid_erofs(
                None,
                "metadata buffer too small for compact inode",
            ));
        }
        let i_format = EROFS_INODE_LAYOUT_COMPACT | (EROFS_INODE_FLAT_PLAIN << 1);
        out[0..2].copy_from_slice(&i_format.to_le_bytes());
        out[2..4].copy_from_slice(&xattr_icount.to_le_bytes());
        out[4..6].copy_from_slice(&node.mode.to_le_bytes());
        out[6..8].copy_from_slice(&(nlink as u16).to_le_bytes());
        out[8..12].copy_from_slice(&(node.size() as u32).to_le_bytes());
        out[12..16].copy_from_slice(&0u32.to_le_bytes());
        out[16..20].copy_from_slice(&i_u.to_le_bytes());
        out[20..24].copy_from_slice(&i_ino.to_le_bytes());
        out[24..26].copy_from_slice(&(node.uid as u16).to_le_bytes());
        out[26..28].copy_from_slice(&(node.gid as u16).to_le_bytes());
        out[28..32].copy_from_slice(&0u32.to_le_bytes());
        32usize
    };

    if node.has_opaque_xattr() {
        if out.len() < xattr_offset + OPAQUE_XATTR_BYTES {
            return Err(StoreError::invalid_erofs(
                None,
                "metadata buffer too small for inline xattr",
            ));
        }
        let xbuf = &mut out[xattr_offset..xattr_offset + OPAQUE_XATTR_BYTES];
        // erofs_xattr_ibody_header (12 bytes): all zeros (h_name_filter=0, h_shared_count=0)
        let entry = &mut xbuf[EROFS_XATTR_IBODY_HDR_SIZE..];
        entry[0] = OVERLAY_OPAQUE_SUFFIX.len() as u8;
        entry[1] = EROFS_XATTR_INDEX_TRUSTED;
        entry[2..4].copy_from_slice(&(OVERLAY_OPAQUE_VALUE.len() as u16).to_le_bytes());
        entry[4..4 + OVERLAY_OPAQUE_SUFFIX.len()].copy_from_slice(OVERLAY_OPAQUE_SUFFIX);
        let val_off = 4 + OVERLAY_OPAQUE_SUFFIX.len();
        entry[val_off..val_off + OVERLAY_OPAQUE_VALUE.len()].copy_from_slice(OVERLAY_OPAQUE_VALUE);
    }

    Ok(())
}

fn read_inode(
    file: &mut File,
    header: &ErofsHeaderInfo,
    nid: u64,
    path: Option<&Path>,
    limits: &ErofsReadLimits,
) -> Result<DecodedInode, StoreError> {
    let path_buf = path.map(Path::to_path_buf);
    let block_size = u64::from(header.block_size);
    let meta_base = u64::from(header.meta_blkaddr) * block_size;
    let offset = nid
        .checked_mul(EROFS_ISLOT_SIZE as u64)
        .and_then(|rel| meta_base.checked_add(rel))
        .ok_or_else(|| StoreError::invalid_erofs(path_buf.clone(), "inode offset overflow"))?;

    if offset + 32 > header.image_bytes {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!("inode nid={nid} offset {offset} out of bounds"),
        ));
    }

    file.seek(SeekFrom::Start(offset))
        .map_err(|e| StoreError::io("failed to seek EROFS inode", path_buf.clone(), e))?;
    let mut head = [0u8; 32];
    file.read_exact(&mut head)
        .map_err(|e| StoreError::io("failed to read EROFS inode", path_buf.clone(), e))?;

    let i_format = read_u16_le(&head, 0);
    let layout = i_format & 0x01;
    let datalayout = (i_format >> 1) & 0x07;
    if datalayout != EROFS_INODE_FLAT_PLAIN && datalayout != EROFS_INODE_FLAT_INLINE {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!("unsupported inode datalayout {datalayout} at nid={nid}"),
        ));
    }

    let xattr_icount = read_u16_le(&head, 2);
    let mode = read_u16_le(&head, 4);

    let (size, raw_blkaddr_or_rdev, inode_size) = if layout == EROFS_INODE_LAYOUT_EXTENDED {
        if offset + 64 > header.image_bytes {
            return Err(StoreError::invalid_erofs(
                path_buf,
                format!("extended inode nid={nid} out of bounds"),
            ));
        }
        let mut tail = [0u8; 32];
        file.read_exact(&mut tail).map_err(|e| {
            StoreError::io(
                "failed to read extended EROFS inode tail",
                path_buf.clone(),
                e,
            )
        })?;
        let size = read_u64_le(&head, 8);
        let i_u = read_u32_le(&head, 16);
        (size, i_u, 64u64)
    } else {
        let size = u64::from(read_u32_le(&head, 8));
        let i_u = read_u32_le(&head, 16);
        (size, i_u, 32u64)
    };

    // Validate data block range for payload-bearing inodes.
    if matches!(mode & S_IFMT, S_IFREG | S_IFDIR | S_IFLNK) && size > 0 {
        let nblocks = size.div_ceil(block_size);
        let end_blk = u64::from(raw_blkaddr_or_rdev).checked_add(nblocks);
        if raw_blkaddr_or_rdev == 0 || end_blk.is_none_or(|end| end > u64::from(header.blocks)) {
            return Err(StoreError::invalid_erofs(
                path_buf,
                format!(
                    "inode nid={nid} data blocks ({raw_blkaddr_or_rdev} + {nblocks}) exceed image blocks ({})",
                    header.blocks
                ),
            ));
        }
    }

    let mut is_opaque = false;
    if xattr_icount > 0 {
        let xattr_bytes = EROFS_XATTR_IBODY_HDR_SIZE + usize::from(xattr_icount - 1) * 4;
        if xattr_bytes > limits.max_inline_xattr_bytes {
            return Err(StoreError::LimitExceeded {
                limit: "max_inline_xattr_bytes",
                max: limits.max_inline_xattr_bytes as u64,
                actual: xattr_bytes as u64,
            });
        }
        let xattr_off = offset + inode_size;
        if xattr_off + (xattr_bytes as u64) > header.image_bytes {
            return Err(StoreError::invalid_erofs(
                path_buf,
                format!("inode nid={nid} inline xattrs exceed image bounds"),
            ));
        }
        file.seek(SeekFrom::Start(xattr_off)).map_err(|e| {
            StoreError::io("failed to seek EROFS inline xattrs", path_buf.clone(), e)
        })?;
        let mut xbuf = vec![0u8; xattr_bytes];
        file.read_exact(&mut xbuf).map_err(|e| {
            StoreError::io("failed to read EROFS inline xattrs", path_buf.clone(), e)
        })?;
        is_opaque = parse_has_opaque_xattr(&xbuf, path_buf.as_deref())?;
    }

    Ok(DecodedInode {
        mode,
        size,
        raw_blkaddr_or_rdev,
        is_opaque,
    })
}

fn parse_has_opaque_xattr(xbuf: &[u8], path: Option<&Path>) -> Result<bool, StoreError> {
    if xbuf.len() < EROFS_XATTR_IBODY_HDR_SIZE {
        return Err(StoreError::invalid_erofs(
            path.map(Path::to_path_buf),
            "inline xattr buffer smaller than ibody header",
        ));
    }
    let shared_count = usize::from(xbuf[4]);
    let mut cursor = EROFS_XATTR_IBODY_HDR_SIZE + shared_count * 4;
    if cursor > xbuf.len() {
        return Err(StoreError::invalid_erofs(
            path.map(Path::to_path_buf),
            "inline xattr shared_count exceeds ibody size",
        ));
    }

    while cursor + 4 <= xbuf.len() {
        let name_len = usize::from(xbuf[cursor]);
        let name_index = xbuf[cursor + 1];
        let value_size = usize::from(read_u16_le(xbuf, cursor + 2));
        if name_len == 0 && name_index == 0 && value_size == 0 {
            break;
        }
        let body_start = cursor + 4;
        let val_start = body_start + name_len;
        let val_end = val_start + value_size;
        if val_end > xbuf.len() {
            return Err(StoreError::invalid_erofs(
                path.map(Path::to_path_buf),
                "inline xattr entry overflows ibody buffer",
            ));
        }
        let name = &xbuf[body_start..val_start];
        let val = &xbuf[val_start..val_end];
        if name_index == EROFS_XATTR_INDEX_TRUSTED
            && name == OVERLAY_OPAQUE_SUFFIX
            && val == OVERLAY_OPAQUE_VALUE
        {
            return Ok(true);
        }
        let padded = (name_len + value_size + 3) & !3;
        cursor = body_start + padded;
    }

    Ok(false)
}

fn visit_dir_entries<F>(
    file: &mut File,
    header: &ErofsHeaderInfo,
    dir_inode: &DecodedInode,
    path: Option<&Path>,
    limits: &ErofsReadLimits,
    mut visitor: F,
) -> Result<(), StoreError>
where
    F: FnMut(&mut File, &str, u64, u8) -> Result<bool, StoreError>,
{
    let path_buf = path.map(Path::to_path_buf);
    if dir_inode.size == 0 {
        return Err(StoreError::invalid_erofs(
            path_buf,
            "directory inode has zero size (missing '.' and '..')",
        ));
    }
    if dir_inode.size > limits.max_dir_bytes {
        return Err(StoreError::LimitExceeded {
            limit: "max_dir_bytes",
            max: limits.max_dir_bytes,
            actual: dir_inode.size,
        });
    }

    let block_size = header.block_size as usize;
    let block_size_u64 = u64::from(header.block_size);
    let nblocks = dir_inode.size.div_ceil(block_size_u64);
    let mut prev_name: Option<Vec<u8>> = None;
    let mut block = vec![0u8; block_size];
    let mut entries_seen = 0usize;

    for blk_idx in 0..nblocks {
        let phys_blk = u64::from(dir_inode.raw_blkaddr_or_rdev) + blk_idx;
        if phys_blk >= u64::from(header.blocks) {
            return Err(StoreError::invalid_erofs(
                path_buf,
                format!(
                    "directory block {phys_blk} out of bounds (blocks={})",
                    header.blocks
                ),
            ));
        }
        let offset = phys_blk * block_size_u64;
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| StoreError::io("failed to seek EROFS dir block", path_buf.clone(), e))?;
        file.read_exact(&mut block)
            .map_err(|e| StoreError::io("failed to read EROFS dir block", path_buf.clone(), e))?;

        let remaining = dir_inode.size - blk_idx * block_size_u64;
        let maxsize = usize::try_from(remaining.min(block_size_u64)).unwrap_or(block_size);
        if maxsize < EROFS_DIRENT_SIZE {
            return Err(StoreError::invalid_erofs(
                path_buf,
                "directory block smaller than one dirent",
            ));
        }

        let first_nameoff = usize::from(read_u16_le(&block, 8));
        if first_nameoff < EROFS_DIRENT_SIZE
            || !first_nameoff.is_multiple_of(EROFS_DIRENT_SIZE)
            || first_nameoff > maxsize
        {
            return Err(StoreError::invalid_erofs(
                path_buf,
                format!("corrupt directory first nameoff={first_nameoff} (maxsize={maxsize})"),
            ));
        }
        let count = first_nameoff / EROFS_DIRENT_SIZE;

        for idx in 0..count {
            entries_seen = entries_seen.saturating_add(1);
            if entries_seen > limits.max_dir_entries {
                return Err(StoreError::LimitExceeded {
                    limit: "max_dir_entries",
                    max: limits.max_dir_entries as u64,
                    actual: entries_seen as u64,
                });
            }

            let off = idx * EROFS_DIRENT_SIZE;
            let nid = read_u64_le(&block, off);
            let nameoff = usize::from(read_u16_le(&block, off + 8));
            let file_type = block[off + 10];
            let name_end = if idx + 1 < count {
                usize::from(read_u16_le(&block, (idx + 1) * EROFS_DIRENT_SIZE + 8))
            } else {
                maxsize
            };

            if nameoff < first_nameoff || nameoff >= name_end || name_end > maxsize {
                return Err(StoreError::invalid_erofs(
                    path_buf,
                    format!("invalid dirent name slice [{nameoff}..{name_end}]"),
                ));
            }

            let raw_slice = &block[nameoff..name_end];
            let trimmed = match raw_slice.iter().position(|&b| b == 0) {
                Some(pos) => &raw_slice[..pos],
                None => raw_slice,
            };
            if trimmed.is_empty() {
                return Err(StoreError::invalid_erofs(
                    path_buf,
                    "empty filename in directory block",
                ));
            }
            if let Some(prev) = &prev_name
                && trimmed <= prev.as_slice()
            {
                return Err(StoreError::invalid_erofs(
                    path_buf,
                    "directory entries are not strictly sorted in lexicographical order",
                ));
            }
            prev_name = Some(trimmed.to_vec());

            let name = std::str::from_utf8(trimmed).map_err(|_| {
                StoreError::invalid_erofs(path_buf.clone(), "non-UTF-8 directory entry name")
            })?;
            if !visitor(file, name, nid, file_type)? {
                return Ok(());
            }
        }
    }

    Ok(())
}

fn read_dir_entries(
    file: &mut File,
    header: &ErofsHeaderInfo,
    dir_inode: &DecodedInode,
    path: Option<&Path>,
    limits: &ErofsReadLimits,
) -> Result<Vec<ErofsDirEntry>, StoreError> {
    let mut all_entries = Vec::new();
    visit_dir_entries(
        file,
        header,
        dir_inode,
        path,
        limits,
        |_file, name, nid, file_type| {
            all_entries.push(ErofsDirEntry {
                name: name.to_owned(),
                nid,
                file_type,
            });
            Ok(true)
        },
    )?;
    Ok(all_entries)
}

fn resolve_erofs_nid(
    file: &mut File,
    header: &ErofsHeaderInfo,
    components: &[String],
    path: Option<&Path>,
    limits: &ErofsReadLimits,
) -> Result<Option<u64>, StoreError> {
    let mut current_nid = u64::from(header.root_nid);
    for segment in components {
        let inode = read_inode(file, header, current_nid, path, limits)?;
        if (inode.mode & S_IFMT) != S_IFDIR {
            return Ok(None);
        }
        let mut found_nid = None;
        visit_dir_entries(
            file,
            header,
            &inode,
            path,
            limits,
            |_file, name, nid, _file_type| {
                if name == segment {
                    found_nid = Some(nid);
                    return Ok(false);
                }
                Ok(true)
            },
        )?;
        let Some(next_nid) = found_nid else {
            return Ok(None);
        };
        current_nid = next_nid;
    }
    Ok(Some(current_nid))
}

fn read_flat_plain_payload(
    file: &mut File,
    header: &ErofsHeaderInfo,
    inode: &DecodedInode,
    path: Option<&Path>,
    limits: &ErofsReadLimits,
) -> Result<Vec<u8>, StoreError> {
    if inode.size == 0 {
        return Ok(Vec::new());
    }
    if inode.size > limits.max_file_bytes {
        return Err(StoreError::LimitExceeded {
            limit: "max_file_bytes",
            max: limits.max_file_bytes,
            actual: inode.size,
        });
    }
    let path_buf = path.map(Path::to_path_buf);
    let size = usize::try_from(inode.size).map_err(|_| {
        StoreError::invalid_erofs(path_buf.clone(), "payload exceeds addressable memory")
    })?;
    let start = u64::from(inode.raw_blkaddr_or_rdev) * u64::from(header.block_size);
    if start.saturating_add(inode.size) > header.image_bytes {
        return Err(StoreError::invalid_erofs(
            path_buf,
            "file payload extends beyond image bounds",
        ));
    }
    file.seek(SeekFrom::Start(start))
        .map_err(|e| StoreError::io("failed to seek EROFS payload", path_buf.clone(), e))?;
    let mut buf = Vec::with_capacity(size.min(64 * 1024));
    file.take(inode.size)
        .read_to_end(&mut buf)
        .map_err(|e| StoreError::io("failed to read EROFS payload", path_buf.clone(), e))?;
    if buf.len() != size {
        return Err(StoreError::invalid_erofs(
            path_buf,
            format!(
                "truncated EROFS payload: expected {size} bytes, read {} bytes",
                buf.len()
            ),
        ));
    }
    Ok(buf)
}

fn derive_erofs_uuid(seed: &[u8]) -> [u8; 16] {
    let mut hasher = Sha256::new();
    hasher.update(b"hack-erofs-v1:");
    hasher.update(seed);
    let digest = hasher.finalize();
    let mut uuid = [0u8; 16];
    uuid.copy_from_slice(&digest[..16]);
    // Set RFC 4122 version 5 and variant 1 bits deterministically.
    uuid[6] = (uuid[6] & 0x0F) | 0x50;
    uuid[8] = (uuid[8] & 0x3F) | 0x80;
    uuid
}

fn normalize_tree_key(raw: &str) -> Result<String, StoreError> {
    let components = sanitize_tar_path(raw, &ErofsBuildLimits::default())?;
    Ok(components.join("/"))
}

fn encode_linux_dev(major: u32, minor: u32) -> u32 {
    (minor & 0xFF) | ((major & 0xFFF) << 8) | ((minor & !0xFF) << 12)
}

fn mode_to_file_type(mode: u16) -> u8 {
    match mode & S_IFMT {
        S_IFREG => EROFS_FT_REG_FILE,
        S_IFDIR => EROFS_FT_DIR,
        S_IFCHR => EROFS_FT_CHRDEV,
        S_IFBLK => EROFS_FT_BLKDEV,
        S_IFIFO => EROFS_FT_FIFO,
        S_IFSOCK => EROFS_FT_SOCK,
        S_IFLNK => EROFS_FT_SYMLINK,
        _ => 0,
    }
}

fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

/// Internal hashing reader used by [`build_erofs_from_tar_reader`].
struct HashingStreamReader<R> {
    inner: R,
    hasher: Sha256,
}

impl<R: Read> HashingStreamReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
        }
    }

    fn drain_to_eof(&mut self) -> Result<(), StoreError> {
        let mut buf = [0u8; 8192];
        loop {
            let n = self
                .read(&mut buf)
                .map_err(|e| StoreError::io("failed draining tar stream to EOF", None, e))?;
            if n == 0 {
                break;
            }
        }
        Ok(())
    }

    fn finalize_bytes(self) -> [u8; 32] {
        let digest = self.hasher.finalize();
        let mut out = [0u8; 32];
        out.copy_from_slice(&digest);
        out
    }
}

impl<R: Read> Read for HashingStreamReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.hasher.update(&buf[..n]);
        }
        Ok(n)
    }
}
